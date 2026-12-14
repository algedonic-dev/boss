//! What the dock's re-gate left on the record, read back.
//!
//! THE DOCK RE-GATES NOTHING (backlog 40776aa6, design 077a05c6 #3, David
//! 2026-12-12). It used to re-gate a parked car on current main before it
//! boarded: when main moved into the car's files (backlog 969a1092, the
//! `touched_by_main` neighbourhood rule, kept since 96f02540 only for a
//! car a red train owed one), when main changed what a gate runs
//! (028ddab6, kept since 95db8917 only when main also moved the car's
//! files or its merge was not clean), and, for a change of lints alone,
//! with a lint delta (ce60b5c6). In the week to 2026-12-12 those
//! re-gated 63 landed cars, and what main had moved was mostly the gate's
//! own machinery (infra/lint 22, infra/gate-runner 19, infra/gate.sh 6);
//! re-gated cars waited a median 116 min at the dock against 35 for the
//! rest. Now a car whose receipt vouches for the head it boards at boards
//! on that green. The TRAIN gate is the one test of the assembled tree,
//! and a red train still strikes and holds the car that broke it.
//!
//! What stays here is what readers still read off cars the dock stamped
//! before that: the `base_regate` stamp (`RegateStamp`, the replay a
//! review's release is carried over, and a replay git refused on a
//! conflict, which dispatch and orient brief as a repair), its red and
//! whether it garaged the car, which a pass clears once the car's receipt
//! vouches for its head again, and the residue of a bay claim from before
//! 09530543. A repair run still building holds its car (5d0758dc).

use std::collections::BTreeMap;

use super::*;

/// The job-metadata key that records a dock re-gate on the car. One
/// object, replaced whole on every write. Spelled once, in core, beside
/// the reader of the red it carries (`boss_jobs::dock_red`), because the
/// yard and `boss orient` read that red off this same key.
pub(crate) const BASE_REGATE: &str = boss_jobs::dock_red::BASE_REGATE;

/// A dock re-gate as the car records it (written until backlog 40776aa6;
/// the fields say what each launch recorded then).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RegateStamp {
    /// The `origin/main` it was launched for — the bound's key.
    pub main: String,
    /// The base the car had been gated on.
    pub base: String,
    /// The head the car was replayed to; empty when the replay was refused.
    pub head: String,
    /// The head the replay started FROM — the car as its review read it.
    /// Recorded so a release given at that head can be carried to the
    /// replayed one when the car's own diff is unchanged (backlog
    /// b7b02024, review F3). Empty on a stamp written before it existed.
    pub from: String,
    /// The gate-run filed for `head`; empty until one is filed.
    pub gate_run: String,
    /// Why the replay was refused; empty otherwise.
    pub refused: String,
    /// Present only when git found unresolved paths at these exact inputs.
    pub conflict: Option<crate::freshness::ReplayConflictHeads>,
    /// The paths main changed that touched the car (a sample).
    pub touched: Vec<String>,
    /// How many there were.
    pub touched_count: usize,
    /// How many dock re-gates of this car in a row went red before this
    /// one was launched (backlog 2fccbfd6). A red is retried once — on
    /// the next main move, or after the bound — and the retry carries the
    /// count, so its own red is known to be the second: the car's own.
    /// Passed explicitly at each launch, never carried by `carrying`: a
    /// launch that follows a green starts again at zero.
    pub reds: u32,
    /// On a SAME-HEAD retry only: the red gate-run it re-gates — with
    /// `prior_failed`, the relation `flake.rs` tallies a flake by
    /// (`flake::regate_patch`). Empty on every other launch. Kept on the
    /// stamp so a retry whose gate could not be filed this pass files the
    /// same relation on the next.
    pub regate_of: String,
    /// On EVERY red's retry, a fresh base too (backlog 8f3d731a): the
    /// checks the red it retries named, so a retry red on one of them is
    /// returned (`after_red`) rather than re-gated on the next main.
    pub prior_failed: Vec<String>,
}

impl RegateStamp {
    /// A stamp for a launch against `main`, as the dock began one — a
    /// fixture now, like `to_value`.
    #[cfg(test)]
    pub(crate) fn for_main(main: &str, touched: &[String]) -> Self {
        RegateStamp {
            main: main.to_string(),
            touched: touched.to_vec(),
            touched_count: touched.len(),
            ..Default::default()
        }
    }

    /// The stamp a car carries, or `None` when it carries none a reader
    /// can key on (no `main`).
    pub(crate) fn of(car: &Value) -> Option<Self> {
        let s = car.pointer(&format!("/metadata/{BASE_REGATE}"))?;
        let text = |k: &str| {
            s.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let main = text("main");
        if main.is_empty() {
            return None;
        }
        let list = |k: &str| -> Vec<String> {
            s.get(k)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let touched = list("touched");
        Some(RegateStamp {
            regate_of: text("regate_of"),
            prior_failed: list("prior_failed"),
            main,
            base: text("base"),
            head: text("head"),
            from: text("from"),
            gate_run: text("gate_run"),
            refused: text("refused"),
            conflict: s
                .get("conflict")
                .and_then(|value| serde_json::from_value(value.clone()).ok()),
            touched_count: s
                .get("touched_count")
                .and_then(Value::as_u64)
                .map_or(touched.len(), |n| n as usize),
            touched,
            reds: s
                .get("reds")
                .and_then(Value::as_u64)
                .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
        })
    }

    /// The stamp as the dock wrote it — a fixture now, for the readers'
    /// tests: nothing writes one since backlog 40776aa6.
    #[cfg(test)]
    pub(crate) fn to_value(&self, at: DateTime<Utc>) -> Value {
        let mut v = json!({
            "main": self.main,
            "base": self.base,
            "head": self.head,
            "from": self.from,
            "gate_run": self.gate_run,
            "refused": self.refused,
            "touched": self.touched,
            "touched_count": self.touched_count,
            "reds": self.reds,
            "at": at.to_rfc3339(),
            "why": "backlog 969a1092: main moved into this car's files after its gate (or, \
                    028ddab6, into what a gate runs)",
        });
        // The flake relation rides only on the launch that has one; the
        // checks it retried ride on every retry (backlog 8f3d731a), so
        // its own red can be compared with them.
        if !self.regate_of.is_empty() {
            v["regate_of"] = json!(self.regate_of);
        }
        if !self.regate_of.is_empty() || !self.prior_failed.is_empty() {
            v["prior_failed"] = json!(self.prior_failed);
        }
        if let Some(conflict) = &self.conflict {
            v["conflict"] = json!(conflict);
        }
        v
    }
}

/// How many of the paths git refused a witness names; `touched_count`
/// keeps the total, so the record stays bounded on a wide conflict.
const WITNESS_PATHS: usize = 10;

/// The typed conflict witness ASSEMBLY writes on a car it skips, when the
/// car's judged head conflicts with main ITSELF (review 8b0f42ea F1). The
/// dock's replay wrote this until backlog 40776aa6 took its re-gate away,
/// and with it the only producer: a car newly conflicting with main was
/// skipped by every train while the repair door refused it as "not a
/// repair" — the same head can never merge with the same main, so only a
/// build on its branch moves it. This restores the witness, not the
/// re-gate: nothing is replayed, pushed or gated here.
///
/// `None` when the car's head merges with `main` by itself — it collided
/// only with a car aboard ahead of it and can board on a later train, so
/// no repair is owed — and when the car already carries the witness for
/// these very heads, so the next train's skip does not write it again
/// (the attribution orient reads stays on its first write). `Err` when
/// git cannot say: an unanswered question writes no witness, and the car
/// is skipped exactly as before. The stamp's shape is the one
/// `current_replay_conflict` qualifies: empty `head` and `gate_run`, the
/// heads under `conflict`, both full shas.
pub(crate) fn main_conflict_witness(
    car: &Value,
    clone: &str,
    main: &str,
    head: &str,
    refused: &str,
    conflicted: &[String],
    at: DateTime<Utc>,
) -> Result<Option<Value>> {
    let full_commit = |sha: &str| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit());
    if !full_commit(main) || !full_commit(head) {
        bail!("a conflict witness names full shas; read main {main:?} and head {head:?}");
    }
    let carried = car
        .pointer(&format!("/metadata/{BASE_REGATE}"))
        .is_some_and(|s| {
            s.get("head").and_then(Value::as_str) == Some("")
                && s.get("gate_run").and_then(Value::as_str) == Some("")
                && s.pointer("/conflict/main").and_then(Value::as_str) == Some(main)
                && s.pointer("/conflict/head").and_then(Value::as_str) == Some(head)
        });
    if carried {
        return Ok(None);
    }
    // `merge-tree --write-tree` merges the two commits alone, in the
    // object store, leaving the clone's checkout as the consist left it:
    // 0 is clean, 1 is a conflict, anything else is no answer.
    let out = sh_unchecked(&[
        "git",
        "-C",
        clone,
        "merge-tree",
        "--write-tree",
        "--no-messages",
        main,
        head,
    ])?;
    match out.status.code() {
        Some(0) => return Ok(None),
        Some(1) => {}
        _ => bail!(
            "git merge-tree {} {} answered {}: {}",
            short(main),
            short(head),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
    let shown: Vec<&String> = conflicted.iter().take(WITNESS_PATHS).collect();
    Ok(Some(json!({
        "main": main,
        "base": "",
        "head": "",
        "from": "",
        "gate_run": "",
        "refused": refused,
        "conflict": crate::freshness::ReplayConflictHeads {
            main: main.to_string(),
            head: head.to_string(),
        },
        "touched": shown,
        "touched_count": conflicted.len(),
        "reds": 0,
        "at": at.to_rfc3339(),
        "why": "review 8b0f42ea F1: assembly could not merge this car's judged head with main \
                itself; a build on its branch is owed (backlog 40776aa6)",
    })))
}

/// Qualify the replay conflict Git witnessed against the car's carried
/// head and both refs from one forge read (09530543). The result is
/// evidence for a reader. Repair admission still needs its own binding.
pub(crate) fn current_replay_conflict(
    car: &Value,
    forge_heads: &BTreeMap<&str, &str>,
) -> Option<crate::freshness::ReplayConflictHeads> {
    let is_open = car.get("status").and_then(Value::as_str) == Some("open");
    if !is_open || !boss_jobs::car::is_parked(car) {
        return None;
    }

    // The refusal writer explicitly leaves these fields empty. The
    // general stamp reader also defaults malformed legacy fields to
    // empty, so consult the literal fields before using the witness.
    let metadata = car.get("metadata")?;
    let stamp = metadata.get(BASE_REGATE)?;
    if stamp.get("head").and_then(Value::as_str) != Some("")
        || stamp.get("gate_run").and_then(Value::as_str) != Some("")
    {
        return None;
    }

    let conflict = RegateStamp::of(car)?.conflict?;
    let branch = metadata.get("branch")?.as_str()?;
    let receipt = crate::receipt::select_receipt(car)?;
    let full_commit = |sha: &str| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit());
    if !full_commit(&conflict.main)
        || !full_commit(&conflict.head)
        || forge_heads.get("main").copied()? != conflict.main
        || forge_heads.get(branch).copied() != Some(conflict.head.as_str())
        || receipt.get("head").and_then(Value::as_str) != Some(conflict.head.as_str())
    {
        return None;
    }
    Some(conflict)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReplayStampAttribution {
    Conductor(uuid::Uuid),
    OtherWriter { actor: String, event: uuid::Uuid },
    SameHeadsRestamp,
    MissingPredecessor,
    InconclusiveHistory,
}

/// Attribute the current replay stamp to its introducing audit event.
/// Full job snapshots carry older metadata forward, so a later write
/// by the conductor can merely repeat a stamp it never observed.
pub(crate) fn conductor_replay_conflict_event(
    car: &Value,
    forge_heads: &BTreeMap<&str, &str>,
    events: &[Value],
) -> ReplayStampAttribution {
    use boss_jobs::events::{
        JOB_CLOSED_OVER_BOUND, JOB_CREATED, JOB_EVIDENCE_EXTERNALISED, JOB_UPDATED,
    };

    use ReplayStampAttribution::{
        Conductor, InconclusiveHistory, MissingPredecessor, OtherWriter, SameHeadsRestamp,
    };

    let (Some(conflict), Some(id), Some(branch), Some(stamp)) = (
        current_replay_conflict(car, forge_heads),
        car.get("id").and_then(Value::as_str),
        car.pointer("/metadata/branch").and_then(Value::as_str),
        car.get("metadata")
            .and_then(|metadata| metadata.get(BASE_REGATE)),
    ) else {
        return InconclusiveHistory;
    };
    let mut snapshots = events.iter().rev().filter(|event| {
        matches!(
            event.get("kind").and_then(Value::as_str),
            Some(JOB_UPDATED | JOB_CREATED | JOB_CLOSED_OVER_BOUND | JOB_EVIDENCE_EXTERNALISED)
        )
    });
    let Some(mut writer) = snapshots.next() else {
        return InconclusiveHistory;
    };
    if replay_job_snapshot(writer, id, branch).and_then(|metadata| metadata.get(BASE_REGATE))
        != Some(stamp)
    {
        return InconclusiveHistory;
    }
    for prior in snapshots {
        let Some(metadata) = replay_job_snapshot(prior, id, branch) else {
            return InconclusiveHistory;
        };
        let prior_stamp = metadata.get(BASE_REGATE);
        if prior_stamp == Some(stamp) {
            writer = prior;
            continue;
        }
        // Editing another stamp field cannot validate a conflict carried
        // through from an earlier unattributed snapshot.
        let prior_conflict = prior_stamp.and_then(|stamp| stamp.get("conflict"));
        let same_heads = prior_conflict.is_some_and(|prior| {
            prior.get("main").and_then(Value::as_str) == Some(conflict.main.as_str())
                && prior.get("head").and_then(Value::as_str) == Some(conflict.head.as_str())
        });
        if same_heads {
            return SameHeadsRestamp;
        }
        let Some(actor) = writer.get("actor").and_then(Value::as_str) else {
            return InconclusiveHistory;
        };
        let event = writer
            .get("event_id")
            .and_then(Value::as_str)
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
            .filter(|event| !event.is_nil());
        let Some(event) = event else {
            return InconclusiveHistory;
        };
        if writer.get("kind").and_then(Value::as_str) != Some(JOB_UPDATED)
            || actor.trim().is_empty()
            || writer.pointer("/payload/_actor").and_then(Value::as_str) != Some(actor)
        {
            return InconclusiveHistory;
        }
        return if actor == crate::identity::CONDUCTOR {
            Conductor(event)
        } else {
            OtherWriter {
                actor: actor.to_string(),
                event,
            }
        };
    }
    // A tail that begins with the stamp in place did not show its writer.
    MissingPredecessor
}

fn replay_job_snapshot<'a>(event: &'a Value, id: &str, branch: &str) -> Option<&'a Value> {
    let row = event.get("payload")?;
    let metadata = row.get("metadata")?;
    (event.get("source")?.as_str()? == "jobs"
        && event.get("job_id")?.as_str()? == id
        && row.get("id")?.as_str()? == id
        && row.get("kind")?.as_str()? == boss_jobs::regions::CAR_KIND
        && row.get("status")?.as_str()? == "open"
        && metadata.get("branch")?.as_str()? == branch)
        .then_some(metadata)
}

/// The car's stamp object, cloned — `None` when it carries none.
fn stamp_object(car: &Value) -> Option<Value> {
    car.pointer(&format!("/metadata/{BASE_REGATE}"))
        .filter(|s| s.is_object())
        .cloned()
}

/// PURE: does this re-gate stamp (the object) carry a GARAGED red? Read
/// through the one reader of the red.
fn stamp_garaged(stamp: &Value) -> bool {
    boss_jobs::dock_red::regate_red(&json!({ BASE_REGATE: stamp })).is_some_and(|r| r.garaged)
}

/// PURE: is the car a hold is about GARAGED — read off the stamp this
/// pass CLEARS its red to (`cleared`, from `cleared_stamp`), or, when it
/// clears none, off the red the car already carries. The cleared stamp
/// comes first because the car is the snapshot read BEFORE this pass took
/// the red off (L1 of the round-3 review of car 5eb1967e, backlog
/// f8383a38): read first, a re-parked car drew GARAGED for one pass.
pub(crate) fn hold_garaged(cleared: Option<&Value>, car: &Value) -> bool {
    cleared.map_or_else(|| car_garaged(car), stamp_garaged)
}

/// PURE: does the car's own recorded red say GARAGED? The one reading of
/// "already garaged" — never `reds > 0`, which a first retry of a LOST
/// red also carries (L2 of the round-3 review of car 5eb1967e, backlog
/// f8383a38).
pub(crate) fn car_garaged(car: &Value) -> bool {
    car.get("metadata")
        .and_then(boss_jobs::dock_red::regate_red)
        .is_some_and(|r| r.garaged)
}

/// PURE: the car's stamp with its red and its red count taken off — what
/// a pass writes once the car's receipt vouches for its head again (a
/// green copied, or its builder's repair). `None` when there is nothing
/// to clear, so a clean car costs no write.
pub(crate) fn cleared_stamp(car: &Value) -> Option<Value> {
    let mut stamp = stamp_object(car)?;
    let red = stamp
        .get(boss_jobs::dock_red::RED)
        .is_some_and(|r| !r.is_null());
    let reds = stamp.get("reds").and_then(Value::as_u64).unwrap_or(0) > 0;
    if !red && !reds {
        return None;
    }
    if let Some(obj) = stamp.as_object_mut() {
        obj.remove(boss_jobs::dock_red::RED);
        obj.insert("reds".to_string(), json!(0));
    }
    Some(stamp)
}

/// PURE: is `run` — the run a parked car's `agent_run` names — a repair
/// still BUILDING that car (backlog 5d0758dc)? An open agent-run whose
/// `building` step is not done. A dock-red repair names itself on the car
/// at `--started`, and its building completes when it hands the car to its
/// own gate; the run a green parked the car with has completed its
/// building already, so an ordinary parked car never reads as building.
pub(crate) fn repair_building(run: &Value) -> bool {
    run.get("kind").and_then(Value::as_str) == Some("agent-run")
        && run.get("status").and_then(Value::as_str) == Some("open")
        && find_step(run, "building", "building").is_some_and(|s| !step_done(Some(s)))
}

/// The skip reason for a car its repair run is building.
pub(crate) fn repair_reason(run: &str) -> String {
    format!("repair in progress (run {})", short(run))
}

/// PURE: the write that takes a claim on a free gate bay
/// (`gate::DOCK_WAITING`) off a car that still carries one — a `null`, which
/// a merge deletes; `None` when there is none. Nothing writes a claim since
/// the re-gate took a place in the gate line (backlog 09530543), so this is
/// the residue of a conductor older than that.
pub(crate) fn claim_withdrawn(car: &Value) -> Option<Value> {
    car.pointer(&format!("/metadata/{}", crate::gate::DOCK_WAITING))
        .filter(|v| !v.is_null())
        .map(|_| Value::Null)
}

fn short(s: &str) -> &str {
    &s[..8.min(s.len())]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing claims a bay for the dock since the re-gate took a place in
    /// the gate line (backlog 09530543); a claim an older conductor wrote,
    /// in either shape, is taken off, and a car without one is not written.
    #[test]
    fn a_claim_from_before_the_line_is_taken_off_the_car() {
        for claim in [
            json!({"main": "77bf499e", "since": "2026-11-29T01:00:17Z"}),
            json!({"main": "77bf499e", "at": "2026-09-25T22:28:00Z"}),
        ] {
            let car = json!({"metadata": {crate::gate::DOCK_WAITING: claim}});
            assert_eq!(claim_withdrawn(&car), Some(Value::Null));
        }
        assert_eq!(claim_withdrawn(&json!({"metadata": {}})), None);
        let cleared = json!({"metadata": {crate::gate::DOCK_WAITING: null}});
        assert_eq!(claim_withdrawn(&cleared), None);
    }

    /// The stamp round-trips through the car's metadata, and a car with
    /// no stamp — or one with no `main` to key on — has none.
    #[test]
    fn the_stamp_round_trips_through_the_car() {
        let at: DateTime<Utc> = "2026-09-24T17:20:00Z".parse().unwrap();
        let touched = vec!["apps/web/src/it/yard/regions.ts".to_string()];
        let s = RegateStamp {
            base: "bb6f4f18".into(),
            head: "cafef00d1234".into(),
            gate_run: "run-1".into(),
            ..RegateStamp::for_main("a9028721", &touched)
        };
        let car = json!({"metadata": {BASE_REGATE: s.to_value(at)}});
        assert_eq!(RegateStamp::of(&car), Some(s));
        assert_eq!(RegateStamp::of(&json!({"metadata": {}})), None);
        assert_eq!(
            RegateStamp::of(&json!({"metadata": {BASE_REGATE: {"head": "x"}}})),
            None
        );
    }

    #[test]
    fn the_replay_conflict_keeps_both_measured_heads_when_the_stamp_is_rewritten() {
        let at: DateTime<Utc> = "2026-11-30T05:40:00Z".parse().unwrap();
        let main = "a".repeat(40);
        let head = "b".repeat(40);
        let conflict = json!({"main":main,"head":head});
        let mut stamp = json!({
            "main":main, "head":"", "gate_run":"",
            "refused":"boss gate --rebase: REFUSED — replay hit a conflict",
            "conflict":conflict,
        });
        let rewrite = |stamp: &Value| {
            RegateStamp::of(&json!({"metadata": {BASE_REGATE: stamp}}))
                .expect("read stamp")
                .to_value(at)
        };
        assert_eq!(rewrite(&stamp)["conflict"], conflict);
        stamp.as_object_mut().unwrap().remove("conflict");
        assert!(
            rewrite(&stamp).get("conflict").is_none(),
            "prose is not evidence"
        );
    }

    // ---- a red the dock recorded before 40776aa6 (2fccbfd6) ---------------

    /// A held car the dock garaged is still garaged, read off the car's
    /// own red (round-2 re-review of car 5eb1967e, N1), until a pass
    /// clears it.
    #[test]
    fn a_hold_is_garaged_by_the_cars_own_red() {
        let red = |garaged: bool| {
            json!({"metadata": {BASE_REGATE: {"main": "m", "head": "h",
                boss_jobs::dock_red::RED: boss_jobs::dock_red::RegateRed {
                    gate_run: "gr-red".into(),
                    verdict: "failed".into(),
                    garaged,
                    ..Default::default()
                }.to_value()}}})
        };
        assert!(hold_garaged(None, &red(true)), "still garaged");
        assert!(!hold_garaged(None, &red(false)), "a red not garaged");
        assert!(!hold_garaged(None, &json!({"metadata": {}})));
    }

    /// L1 of the round-3 review of car 5eb1967e (backlog f8383a38): on the
    /// pass after a re-park the car's receipt vouches for its head again,
    /// so the pass CLEARS the red, with its count. Read off the pre-clear
    /// snapshot, the car drew GARAGED for one pass on a red that pass was
    /// taking off, and a window of nothing else refused as needs-human
    /// for it. A stamp with no red, or no stamp, costs no write.
    #[test]
    fn a_hold_on_the_pass_that_clears_the_red_is_not_garaged() {
        let garaged_car = json!({"metadata": {BASE_REGATE: {"main": "m", "head": "h",
            "reds": 1,
            boss_jobs::dock_red::RED: boss_jobs::dock_red::RegateRed {
                gate_run: "gr-red".into(),
                verdict: "failed".into(),
                garaged: true,
                ..Default::default()
            }.to_value()}}});
        let cleared = cleared_stamp(&garaged_car).expect("the red comes off");
        assert!(cleared.get(boss_jobs::dock_red::RED).is_none(), "{cleared}");
        assert_eq!(cleared["reds"], 0);
        assert_eq!(cleared["head"], "h", "the rest of the stamp stands");
        assert!(
            !hold_garaged(Some(&cleared), &garaged_car),
            "the red this pass clears is not the car's any more"
        );
        assert!(
            hold_garaged(None, &garaged_car),
            "control: the same car, nothing cleared, is still garaged"
        );
        let clean = json!({"metadata": {BASE_REGATE: {"main": "m", "head": "h", "reds": 0}}});
        assert_eq!(cleared_stamp(&clean), None, "nothing to clear, no write");
        assert_eq!(cleared_stamp(&json!({"metadata": {}})), None);
    }

    /// L2 of the same review: whether a red retry holds the car GARAGED is
    /// the car's own recorded red, never `reds > 0` — a first retry of a
    /// LOST red carries the one judged red before it, and was marked
    /// garaged without earning it when its relaunch failed.
    #[test]
    fn garaged_is_read_off_the_cars_red_not_its_red_count() {
        let car = |garaged: Option<bool>| {
            let mut stamp = json!({"main": "m", "head": "h", "reds": 1});
            if let Some(garaged) = garaged {
                stamp[boss_jobs::dock_red::RED] = boss_jobs::dock_red::RegateRed {
                    gate_run: "gr-red".into(),
                    verdict: "lost".into(),
                    garaged,
                    ..Default::default()
                }
                .to_value();
            }
            json!({"metadata": {BASE_REGATE: stamp}})
        };
        assert!(!car_garaged(&car(None)), "one judged red, none standing");
        assert!(!car_garaged(&car(Some(false))), "a red still retrying");
        assert!(car_garaged(&car(Some(true))), "a red the dock garaged");
        assert!(!car_garaged(&json!({})));
    }

    /// Backlog 5d0758dc: only an OPEN agent-run whose `building` step is
    /// not done is a repair still building. The measured car named
    /// 504b4863 until its repair took it — a run whose building had
    /// completed the evening before — and that run holds nothing.
    #[test]
    fn a_repair_is_building_only_while_its_run_and_its_building_are_open() {
        let run = |kind: &str, status: &str, building: &str| {
            json!({"id": "2a9293b8-54ed-49da-bda9-1c45e729eaa2", "kind": kind, "status": status,
                   "steps": [{"spec_slug": "briefed", "status": "completed"},
                             {"spec_slug": "building", "status": building}]})
        };
        for building in ["pending", "ready", "active"] {
            assert!(
                repair_building(&run("agent-run", "open", building)),
                "{building}"
            );
        }
        assert!(!repair_building(&run("agent-run", "open", "completed")));
        assert!(!repair_building(&run("agent-run", "open", "skipped")));
        assert!(!repair_building(&run("agent-run", "closed", "active")));
        assert!(!repair_building(&run("gate-run", "open", "active")));
        assert!(!repair_building(
            &json!({"kind": "agent-run", "status": "open"})
        ));
        assert_eq!(
            repair_reason("2a9293b8-54ed-49da-bda9-1c45e729eaa2"),
            "repair in progress (run 2a9293b8)"
        );
    }
}
