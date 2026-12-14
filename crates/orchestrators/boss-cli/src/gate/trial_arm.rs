//! ONE ARM OF THE GATE-WIDTH TRIAL, gated through the ordinary verb
//! (backlog 4d3550a8, design f9cad6eb with D5 as amended by David on
//! 2026-11-27: each arm is a gate on the gates station's own capacity,
//! one arm at a time, launched only 06:00-14:00Z).
//!
//! Measured 2026-12-06 on origin/main 0f2e21a171 (run d0c9d620): the seed
//! freeze, the sidecar and drive-pressure readings and the decision rule
//! (`infra/gate-runner/trial-width-decision.py`) were all on main, and
//! nothing could run ONE full gate at an arm's widths. The test width was
//! settable only by hand in `cargo-test-wide.sh`, RUST_TEST_THREADS was
//! run.sh's default 2, and the sidecar's cap was the manifest's literal
//! `max_connections=100`. This is that launcher: `boss gate <branch>
//! --trial <protocol-experiment> --arm A|B|C`.
//!
//! WHAT IT DOES NOT DO. It does not freeze the seed (`gate-seed-trial`
//! does, and refuses a trial that is not a protocol-experiment); run.sh
//! already skips its refresh against a frozen seed (exit 4, "a trial
//! froze the seed"). It does not judge the arms: the decision script
//! does, from the receipts this records.

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Timelike, Utc};
use serde_json::{Value, json};

/// The three arms, ONE table: (arm, test binaries at once, test threads
/// in each, the Postgres sidecar's max_connections). It must equal
/// `ARM_CONFIG` in infra/gate-runner/trial-width-decision.py, which judges
/// the receipts by these numbers. A pin reads that file and holds the
/// two equal, so an arm cannot run at widths the judge would refuse.
pub(crate) const ARMS: [(&str, u32, u32, u32); 3] =
    [("A", 4, 2, 100), ("B", 6, 2, 150), ("C", 4, 4, 100)];

/// The UTC hours D5 admits an arm in: from 06:00 up to (not at) 14:00.
pub(crate) const WINDOW_UTC: (u32, u32) = (6, 14);

/// The gate-run metadata key an arm is recorded under. One key, so the
/// "another arm is open" read and the decision's receipts read the
/// same field.
pub(crate) const KEY: &str = "trial_arm";

/// The sidecar's cap in the manifest's args, quoted as the args spell
/// it. The comment above those args mentions the same number unquoted,
/// which is why the quotes are part of what is matched.
const SIDECAR_CAP: &str = "\"max_connections=100\"";

/// The kind a trial must be: `gate-seed-trial` refuses any other, so an
/// arm of anything else could never have a frozen seed under it.
const TRIAL_KIND: &str = "protocol-experiment";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrialArm {
    pub trial: String,
    pub arm: &'static str,
    pub binaries: u32,
    pub threads: u32,
    pub max_connections: u32,
}

impl TrialArm {
    /// The arm the two flags name, or a refusal naming what was wrong.
    pub(crate) fn parse(trial: &str, arm: &str) -> Result<Self> {
        let trial = uuid::Uuid::parse_str(trial.trim())
            .map_err(|_| {
                anyhow!(
                    "boss gate --trial: '{trial}' is not a full protocol-experiment uuid; an arm \
                     names its trial exactly, never by prefix"
                )
            })?
            .to_string();
        let wanted = arm.trim().to_ascii_uppercase();
        let &(arm, binaries, threads, max_connections) =
            ARMS.iter().find(|row| row.0 == wanted).ok_or_else(|| {
                anyhow!("boss gate --arm: '{arm}' is not an arm of the width trial (A, B or C)")
            })?;
        Ok(Self {
            trial,
            arm,
            binaries,
            threads,
            max_connections,
        })
    }

    /// What the gate-run carries under [`KEY`]: the arm and the widths it
    /// was HANDED. The receipt's runtime evidence says what actually ran.
    pub(crate) fn record(&self) -> Value {
        json!({
            "trial": self.trial,
            "arm": self.arm,
            "test_binaries": self.binaries,
            "test_threads": self.threads,
            "max_connections": self.max_connections,
        })
    }
}

/// Every reason an arm is refused BEFORE a packet is filed, from
/// observations alone; `None` admits it.
///
/// * `mode` is the normalized mode: an arm is a FULL gate ("").
/// * `queued`: an arm never waits in the line. Admitted while the gates
///   station has capacity free, it starts inside the window; queued, it
///   would start whenever capacity freed, perhaps after 14:00.
/// * `park_set`: an arm measures a frozen head; it files no car.
/// * `trial_row`: the trial's own row as the jobs API served it, `None`
///   when it answered no such job.
/// * `open` and `total`: the open gate-runs as read, and the count the
///   API says exists. A page shorter than its total is refused rather
///   than read as "no other arm" (a denied or partial read is not a
///   fact).
#[allow(clippy::too_many_arguments)]
pub(crate) fn refusal(
    arm: &TrialArm,
    now: DateTime<Utc>,
    mode: &str,
    queued: bool,
    park_set: bool,
    trial_row: Option<&Value>,
    open: &[Value],
    total: Option<u64>,
) -> Option<String> {
    let name = format!("trial arm {} of {}", arm.arm, arm.trial);
    let (from, to) = WINDOW_UTC;
    if !(from..to).contains(&now.hour()) {
        return Some(format!(
            "boss gate: REFUSED {name} at {} - an arm launches only from {from:02}:00 up to \
             {to:02}:00 UTC (design f9cad6eb D5, amended 2026-11-27), so its gate never shares \
             the drive with the day's trains",
            now.format("%H:%MZ")
        ));
    }
    if !mode.is_empty() {
        return Some(format!(
            "boss gate: REFUSED {name} in mode '{mode}' - an arm is a full gate; the six \
             receipts are compared run for run"
        ));
    }
    if park_set {
        return Some(format!(
            "boss gate: REFUSED {name} with --park-* - an arm measures the trial's frozen head \
             and files no car"
        ));
    }
    if queued {
        return Some(format!(
            "boss gate: REFUSED {name} - the gates station is at capacity, and an arm is \
             admitted only while capacity is free: queued, it would start whenever capacity \
             freed, perhaps after {to:02}:00 UTC"
        ));
    }
    let Some(row) = trial_row else {
        return Some(format!(
            "boss gate: REFUSED {name} - the jobs API answered no such trial"
        ));
    };
    let kind = row.get("kind").and_then(Value::as_str).unwrap_or("?");
    if kind != TRIAL_KIND {
        return Some(format!(
            "boss gate: REFUSED {name} - {} is a {kind}, not a {TRIAL_KIND}; gate-seed-trial \
             freezes the seed only for a {TRIAL_KIND}",
            arm.trial
        ));
    }
    let status = row.get("status").and_then(Value::as_str).unwrap_or("?");
    if status != "open" {
        return Some(format!(
            "boss gate: REFUSED {name} - the trial is {status}; a closed trial takes no arm"
        ));
    }
    let read = open.len() as u64;
    match total {
        Some(total) if total <= read => {}
        Some(total) => {
            return Some(format!(
                "boss gate: REFUSED {name} - the open gate-runs read {read} of {total}, so \
                 whether another arm is open is unknown; refused rather than read as none"
            ));
        }
        None => {
            return Some(format!(
                "boss gate: REFUSED {name} - the open gate-runs page carried no total, so \
                 whether another arm is open is unknown; refused rather than read as none"
            ));
        }
    }
    let other = open.iter().find_map(|row| {
        let held = row.pointer(&format!("/metadata/{KEY}"))?;
        (!held.is_null()).then(|| {
            let id = row.get("id").and_then(Value::as_str).unwrap_or("?");
            let which = held.get("arm").and_then(Value::as_str).unwrap_or("?");
            format!("{} (arm {which})", &id[..8.min(id.len())])
        })
    });
    other.map(|other| {
        format!(
            "boss gate: REFUSED {name} - gate-run {other} is still open; the trial runs one arm \
             at a time, so no two arms share the drive"
        )
    })
}

/// What the RESIDENT does with an accepted arm when it would otherwise
/// send it (review d8454f22 findings 1 and 2). The CLI's refusal above
/// reads the clock and the open gate-runs once, at submission; the
/// resident may hold the request while capacity is taken and send it
/// later, and two submissions on different heads can both pass that one
/// census. So the launch is judged again here, by the single owner that
/// sends, at the moment it would send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AtLaunch {
    /// Send it.
    Go,
    /// Another arm holds capacity: keep its place, say why.
    Wait(String),
    /// The window closed while it waited: it never launches.
    Never(String),
}

/// `held` is the packet's [`KEY`] record; `now` the pass's clock;
/// `live_arm` the packet of an arm already holding capacity (live,
/// possibly sent, or sent earlier in this pass), if any.
pub(crate) fn at_launch(held: &Value, now: DateTime<Utc>, live_arm: Option<&str>) -> AtLaunch {
    let arm = held.get("arm").and_then(Value::as_str).unwrap_or("?");
    let (from, to) = WINDOW_UTC;
    if !(from..to).contains(&now.hour()) {
        return AtLaunch::Never(format!(
            "trial arm {arm} was still unsent at {}: an arm launches only from {from:02}:00 up \
             to {to:02}:00 UTC (design f9cad6eb D5, amended 2026-11-27), judged when it would \
             be sent, so it never launches; gate it again inside the next window",
            now.format("%H:%MZ")
        ));
    }
    match live_arm {
        Some(other) => AtLaunch::Wait(format!(
            "trial arm {arm} waits: gate-run {} is an arm holding capacity, and the trial runs \
             one arm at a time",
            &other[..8.min(other.len())]
        )),
        None => AtLaunch::Go,
    }
}

/// The (trial, arm) a row's [`KEY`] record names, if it carries one.
fn identity(row: &Value) -> Option<(String, String)> {
    let held = row
        .pointer(&format!("/metadata/{KEY}"))
        .filter(|v| !v.is_null())?;
    let field = |k| {
        held.get(k)
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string()
    };
    Some((field("trial"), field("arm")))
}

/// Whether an open gate-run found at this branch@sha may stand for THIS
/// request (review d8454f22 finding 3): an arm is reused only by the
/// same trial and arm, and an ordinary gate never by an arm's packet or
/// an arm by an ordinary one. `None` reuses it; `Some` says why not.
pub(crate) fn reuse_refusal(row: &Value, requested: Option<&TrialArm>) -> Option<String> {
    let id = row.get("id").and_then(Value::as_str).unwrap_or("?");
    let id = &id[..8.min(id.len())];
    match (identity(row), requested) {
        (None, None) => None,
        (Some((trial, arm)), Some(r)) if trial == r.trial && arm == r.arm => None,
        (Some((trial, arm)), None) => Some(format!(
            "boss gate: REFUSED - open gate-run {id} at this head is trial arm {arm} of {trial}; \
             an ordinary gate is not that arm's run, so it is neither reused nor reported as \
             this gate"
        )),
        (None, Some(r)) => Some(format!(
            "boss gate: REFUSED trial arm {} of {} - open gate-run {id} at this head is an \
             ordinary gate, not this arm; an arm is never reported by another gate's run",
            r.arm, r.trial
        )),
        (Some((trial, arm)), Some(r)) => Some(format!(
            "boss gate: REFUSED trial arm {} of {} - open gate-run {id} at this head is trial \
             arm {arm} of {trial}; an arm reuses only its own trial and arm",
            r.arm, r.trial
        )),
    }
}

/// The rendered Job, handed the arm's widths: the gate container's
/// BOSS_TEST_BINARIES_WIDE and RUST_TEST_THREADS (cargo-test-wide.sh takes
/// an explicit width as given; run.sh keeps a RUST_TEST_THREADS it is
/// handed), the arm's name for the receipt, and the sidecar's cap.
/// FAILS CLOSED: a Job without exactly one quoted sidecar cap or without
/// the carrier line the env is handed after is refused, never rendered
/// at main's defaults under an arm's name.
pub(crate) fn hand(job: &str, arm: &TrialArm) -> Result<String> {
    let caps = job.matches(SIDECAR_CAP).count();
    if caps != 1 {
        bail!(
            "boss gate: REFUSED trial arm {} - the runner manifest's Job carries {caps} sidecar \
             caps {SIDECAR_CAP}, not exactly one, so the arm's cap of {} has no one place to go",
            arm.arm,
            arm.max_connections
        );
    }
    if !job
        .lines()
        .any(|line| line.trim() == super::CARRIER_ENV_LINE)
    {
        bail!(
            "boss gate: REFUSED trial arm {} - the runner manifest's gate container has no \
             `{}` line to hand the arm's widths after",
            arm.arm,
            super::CARRIER_ENV_LINE
        );
    }
    let job = job.replace(
        SIDECAR_CAP,
        &format!("\"max_connections={}\"", arm.max_connections),
    );
    let job = super::hand_gate_env(&job, "BOSS_TEST_BINARIES_WIDE", &arm.binaries.to_string());
    let job = super::hand_gate_env(&job, "RUST_TEST_THREADS", &arm.threads.to_string());
    Ok(super::hand_gate_env(&job, "BOSS_TRIAL_ARM", arm.arm))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arm(name: &str) -> TrialArm {
        TrialArm::parse("6adae02f-0000-4000-8000-000000000001", name).unwrap()
    }

    fn at(hhmm: &str) -> DateTime<Utc> {
        format!("2026-12-07T{hhmm}:00Z").parse().unwrap()
    }

    fn trial(status: &str) -> Value {
        json!({"id": "6adae02f-0000-4000-8000-000000000001", "kind": TRIAL_KIND, "status": status})
    }

    fn admits(a: &TrialArm, now: DateTime<Utc>) -> Option<String> {
        refusal(a, now, "", false, false, Some(&trial("open")), &[], Some(0))
    }

    /// The table the launcher hands is the table the judge reads: the
    /// decision script's ARM_CONFIG, parsed out of the file itself.
    #[test]
    fn the_arms_are_the_decision_scripts_arms() {
        let script = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../infra/gate-runner/trial-width-decision.py"),
        )
        .unwrap();
        let line = script
            .lines()
            .find(|l| l.starts_with("ARM_CONFIG = "))
            .expect("the decision script declares ARM_CONFIG on one line");
        let ours = ARMS
            .iter()
            .map(|(a, b, t, c)| format!("\"{a}\": ({b}, {t}, {c})"))
            .collect::<Vec<_>>()
            .join(", ");
        assert_eq!(line, format!("ARM_CONFIG = {{{ours}}}"));
    }

    #[test]
    fn an_arm_is_named_exactly() {
        assert_eq!(arm("b").binaries, 6);
        assert_eq!(arm("B").max_connections, 150);
        assert!(
            TrialArm::parse("6adae02f", "A").is_err(),
            "a prefix is not a trial"
        );
        assert!(TrialArm::parse("6adae02f-0000-4000-8000-000000000001", "D").is_err());
    }

    #[test]
    fn an_arm_is_admitted_only_from_0600_up_to_1400_utc() {
        let b = arm("B");
        assert_eq!(admits(&b, at("06:00")), None);
        assert_eq!(admits(&b, at("13:59")), None);
        for late in ["05:59", "14:00", "15:00", "23:30"] {
            let why = admits(&b, at(late)).unwrap_or_else(|| panic!("{late} must refuse"));
            assert!(why.contains("06:00") && why.contains("14:00"), "{why}");
        }
    }

    #[test]
    fn an_arm_is_refused_while_another_arm_is_open() {
        let other = json!({"id": "aaaaaaaa-0000-4000-8000-000000000002",
                           "metadata": {KEY: arm("A").record()}});
        let plain = json!({"id": "bbbbbbbb-0000-4000-8000-000000000003", "metadata": {}});
        let b = arm("B");
        let t = trial("open");
        let why = refusal(
            &b,
            at("07:00"),
            "",
            false,
            false,
            Some(&t),
            &[plain.clone(), other],
            Some(2),
        )
        .expect("one arm at a time");
        assert!(why.contains("aaaaaaaa") && why.contains("arm A"), "{why}");
        assert_eq!(
            refusal(
                &b,
                at("07:00"),
                "",
                false,
                false,
                Some(&t),
                &[plain],
                Some(1)
            ),
            None,
            "an ordinary gate running beside it is no reason"
        );
        let why = refusal(&b, at("07:00"), "", false, false, Some(&t), &[], Some(3))
            .expect("a short page is not an empty line");
        assert!(why.contains("3"), "{why}");
        assert!(refusal(&b, at("07:00"), "", false, false, Some(&t), &[], None).is_some());
    }

    #[test]
    fn an_arm_is_a_full_unqueued_uncarred_gate_of_an_open_protocol_experiment() {
        let b = arm("B");
        let t = trial("open");
        let some = |mode, queued, park, row: Option<&Value>| {
            refusal(&b, at("07:00"), mode, queued, park, row, &[], Some(0))
        };
        assert!(
            some("--auto", false, false, Some(&t))
                .unwrap()
                .contains("full")
        );
        assert!(
            some("", true, false, Some(&t))
                .unwrap()
                .contains("capacity")
        );
        assert!(some("", false, true, Some(&t)).unwrap().contains("--park"));
        assert!(some("", false, false, None).unwrap().contains("no such"));
        let closed = trial("closed");
        assert!(
            some("", false, false, Some(&closed))
                .unwrap()
                .contains("closed")
        );
        let item = json!({"id": t["id"], "kind": "backlog-item", "status": "open"});
        assert!(
            some("", false, false, Some(&item))
                .unwrap()
                .contains(TRIAL_KIND)
        );
    }

    /// Review d8454f22 finding 2: the window is the resident's to judge
    /// at send, not only the CLI's at entry. Accepted at 13:59, held for
    /// capacity, the arm never launches at 14:00 or after.
    #[test]
    fn the_resident_sends_an_arm_only_inside_the_window() {
        let held = arm("B").record();
        assert_eq!(at_launch(&held, at("13:59"), None), AtLaunch::Go);
        for late in ["14:00", "14:05", "05:59"] {
            match at_launch(&held, at(late), None) {
                AtLaunch::Never(why) => assert!(why.contains("14:00"), "{late}: {why}"),
                other => panic!("{late} must never launch: {other:?}"),
            }
        }
    }

    /// Review d8454f22 finding 1: while another arm holds capacity this
    /// one waits, whatever head it is on; past the window it never goes.
    #[test]
    fn the_resident_sends_one_arm_at_a_time() {
        let held = arm("C").record();
        match at_launch(
            &held,
            at("07:00"),
            Some("aaaaaaaa-0000-4000-8000-000000000002"),
        ) {
            AtLaunch::Wait(why) => {
                assert!(why.contains("aaaaaaaa") && why.contains("one arm"), "{why}")
            }
            other => panic!("must wait: {other:?}"),
        }
        assert!(matches!(
            at_launch(
                &held,
                at("14:30"),
                Some("aaaaaaaa-0000-4000-8000-000000000002")
            ),
            AtLaunch::Never(_)
        ));
    }

    /// Review d8454f22 finding 3: reuse at a head needs the same trial
    /// identity on both sides.
    #[test]
    fn a_gate_run_is_reused_only_by_the_same_trial_and_arm() {
        let row = |held: Option<Value>| match held {
            Some(h) => json!({"id": "cccccccc-0000-4000-8000-000000000004", "metadata": {KEY: h}}),
            None => json!({"id": "cccccccc-0000-4000-8000-000000000004", "metadata": {}}),
        };
        let b = arm("B");
        assert_eq!(
            reuse_refusal(&row(None), None),
            None,
            "ordinary for ordinary"
        );
        assert_eq!(
            reuse_refusal(&row(Some(b.record())), Some(&b)),
            None,
            "same arm"
        );
        let why = reuse_refusal(&row(Some(b.record())), None).expect("an arm is no ordinary gate");
        assert!(why.contains("cccccccc") && why.contains("arm B"), "{why}");
        let why = reuse_refusal(&row(None), Some(&b)).expect("an ordinary gate is no arm");
        assert!(why.contains("ordinary"), "{why}");
        let a = arm("A");
        assert!(
            reuse_refusal(&row(Some(a.record())), Some(&b)).is_some(),
            "another arm"
        );
        let other_trial = TrialArm::parse("6adae02f-0000-4000-8000-0000000000ff", "B").unwrap();
        assert!(
            reuse_refusal(&row(Some(other_trial.record())), Some(&b)).is_some(),
            "the same arm of another trial"
        );
    }

    /// Against the REAL runner manifest, rendered as `boss gate` renders it.
    #[test]
    fn the_rendered_job_runs_at_the_arms_widths() {
        let manifest = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../infra/gate-runner/gate-runner.yaml"),
        )
        .unwrap();
        let job = super::super::render_job(&manifest, "feat/x", "pkt", "").unwrap();
        let handed = hand(&job, &arm("B")).unwrap();
        assert!(
            handed.contains("\"max_connections=150\""),
            "the sidecar's cap"
        );
        assert!(!handed.contains(SIDECAR_CAP), "main's cap is gone");
        assert!(handed.contains("- {name: BOSS_TEST_BINARIES_WIDE, value: '6'}"));
        assert!(handed.contains("- {name: RUST_TEST_THREADS, value: '2'}"));
        assert!(handed.contains("- {name: BOSS_TRIAL_ARM, value: 'B'}"));
        let a = hand(&job, &arm("A")).unwrap();
        assert!(a.contains("\"max_connections=100\"") && a.contains("value: '4'}"));
    }

    #[test]
    fn a_job_it_cannot_hand_is_refused_not_run_at_mains_widths() {
        let no_cap = "env:\n  - {name: GATE_VERDICT_CARRIER, value: pod-log}\n";
        assert!(hand(no_cap, &arm("B")).is_err());
        let two = format!("{no_cap}args: [{SIDECAR_CAP}]\nargs: [{SIDECAR_CAP}]\n");
        assert!(hand(&two, &arm("B")).is_err());
        let no_carrier = format!("args: [{SIDECAR_CAP}]\n");
        assert!(hand(&no_carrier, &arm("B")).is_err());
    }
}
