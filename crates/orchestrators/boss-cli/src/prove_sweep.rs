//! `boss prove --sweep [--since <date>]` — the recorded proofs a probe
//! rule now refuses (design acadeac5, the design half of backlog
//! a8f353fd).
//!
//! WHY A VERB. A recorded proof stays pinned to the rule it was judged
//! under: a rule that tightens is a fact about the rule, not about the
//! car, and the record keeps the proof as it was with any correction
//! beside it. So nothing re-judges proofs on its own when a predicate
//! changes. `boss prove --recheck` re-runs ONE recorded probe against
//! `admit()`'s refusals, and the one sweep before this verb was by hand:
//! item 002f5f31's builder swept 1,855 ship-a-change cars to find 14,
//! three of them PROVEN on an uncovered live check with no correction.
//! A dispatcher rule off the merge was the other option and was not
//! taken: it would have to know which merges tighten a predicate, and
//! that is a judgement, not a fact the merge carries.
//!
//! WHAT IT DOES. It reads every car (paged to `.total`, the one car
//! query), takes each car's recorded PROOF — the `proven` step's, or the
//! newest `reproof`, exactly the proof `--recheck` would re-run — and
//! judges its probe against the CURRENT rules, with the claim and date
//! THAT proof was recorded with (a reproof carries its own `verified`
//! and `recorded_at`), calling the same `boss_jobs::probe` predicates
//! the gate and `boss prove` call. It prints every refused car that
//! carries no standing correction naming that rule, and names every
//! completed proof it could not read as NOT JUDGED, so nothing it skipped
//! reads as clean (review b515302c). It WRITES NOTHING: a correction
//! needs a fresh measurement, which a sweep cannot supply, so each named
//! car is corrected through `boss correct <car> --step proven --field
//! proof`, naming the rule.

use anyhow::Result;
use serde_json::Value;

/// One recorded proof a current rule refuses, on a car that carries no
/// correction naming that rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finding {
    pub car: String,
    pub title: String,
    /// When the judged proof was recorded, as the record says it: the
    /// proven step's completion, or the reproof's `recorded_at`.
    pub proven_at: String,
    /// The rule id, as `boss_jobs::probe` declares it.
    pub rule: &'static str,
    /// Standing corrections on the proof that do NOT name this rule.
    /// Said beside the finding, because a reader deciding whether a
    /// correction is owed should see that the car was corrected for
    /// something.
    pub other_proof_corrections: usize,
    /// `rule: reason` when the proof was recorded past a door's refusal
    /// (the proof's `overridden`), so the corrector sees that someone
    /// argued past a rule, and why, without reading the car (N1).
    pub overridden: Option<String>,
}

/// A completed proof the sweep could not read, so could not judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unjudged {
    pub car: String,
    pub title: String,
    pub proven_at: String,
    /// What the reader refused, in its own words.
    pub why: String,
}

/// What a sweep read and found.
#[derive(Debug, Default)]
pub(crate) struct Sweep {
    /// Cars carrying a recorded proof inside the window — the ones judged.
    pub judged: usize,
    pub findings: Vec<Finding>,
    /// Completed proofs inside the window the sweep could not read: a
    /// proof that is not JSON, or has no `probe`. Named, never skipped,
    /// because a proof nobody could judge is not a proof the rules admit
    /// (review b515302c B3).
    pub unreadable: Vec<Unjudged>,
    /// Completed `proven` steps inside the window that carry no proof at
    /// all — filled by hand or before proof was mechanised. Counted, so
    /// read minus judged is accounted for; there is no probe to judge.
    pub without_probe: usize,
}

/// The rules a recorded proof is judged against: every probe rule a
/// door REFUSES under a rule id, each called through its own
/// `boss_jobs::probe` predicate, so a predicate that tightens is swept
/// with no second copy of it here. Three refusals of `boss gate
/// --park-probe` are left out on purpose — a tool the forge lacks, a
/// `cd`, an actor assignment — because they ask where a probe can RUN,
/// which a landed proof already answered by running; they say nothing
/// about whether what it recorded can be trusted. The warnings are left
/// out because a door admits them.
pub(crate) fn refusing_rules(probe: &str, verified: &str) -> Vec<&'static str> {
    use boss_jobs::probe as p;
    [
        (
            p::reads_the_sor_unidentified(probe).is_some(),
            p::UNIDENTIFIED_RULE,
        ),
        (
            p::reads_git_time_with_an_offset(probe).is_some(),
            p::GIT_TIME_RULE,
        ),
        (
            p::reads_the_callers_own_queue(probe).is_some(),
            p::CALLERS_OWN_QUEUE_RULE,
        ),
        (
            p::a_tree_read_under_a_production_claim(probe, verified).is_some(),
            p::PRODUCTION_CLAIM_RULE,
        ),
        (
            p::clears_a_caller_from_the_gate_log_alone(probe).is_some(),
            p::GATE_LOG_ALONE_RULE,
        ),
        (p::pins_file_bytes(probe).is_some(), p::PINNED_BYTES_RULE),
    ]
    .into_iter()
    .filter_map(|(refused, rule)| refused.then_some(rule))
    .collect()
}

/// Whether a correction on the car's proof names `rule` — by its id or
/// by the predicate's own function name, the two spellings a reader
/// meets (`reads-git-time-with-an-offset`, `reads_git_time_with_an_offset`).
fn names_rule(correction: &Value, rule: &str) -> bool {
    let snake = rule.replace('-', "_");
    ["should_read", "why"].iter().any(|k| {
        correction
            .get(*k)
            .and_then(Value::as_str)
            .is_some_and(|t| t.contains(rule) || t.contains(&snake))
    })
}

/// The car's STANDING corrections to its proof (`boss correct --field
/// proof`). A correction is withdrawn only by appending an entry that
/// carries `withdraws: <index>` into the whole list (boss-jobs
/// `corrections.rs`), and that entry copies the target's `field`. So
/// neither a withdrawal nor the entry it withdraws corrects anything:
/// both are dropped here, or a retracted correction — or a withdrawal
/// whose own `why` names the rule — would clear the car (review
/// b515302c B1).
fn proof_corrections(car: &Value) -> Vec<&Value> {
    let all: Vec<&Value> = car
        .pointer(&format!(
            "/metadata/{}",
            boss_jobs::corrections::CORRECTIONS_KEY
        ))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let withdrawn: Vec<u64> = all
        .iter()
        .filter_map(|c| c.get("withdraws").and_then(Value::as_u64))
        .collect();
    all.into_iter()
        .enumerate()
        .filter(|(i, c)| c.get("withdraws").is_none() && !withdrawn.contains(&(*i as u64)))
        .map(|(_, c)| c)
        .filter(|c| c.get("field").and_then(Value::as_str) == Some("proof"))
        .collect()
}

/// `rule: reason` from a proof recorded past a refusal.
fn override_note(overridden: Option<&Value>) -> Option<String> {
    let o = overridden?;
    let text = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or("?");
    Some(format!("{}: {}", text("rule"), text("reason")))
}

/// Judge every car's recorded proof against the current rules. A car
/// is judged when its `proven` step is completed and carries a proof
/// (or a `reproof` supersedes it) — the proof `--recheck` would re-run;
/// an attempt that settled nothing is not a proof and is not judged.
/// The proof is judged with the claim (`verified`) and date it was
/// recorded with: a reproof's own, else the step's. `since` keeps
/// proofs recorded at or after it; a time the record does not hold in a
/// readable form is judged rather than dropped, and a proof that cannot
/// be read is named NOT JUDGED rather than skipped, because a sweep
/// that skips what it cannot date or read reads as clean.
pub(crate) fn sweep(cars: &[Value], since: Option<chrono::DateTime<chrono::Utc>>) -> Sweep {
    let mut out = Sweep::default();
    for car in cars {
        let Some(step) = crate::prove::proven_step_unattended(car) else {
            continue;
        };
        if step.get("status").and_then(Value::as_str) != Some("completed") {
            continue;
        }
        let text = |v: Option<&Value>, k: &str| {
            v.and_then(|v| v.get(k))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let step_md = step.get("metadata");
        // WHICH RECORD THE PROOF CAME FROM decides its claim and date
        // (review b515302c B2): the reproof `recorded_probe_for` reads in
        // preference carries its own `verified` and `recorded_at`. A
        // reproof that restated no claim keeps the step's.
        let reproof = crate::prove::newest_reproof(car);
        let (proven_at, verified) = match reproof {
            Some(r) => (
                text(Some(r), "recorded_at"),
                r.get("verified")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| text(step_md, "verified")),
            ),
            None => (text(Some(step), "completed_at"), text(step_md, "verified")),
        };
        let at = chrono::DateTime::parse_from_rfc3339(&proven_at)
            .ok()
            .map(|t| t.with_timezone(&chrono::Utc));
        if let (Some(since), Some(at)) = (since, at)
            && at < since
        {
            continue;
        }
        let id = text(Some(car), "id");
        let title = text(Some(car), "title");
        let holds_a_proof = reproof.is_some()
            || step_md
                .and_then(|m| m.get("proof"))
                .is_some_and(|p| !p.is_null());
        let recorded = match crate::prove::recorded_probe_for(car, step) {
            Ok(r) if r.source == crate::prove::Source::Proof => r,
            unread if holds_a_proof => {
                out.unreadable.push(Unjudged {
                    car: id,
                    title,
                    proven_at,
                    why: match unread {
                        Err(e) => e.to_string(),
                        Ok(_) => "the recorded proof is blank".to_string(),
                    },
                });
                continue;
            }
            _ => {
                out.without_probe += 1;
                continue;
            }
        };
        out.judged += 1;
        let corrections = proof_corrections(car);
        for rule in refusing_rules(&recorded.probe, &verified) {
            let (naming, other): (Vec<&Value>, Vec<&Value>) =
                corrections.iter().partition(|c| names_rule(c, rule));
            if !naming.is_empty() {
                continue;
            }
            out.findings.push(Finding {
                car: id.clone(),
                title: title.clone(),
                proven_at: proven_at.clone(),
                rule,
                other_proof_corrections: other.len(),
                overridden: override_note(recorded.overridden.as_ref()),
            });
        }
    }
    out
}

/// `--since`: a date (`2026-10-01`, midnight UTC) or an RFC 3339 instant.
pub(crate) fn parse_since(raw: &str) -> Result<chrono::DateTime<chrono::Utc>> {
    let raw = raw.trim();
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Ok(t.with_timezone(&chrono::Utc));
    }
    let day = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|_| {
        anyhow::anyhow!("--since {raw:?} is neither a date (2026-10-01) nor an RFC 3339 instant")
    })?;
    Ok(day.and_time(chrono::NaiveTime::MIN).and_utc())
}

/// What the verb prints: one line per finding, then the count of what
/// was read and judged, so an empty sweep says how much it looked at.
pub(crate) fn render(s: &Sweep, read: usize, since: Option<&str>) -> String {
    let mut out = String::new();
    for f in &s.findings {
        out.push_str(&format!(
            "{}  {}  proven {}  {}\n",
            f.car, f.rule, f.proven_at, f.title
        ));
        if f.other_proof_corrections > 0 {
            out.push_str(&format!(
                "    carries {} proof correction(s), none naming {}\n",
                f.other_proof_corrections, f.rule
            ));
        }
        if let Some(o) = &f.overridden {
            out.push_str(&format!("    recorded past a refusal of {o}\n"));
        }
    }
    for u in &s.unreadable {
        out.push_str(&format!(
            "{}  NOT JUDGED: {}  proven {}  {}\n",
            u.car, u.why, u.proven_at, u.title
        ));
    }
    let window = since.map(|s| format!(" since {s}")).unwrap_or_default();
    out.push_str(&format!(
        "boss prove --sweep: read {read} cars, judged {} recorded proofs{window}; {} refused \
         by a current probe rule with no correction naming it; {} completed proof(s) NOT \
         JUDGED because they could not be read; {} completed with no recorded probe.\n",
        s.judged,
        s.findings.len(),
        s.unreadable.len(),
        s.without_probe
    ));
    if !s.findings.is_empty() {
        out.push_str(
            "This verb writes nothing. Correct each with a fresh measurement, naming the \
             rule: boss correct <car> --step proven --field proof --reads-file <f> \
             --should-read-file <f>.\n",
        );
    }
    out
}

/// [`sweep`] over a read that must hold cars. Zero rows is refused: the
/// car population is never empty, so an empty read is a denied scope or
/// a wrong target (a dark instance answers `total: 0`), and reporting
/// "0 refused" over it would read exactly like a clean sweep.
pub(crate) fn judged(
    cars: &[Value],
    since: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Sweep> {
    if cars.is_empty() {
        anyhow::bail!(
            "boss prove --sweep: read 0 cars. The car population is never empty, so this \
             is a denied scope or a wrong target, not a clean sweep; nothing was judged"
        );
    }
    Ok(sweep(cars, since))
}

/// The verb: read every car through the signed jobs-API door, paged to
/// `.total` (`sor_client::all_cars_at`), judge, print. Writes nothing.
pub(crate) async fn run(since: Option<String>) -> Result<()> {
    let window = since.as_deref().map(parse_since).transpose()?;
    let http = crate::sor_client::machine_client()?;
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let cars = crate::sor_client::all_cars_at(&http, &base).await?;
    let s = judged(&cars, window)?;
    print!("{}", render(&s, cars.len(), since.as_deref()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A probe the git-date rule refuses (c0ac92b8) — a committer date
    /// read with its offset — standing in for any tightened predicate.
    const REFUSED: &str = "t=$(git log -1 --format=%cI HEAD); [ \"$t\" \\> 2026-10-01 ] && echo ok";
    /// A probe every current rule admits.
    const ADMITTED: &str = "git show HEAD:crates/x/src/lib.rs | grep -c '^pub fn y(' && echo ok";

    fn car(id: &str, probe: &str, proven_at: &str, corrections: Value) -> Value {
        let proof = json!({"probe": probe, "expect": "ok", "exit": 0}).to_string();
        json!({
            "id": id,
            "title": format!("car {id}"),
            "metadata": {"corrections": corrections},
            "steps": [{
                "id": format!("s-{id}"),
                "spec_slug": "proven",
                "title": "Proven in prod",
                "status": "completed",
                "completed_at": proven_at,
                "metadata": {"proof": proof, "verified": "the definition exists"},
            }],
        })
    }

    /// Design acadeac5 point 4: two cars with recorded probes, one the
    /// tightened rule refuses and one it admits, plus one refused car
    /// already carrying a correction naming the rule. The sweep names
    /// exactly the first.
    #[test]
    fn the_sweep_names_exactly_the_refused_proof_that_carries_no_correction() {
        let corrected = json!([{
            "field": "proof",
            "step": "s-c",
            "reads": "git log -1 --format=%cI HEAD",
            "should_read": format!(
                "re-measured 2026-11-25: the claim holds (rule {})",
                boss_jobs::probe::GIT_TIME_RULE
            ),
        }]);
        let cars = [
            car("a", REFUSED, "2026-10-10T14:00:18Z", Value::Null),
            car("b", ADMITTED, "2026-10-10T14:00:18Z", Value::Null),
            car("c", REFUSED, "2026-10-10T14:00:18Z", corrected),
        ];
        let s = sweep(&cars, None);
        assert_eq!(s.judged, 3, "{s:?}");
        assert_eq!(
            s.findings,
            vec![Finding {
                car: "a".into(),
                title: "car a".into(),
                proven_at: "2026-10-10T14:00:18Z".into(),
                rule: boss_jobs::probe::GIT_TIME_RULE,
                other_proof_corrections: 0,
                overridden: None,
            }],
        );
    }

    /// A correction that names something else is not this rule's
    /// correction — the car stays named, and the other correction is
    /// counted beside it. The 11-14 corrections on the 002f5f31 cars
    /// read this way: they name the item, not the rule.
    #[test]
    fn a_correction_naming_another_rule_does_not_clear_the_car() {
        let other = json!([{"field": "proof", "should_read": "the live half was uncovered"}]);
        let s = sweep(&[car("a", REFUSED, "2026-10-10T14:00:18Z", other)], None);
        assert_eq!(s.findings.len(), 1, "{s:?}");
        assert_eq!(s.findings[0].other_proof_corrections, 1);
    }

    /// The rule may be named in either spelling: its id or the
    /// predicate's own function name.
    #[test]
    fn a_correction_naming_the_predicate_function_clears_the_car() {
        let named =
            json!([{"field": "proof", "why": "reads_git_time_with_an_offset: re-measured"}]);
        let s = sweep(&[car("a", REFUSED, "2026-10-10T14:00:18Z", named)], None);
        assert!(s.findings.is_empty(), "{s:?}");
    }

    /// `--since` judges only proofs recorded at or after it, and an
    /// unproven car (no completed proof) is never judged.
    #[test]
    fn since_bounds_the_window_and_an_unproven_car_is_not_judged() {
        let mut unproven = car("u", REFUSED, "2026-11-01T00:00:00Z", Value::Null);
        unproven["steps"][0]["status"] = json!("ready");
        unproven["steps"][0]["metadata"] = json!({});
        let cars = [
            car("old", REFUSED, "2026-09-01T00:00:00Z", Value::Null),
            car("new", REFUSED, "2026-11-01T00:00:00Z", Value::Null),
            unproven,
        ];
        let since = parse_since("2026-10-01").unwrap();
        let s = sweep(&cars, Some(since));
        assert_eq!(s.judged, 1, "{s:?}");
        let named: Vec<&str> = s.findings.iter().map(|f| f.car.as_str()).collect();
        assert_eq!(named, ["new"]);
    }

    /// `--sweep` takes no car and nothing that records; every other
    /// `boss prove` still needs its car.
    #[test]
    fn the_sweep_parses_alone_and_a_car_is_still_required_without_it() {
        use clap::Parser;
        let ok = crate::Cli::try_parse_from(["boss", "prove", "--sweep", "--since", "2026-10-01"]);
        assert!(ok.is_ok(), "{:?}", ok.err());
        for bad in [
            vec!["boss", "prove", "--sweep", "abcd1234"],
            vec!["boss", "prove", "--sweep", "--recheck"],
            vec!["boss", "prove", "--since", "2026-10-01", "abcd1234"],
            vec!["boss", "prove", "--recheck"],
        ] {
            assert!(crate::Cli::try_parse_from(&bad).is_err(), "{bad:?} parsed");
        }
    }

    /// A read that returned no cars at all is refused, never reported
    /// as a clean sweep: the car population is never empty, so zero
    /// rows is a denied scope or a wrong target (a dark instance
    /// answers `total: 0`), and "0 refused" over it would read exactly
    /// like a sweep that found nothing (builder rule 21, class 2).
    #[test]
    fn a_read_of_no_cars_is_refused_rather_than_reported_clean() {
        let err = judged(&[], None).unwrap_err().to_string();
        assert!(err.contains("read 0 cars"), "{err}");
        let s = judged(
            &[car("b", ADMITTED, "2026-10-10T14:00:18Z", Value::Null)],
            None,
        )
        .expect("a non-empty read is judged");
        assert_eq!(s.judged, 1, "{s:?}");
    }

    /// An empty sweep still says how much it read and judged — a bare
    /// silence would read the same as a sweep that never ran.
    #[test]
    fn an_empty_sweep_says_what_it_read() {
        let text = render(&Sweep::default(), 1855, Some("2026-10-01"));
        assert!(
            text.contains("read 1855 cars, judged 0 recorded proofs since 2026-10-01; 0 refused"),
            "{text}"
        );
    }

    /// Review b515302c B1: a correction is withdrawn only by appending
    /// `{field, withdraws: <index>, why}` (boss-jobs corrections.rs),
    /// so neither the withdrawn entry nor the withdrawal is a correction
    /// of the proof. A car whose only correction naming the rule was
    /// withdrawn is named again; a withdrawal whose own `why` names the
    /// rule clears nothing; and a withdrawal of some OTHER entry leaves
    /// the naming correction standing.
    #[test]
    fn a_withdrawn_correction_does_not_clear_the_car() {
        let rule = boss_jobs::probe::GIT_TIME_RULE;
        let withdrawn = json!([
            {"field": "proof", "step": "s-a", "should_read": format!("re-measured (rule {rule})")},
            {"field": "proof", "step": "s-a", "withdraws": 0, "why": "that re-measurement was wrong"},
        ]);
        let why_names_it = json!([
            {"field": "proof", "step": "s-b", "should_read": "the live half was uncovered"},
            {"field": "proof", "step": "s-b", "withdraws": 0, "why": format!("superseded; see {rule}")},
        ]);
        let other_withdrawn = json!([
            {"field": "proof", "step": "s-c", "should_read": format!("re-measured (rule {rule})")},
            {"field": "proof", "step": "s-c", "should_read": "an unrelated sentence"},
            {"field": "proof", "step": "s-c", "withdraws": 1, "why": "not about this proof"},
        ]);
        let cars = [
            car("a", REFUSED, "2026-10-10T14:00:18Z", withdrawn),
            car("b", REFUSED, "2026-10-10T14:00:18Z", why_names_it),
            car("c", REFUSED, "2026-10-10T14:00:18Z", other_withdrawn),
        ];
        let s = sweep(&cars, None);
        let named: Vec<(&str, usize)> = s
            .findings
            .iter()
            .map(|f| (f.car.as_str(), f.other_proof_corrections))
            .collect();
        assert_eq!(named, [("a", 0), ("b", 0)], "{s:?}");
    }

    /// Review b515302c B2: a `reproof` supersedes the step's proof, and
    /// it records its OWN `verified` and `recorded_at` (prove.rs, the
    /// `--replace` write). The sweep judges the reproof's probe against
    /// the reproof's claim, windows `--since` on the reproof's date, and
    /// prints that date — never the original step's.
    #[test]
    fn a_reproof_is_judged_with_its_own_claim_and_date() {
        let production = "The flow endpoint answers in seconds.";
        let source = "the definition exists";
        let reproof = |verified: &str| {
            json!([{
                "proof": json!({"probe": ADMITTED, "expect": "ok", "exit": 0}).to_string(),
                "verified": verified,
                "recorded_at": "2026-12-02T10:00:00Z",
            }])
        };
        // Proven in October under a SOURCE claim, re-proven in December
        // under a PRODUCTION claim over the same tree read.
        let mut now_claims_production = car("p", ADMITTED, "2026-10-10T14:00:18Z", Value::Null);
        now_claims_production["metadata"]["reproof"] = reproof(production);
        // The opposite: the original claim was production, the reproof
        // restated it as the source claim the tree read proves.
        let mut now_claims_source = car("s", ADMITTED, "2026-10-10T14:00:18Z", Value::Null);
        now_claims_source["steps"][0]["metadata"]["verified"] = json!(production);
        now_claims_source["metadata"]["reproof"] = reproof(source);

        let since = parse_since("2026-12-01").unwrap();
        let s = sweep(&[now_claims_production, now_claims_source], Some(since));
        assert_eq!(s.judged, 2, "both reproofs fall inside the window: {s:?}");
        let named: Vec<(&str, &str, &str)> = s
            .findings
            .iter()
            .map(|f| (f.car.as_str(), f.rule, f.proven_at.as_str()))
            .collect();
        assert_eq!(
            named,
            [(
                "p",
                boss_jobs::probe::PRODUCTION_CLAIM_RULE,
                "2026-12-02T10:00:00Z"
            )],
            "{s:?}"
        );
    }

    /// Review b515302c B3: a completed proof the sweep cannot read is
    /// neither judged nor dropped in silence — it is named NOT JUDGED,
    /// with why, and counted in the summary. A completed step that
    /// carries no proof at all is counted beside it, so read minus
    /// judged is accounted for.
    #[test]
    fn a_completed_proof_that_cannot_be_read_is_named_not_judged() {
        let mut garbled = car("g", REFUSED, "2026-10-10T14:00:18Z", Value::Null);
        garbled["steps"][0]["metadata"]["proof"] = json!("{not json");
        let mut no_probe = car("n", REFUSED, "2026-10-10T14:00:18Z", Value::Null);
        no_probe["steps"][0]["metadata"]["proof"] = json!(json!({"expect": "ok"}).to_string());
        let mut by_hand = car("h", REFUSED, "2026-10-10T14:00:18Z", Value::Null);
        by_hand["steps"][0]["metadata"] = json!({"verified": "checked by hand"});
        let s = sweep(&[garbled, no_probe, by_hand], None);
        assert_eq!(s.judged, 0, "{s:?}");
        assert!(s.findings.is_empty(), "{s:?}");
        let text = render(&s, 3, None);
        for line in [
            "g  NOT JUDGED",
            "n  NOT JUDGED",
            "not readable JSON",
            "no `probe`",
        ] {
            assert!(text.contains(line), "{line:?} missing from:\n{text}");
        }
        assert!(!text.contains("h  NOT JUDGED"), "{text}");
        assert!(
            text.contains(
                "2 completed proof(s) NOT JUDGED because they could not be read; \
                 1 completed with no recorded probe"
            ),
            "{text}"
        );
    }

    /// Review b515302c N1: a proof recorded past a refusal says so
    /// beside the finding — the rule argued past and the reason given —
    /// so the corrector need not read the car to learn it.
    #[test]
    fn an_overridden_proof_says_what_was_argued_past() {
        let mut argued = car("o", REFUSED, "2026-10-10T14:00:18Z", Value::Null);
        argued["steps"][0]["metadata"]["proof"] = json!(
            json!({
                "probe": REFUSED,
                "expect": "ok",
                "overridden": {"rule": boss_jobs::probe::GIT_TIME_RULE, "reason": "both sides UTC"},
            })
            .to_string()
        );
        let s = sweep(&[argued], None);
        let text = render(&s, 1, None);
        assert!(
            text.contains(&format!(
                "recorded past a refusal of {}: both sides UTC",
                boss_jobs::probe::GIT_TIME_RULE
            )),
            "{text}"
        );
    }

    #[test]
    fn the_rules_are_the_probe_modules_own_predicates() {
        assert_eq!(
            refusing_rules(REFUSED, "the definition exists"),
            [boss_jobs::probe::GIT_TIME_RULE]
        );
        assert!(refusing_rules(ADMITTED, "the definition exists").is_empty());
    }
}
