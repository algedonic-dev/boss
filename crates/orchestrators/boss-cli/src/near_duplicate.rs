//! A NEAR-DUPLICATE FILING IS REFUSED, NAMING THE OPEN ITEM (backlog
//! eaa23544, bound 1 of 4: "the door first searches open items for the
//! same class and the same area plus title similarity, and refuses a
//! near-duplicate, naming it, unless --not-duplicate-of <id> --why is
//! given").
//!
//! The same-class half is the append in `defect_class` (f4b0ad41): a
//! filing naming the class of an open item joins it. This is the other
//! half, for the filing whose class no open item names yet — two filers
//! word one defect's class differently as readily as its title. Before
//! `boss job file` creates a backlog-item in one of the inflow lanes
//! ([`LANES`]) with an area, it reads every OPEN backlog-item of that
//! area and refuses when one's title reads like this one, naming each
//! such item. Nothing is dropped in silence: the refusal says what it
//! matched and the two ways on — join the item (its class, when it has
//! one, appends) or file again with `--not-duplicate-of <id> --why`,
//! which is RECORDED on the new item as [`NOT_DUPLICATE_OF_KEY`].
//!
//! THE SIMILARITY RULE, AND WHY THIS ONE. A title splits into WORDS
//! (letters only, three or more, minus a short stop list) and NAMES —
//! every token carrying a digit or an inner `-`, `_`, `/`, `.` or `:`
//! (a short id, `cp-2`, `forge-converge.service`, `run.sh`). Two titles
//! are near-duplicates when their NAMES are the same set and their WORDS
//! share at least [`SIMILAR_NUM`]/[`SIMILAR_DEN`] of their union.
//! Measured 2026-11-28 07:01Z on the system of record (all 1,437 open
//! backlog items read whole, rows == total; 1,186 of them in the four
//! lanes with an area), pairing every two items within one area:
//!
//! - word overlap alone at 0.6 paired 78, nearly all templated alarms
//!   about DIFFERENT subjects (`ESTATE ALARM: disk_tight:cp-1` against
//!   `cp-2`; `RESCOPE: urgent item 3d46864a` against `7bfa8db1`) — each
//!   a distinct item that a refusal would have stopped;
//! - adding the names to the overlap still paired 64, because `3d` and
//!   `3` recur across subjects;
//! - requiring the names to agree paired ONE (at 0.69: two
//!   rerail-a-car items about two different cars, which
//!   `--not-duplicate-of` answers in one flag).
//!
//! So the rule refuses on what a filer would call the same thing said
//! again, and a different subject is never a duplicate however alike
//! the words. It is deterministic integer arithmetic over sets: the same
//! two titles always judge the same way.
//!
//! BOUNDED. The read is one area's open items, paged until the rows
//! cover the total ([`crate::train::list_all_pages`]); what is written
//! is one key on the new item holding the ids it was judged against and
//! one reason. The refusal lists at most [`NAMED`] items and says how
//! many more matched.

use std::collections::BTreeSet;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::channels::InputChannel;

/// Where a filing that answered the check records what it was judged
/// against: `{"items": [full ids], "why": "..."}`.
pub(crate) const NOT_DUPLICATE_OF_KEY: &str = "not_duplicate_of";

/// The lanes whose filings are checked — the four the measured inflow
/// comes through (review findings, discovery while working, pipeline
/// failures and alarms), the same four that require a registered
/// agent's class and area.
pub(crate) const LANES: [InputChannel; 4] = [
    InputChannel::Review,
    InputChannel::Discovery,
    InputChannel::PipelineFailure,
    InputChannel::Telemetry,
];

/// Words shared over words in either title, at or above which two
/// titles whose names agree are near-duplicates: 6/10, compared as
/// integers so no float decides a refusal.
pub(crate) const SIMILAR_NUM: usize = 6;
pub(crate) const SIMILAR_DEN: usize = 10;

/// How many near-duplicates a refusal names before it counts the rest.
pub(crate) const NAMED: usize = 5;

const STOP: [&str; 34] = [
    "the", "and", "for", "with", "from", "that", "this", "not", "its", "are", "was", "when",
    "into", "but", "has", "than", "then", "one", "all", "any", "who", "what", "which", "does",
    "did", "can", "only", "per", "our", "their", "after", "before", "over", "under",
];

/// A title's WORDS and NAMES (module doc).
pub(crate) fn tokens(title: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    const JOINERS: [char; 5] = ['-', '_', '/', '.', ':'];
    let mut words = BTreeSet::new();
    let mut names = BTreeSet::new();
    let lower = title.to_lowercase();
    for raw in lower.split(|c: char| !(c.is_ascii_alphanumeric() || JOINERS.contains(&c))) {
        let t = raw.trim_matches(|c: char| JOINERS.contains(&c));
        if t.is_empty() {
            continue;
        }
        if t.chars()
            .any(|c| c.is_ascii_digit() || JOINERS.contains(&c))
        {
            names.insert(t.to_string());
        } else if t.len() >= 3 && !STOP.contains(&t) {
            words.insert(t.to_string());
        }
    }
    (words, names)
}

/// `(shared, union)` of two titles' words when the two are
/// near-duplicates, else `None`.
pub(crate) fn near(a: &str, b: &str) -> Option<(usize, usize)> {
    let (wa, na) = tokens(a);
    let (wb, nb) = tokens(b);
    if na != nb || wa.is_empty() || wb.is_empty() {
        return None;
    }
    let shared = wa.intersection(&wb).count();
    let union = wa.union(&wb).count();
    (shared * SIMILAR_DEN >= union * SIMILAR_NUM).then_some((shared, union))
}

/// Whether a filing is checked: a backlog-item in one of [`LANES`].
pub(crate) fn applies(kind: &str, lane: Option<&str>) -> bool {
    kind == "backlog-item"
        && lane
            .and_then(InputChannel::parse)
            .is_some_and(|l| LANES.contains(&l))
}

/// The read of one area's open backlog items, at `offset`.
pub(crate) fn area_query(area: &str, offset: usize) -> String {
    let doc = json!({ crate::item_source::AREA_KEY: area }).to_string();
    format!(
        "/api/jobs?kind=backlog-item&status=open&limit=500&offset={offset}&metadata={}",
        percent_encoding::utf8_percent_encode(&doc, crate::job::QUERY_VALUE)
    )
}

/// One open item this filing reads like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Match {
    pub id: String,
    pub title: String,
    pub class: Option<String>,
    pub shared: usize,
    pub union: usize,
}

/// The open items of `area` among `rows` whose titles read like
/// `title`, oldest first. The area and status are judged on each row,
/// not trusted to the query: a server that ignored `metadata=` would
/// answer every open item, and an item of another area is not this
/// area's duplicate.
pub(crate) fn matches(rows: &[Value], area: &str, title: &str) -> Vec<Match> {
    let mut found: Vec<(String, Match)> = rows
        .iter()
        .filter(|r| {
            r.get("status").and_then(Value::as_str) == Some("open")
                && r.get("metadata")
                    .and_then(|m| m.get(crate::item_source::AREA_KEY))
                    .and_then(Value::as_str)
                    == Some(area)
        })
        .filter_map(|r| {
            let id = r.get("id")?.as_str()?.to_string();
            let theirs = r.get("title")?.as_str()?.to_string();
            let (shared, union) = near(title, &theirs)?;
            let class = r
                .get("metadata")
                .and_then(|m| m.get(crate::defect_class::DEFECT_CLASS_KEY))
                .and_then(Value::as_str)
                .map(str::to_string);
            let at = r
                .get("opened_at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some((
                format!("{at} {id}"),
                Match {
                    id,
                    title: theirs,
                    class,
                    shared,
                    union,
                },
            ))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().map(|(_, m)| m).collect()
}

/// What the filer said this filing is NOT a duplicate of, and why.
#[derive(Debug, Clone, Default)]
pub struct Waiver {
    pub ids: Vec<String>,
    pub why: Option<String>,
}

impl Waiver {
    fn given(&self) -> bool {
        !self.ids.is_empty() || self.why.is_some()
    }
    /// Whether this waiver names `id`: the full id, or a prefix of at
    /// least eight characters, as every other verb takes a short id.
    fn names(&self, id: &str) -> bool {
        self.ids
            .iter()
            .any(|w| w.len() >= 8 && id.starts_with(w.as_str()))
    }
}

/// The judgement, pure: `Ok(None)` when nothing matched, the metadata
/// value to record when every match is waived, else a refusal naming
/// every match the waiver does not answer. A waiver that names an item
/// this filing did not match is refused too: the record would claim a
/// judgement nobody made.
pub(crate) fn judge(found: &[Match], area: &str, waiver: &Waiver) -> Result<Option<Value>> {
    if waiver.given() {
        let Some(why) = waiver.why.as_deref().filter(|w| !w.trim().is_empty()) else {
            bail!("--not-duplicate-of needs --why: say how this filing differs from the item");
        };
        if waiver.ids.is_empty() {
            bail!("--why answers --not-duplicate-of <id>, and no id was given");
        }
        if let Some(stray) = waiver.ids.iter().find(|w| {
            !found
                .iter()
                .any(|m| w.len() >= 8 && m.id.starts_with(w.as_str()))
        }) {
            bail!(
                "--not-duplicate-of {stray} names no open item of area {area} that this filing \
                 reads like — NOT filed, nothing written. {}",
                if found.is_empty() {
                    "Nothing matched, so file it without the flag.".to_string()
                } else {
                    format!(
                        "It matched: {}",
                        found
                            .iter()
                            .map(|m| m.id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            );
        }
        let unanswered: Vec<&Match> = found.iter().filter(|m| !waiver.names(&m.id)).collect();
        if unanswered.is_empty() {
            return Ok(Some(json!({
                "items": found.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
                "why": why.trim(),
            })));
        }
        bail!("{}", refusal(&unanswered, found.len(), area));
    }
    if found.is_empty() {
        return Ok(None);
    }
    bail!(
        "{}",
        refusal(&found.iter().collect::<Vec<_>>(), found.len(), area)
    )
}

fn refusal(unanswered: &[&Match], total: usize, area: &str) -> String {
    let mut out = format!(
        "refused: {} open backlog item(s) of area {area} already read like this filing \
         (backlog eaa23544) — NOT filed, nothing written:",
        unanswered.len()
    );
    for m in unanswered.iter().take(NAMED) {
        out.push_str(&format!(
            "\n  {} \"{}\" — {} of {} words in common{}",
            m.id,
            m.title,
            m.shared,
            m.union,
            m.class
                .as_deref()
                .map(|c| format!(", defect class {c}"))
                .unwrap_or_default()
        ));
    }
    if unanswered.len() > NAMED {
        out.push_str(&format!("\n  … and {} more", unanswered.len() - NAMED));
    }
    let joinable = unanswered.iter().find_map(|m| m.class.as_deref());
    out.push_str("\nIf it is the same defect, add to that item rather than open another");
    match joinable {
        Some(c) => out.push_str(&format!(" (--defect-class {c} appends this filing to it).")),
        None => out.push('.'),
    }
    out.push_str(&format!(
        "\nIf it is not, file again with --not-duplicate-of <id> for each item named \
         ({total} matched) and --why '<how this one differs>'; both are recorded on the new \
         item as {NOT_DUPLICATE_OF_KEY}."
    ));
    out
}

/// The check `boss job file` runs before it creates a backlog-item:
/// read `area`'s open items whole, then [`judge`]. `Ok(None)` files as
/// before; `Ok(Some(record))` files with the record under
/// [`NOT_DUPLICATE_OF_KEY`]. A filing the check does not apply to
/// refuses a waiver rather than record one nothing judged.
pub(crate) async fn check(
    wire: &crate::steps::Wire,
    kind: &str,
    lane: Option<&str>,
    area: Option<&str>,
    title: &str,
    waiver: &Waiver,
) -> Result<Option<Value>> {
    let area = match area {
        Some(a) if applies(kind, lane) => a,
        _ => {
            if waiver.given() {
                bail!(
                    "--not-duplicate-of answers the near-duplicate check, which runs only on a \
                     backlog-item with an --area in the {} lanes — this filing is not checked",
                    LANES.map(InputChannel::label).join(", ")
                );
            }
            return Ok(None);
        }
    };
    let rows = crate::train::list_all_pages(|offset| async move {
        wire.call(reqwest::Method::GET, &area_query(area, offset), None)
            .await
    })
    .await?;
    judge(&matches(&rows, area, title), area, waiver)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn say(r: Result<Option<Value>>) -> String {
        format!("{:#}", r.unwrap_err())
    }

    #[test]
    fn a_title_said_again_in_other_words_is_near_and_a_different_subject_never_is() {
        // The same defect, reworded.
        assert!(
            near(
                "The probe reads an unconverged car as failed",
                "Probe reads unconverged car as failed again"
            )
            .is_some()
        );
        // Measured: templated alarms about DIFFERENT subjects share every
        // word, and are different items.
        for (a, b) in [
            (
                "ESTATE ALARM: disk_tight:cp-1 persisted 3 consecutive comparisons",
                "ESTATE ALARM: disk_tight:cp-2 persisted 3 consecutive comparisons",
            ),
            (
                "RESCOPE: urgent item 3d46864a open 3d, 3 runs, 3 cars landed — state its finish line",
                "RESCOPE: urgent item 7bfa8db1 open 3d, 8 runs, 5 cars landed — state its finish line",
            ),
            (
                "ESTATE ALARM: unit_unhealthy:forge/forge-converge.service persisted",
                "ESTATE ALARM: unit_unhealthy:forge/forge-netboot-allow.service persisted",
            ),
        ] {
            assert_eq!(near(a, b), None, "{a} / {b}");
        }
        // Unrelated words in one area.
        assert_eq!(
            near(
                "The gate runner loses its verdict during a roll",
                "Orient lists the dock twice"
            ),
            None
        );
        // The bound is inclusive and integer: 3 of 5 is 6/10.
        assert_eq!(
            near("alpha bravo charlie delta", "alpha bravo charlie echo"),
            Some((3, 5))
        );
        assert_eq!(
            near("alpha bravo delta", "alpha bravo echo"),
            None,
            "2 of 4"
        );
    }

    #[test]
    fn only_backlog_items_in_the_four_inflow_lanes_are_checked() {
        for lane in [
            "review-finding",
            "discovery-while-working",
            "pipeline-failure",
            "telemetry/monitoring",
        ] {
            assert!(applies("backlog-item", Some(lane)), "{lane}");
        }
        assert!(!applies("backlog-item", Some("roadmap")));
        assert!(!applies("backlog-item", None));
        assert!(!applies("agent-run", Some("review-finding")));
    }

    fn row(id: &str, area: &str, title: &str, at: &str) -> Value {
        json!({"id": id, "status": "open", "title": title, "opened_at": at,
               "metadata": {"area": area}})
    }

    const SAID: &str = "The probe reads an unconverged car as failed";
    const AGAIN: &str = "Probe reads unconverged car as failed again";

    #[test]
    fn matches_are_this_areas_open_items_oldest_first() {
        let mut classed = row("bbbbbbbb-2", "prove", SAID, "2026-11-02T00:00:00Z");
        classed["metadata"]["defect_class"] = json!("probe-reads-unconverged-as-failed");
        let mut closed = row("cccccccc-3", "prove", SAID, "2026-11-01T00:00:00Z");
        closed["status"] = json!("closed");
        let rows = [
            classed,
            row("aaaaaaaa-1", "prove", AGAIN, "2026-11-01T00:00:00Z"),
            closed,
            row("dddddddd-4", "jobs", SAID, "2026-10-01T00:00:00Z"),
            row(
                "eeeeeeee-5",
                "prove",
                "Orient lists the dock twice",
                "2026-10-01T00:00:00Z",
            ),
        ];
        let found = matches(&rows, "prove", SAID);
        let ids: Vec<&str> = found.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["aaaaaaaa-1", "bbbbbbbb-2"]);
        assert_eq!(
            found[1].class.as_deref(),
            Some("probe-reads-unconverged-as-failed")
        );
    }

    fn m(id: &str, class: Option<&str>) -> Match {
        Match {
            id: id.into(),
            title: SAID.into(),
            class: class.map(str::to_string),
            shared: 5,
            union: 6,
        }
    }

    #[test]
    fn a_near_duplicate_is_refused_naming_it_and_the_two_ways_on() {
        assert_eq!(judge(&[], "prove", &Waiver::default()).unwrap(), None);
        let found = [
            m("aaaaaaaa-1111", None),
            m("bbbbbbbb-2222", Some("probe-reads-unconverged-as-failed")),
        ];
        let said = say(judge(&found, "prove", &Waiver::default()));
        for needle in [
            "NOT filed",
            "aaaaaaaa-1111",
            "bbbbbbbb-2222",
            "5 of 6 words",
            "--defect-class probe-reads-unconverged-as-failed",
            "--not-duplicate-of",
            "--why",
        ] {
            assert!(said.contains(needle), "{needle}: {said}");
        }
    }

    #[test]
    fn a_waiver_must_answer_every_match_say_why_and_name_only_what_matched() {
        let found = [m("aaaaaaaa-1111", None), m("bbbbbbbb-2222", None)];
        let why = |ids: &[&str], why: Option<&str>| Waiver {
            ids: ids.iter().map(|s| s.to_string()).collect(),
            why: why.map(str::to_string),
        };
        // Both answered, by short id: the record names the full ids.
        assert_eq!(
            judge(
                &found,
                "prove",
                &why(&["aaaaaaaa", "bbbbbbbb-2222"], Some(" another car "))
            )
            .unwrap(),
            Some(json!({"items": ["aaaaaaaa-1111", "bbbbbbbb-2222"], "why": "another car"}))
        );
        // One left unanswered is still refused, naming it alone.
        let said = say(judge(&found, "prove", &why(&["aaaaaaaa"], Some("x"))));
        assert!(
            said.contains("bbbbbbbb-2222") && !said.contains("aaaaaaaa-1111"),
            "{said}"
        );
        // No reason, no ids, a too-short id, or an id nothing matched.
        assert!(
            say(judge(
                &found,
                "prove",
                &why(&["aaaaaaaa", "bbbbbbbb"], None)
            ))
            .contains("--why")
        );
        assert!(
            say(judge(
                &found,
                "prove",
                &why(&["aaaaaaaa", "bbbbbbbb"], Some("  "))
            ))
            .contains("--why")
        );
        assert!(say(judge(&found, "prove", &why(&[], Some("x")))).contains("no id"));
        assert!(
            say(judge(
                &found,
                "prove",
                &why(&["aaaa", "bbbbbbbb"], Some("x"))
            ))
            .contains("aaaa")
        );
        let stray = say(judge(&[], "prove", &why(&["ffffffff"], Some("x"))));
        assert!(
            stray.contains("ffffffff") && stray.contains("without the flag"),
            "{stray}"
        );
    }

    #[test]
    fn the_refusal_names_at_most_five_and_counts_the_rest() {
        let found: Vec<Match> = (0..7).map(|i| m(&format!("{i}0000000-x"), None)).collect();
        let said = say(judge(&found, "prove", &Waiver::default()));
        assert!(
            said.contains("40000000-x") && !said.contains("50000000-x"),
            "{said}"
        );
        assert!(said.contains("and 2 more"), "{said}");
    }

    #[test]
    fn the_area_read_filters_on_the_area_and_pages() {
        let q = area_query("infra/forge", 500);
        assert!(
            q.starts_with("/api/jobs?kind=backlog-item&status=open&limit=500&offset=500&metadata=")
        );
        assert!(q.contains("infra%2Fforge"), "{q}");
    }
}
