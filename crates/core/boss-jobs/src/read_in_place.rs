//! Metadata keys a reader takes off a packet's row IN PLACE, so the
//! repair door never moves them (backlog 4f8783fb; review 384cd606).
//!
//! WHY. The door swaps a large value for its `{"$evidence": …}`
//! reference, and a reader that parses the value where it stands then
//! reads the reference as if it were the value. Review 384cd606 found
//! one live: on work-session 05b08868 `handoff` was the largest value,
//! so the door would have moved it and nothing else, and the next `boss
//! orient` would have shown a file id where the handoff stood. That was
//! one key of a class, so the class is closed in two halves:
//!
//! - A key NOBODY NAMED moves only when its name carries a stamp or an
//!   id ([`is_one_off`]). Source reads a fixed name by spelling it, and
//!   a one-off name cannot be spelled by source written before it, except
//!   by the part of it that is fixed: a family. So the families below are
//!   every one that is read, and the tree-wide pin
//!   `the_repair_door_moves_no_key_a_reader_spells` (boss-testing)
//!   collects every such fixed part spelled in production source, and
//!   every one-off name spelled whole, and refuses one that is neither
//!   held here nor listed there as no reader's.
//! - A key an operator NAMES moves unless it is held here. [`KEYS`] is
//!   the inventory, taken 2026-12-01: the keys at read positions in the
//!   tree whose value is an object, a list or prose, so can pass
//!   [`crate::externalise::MIN_MOVED_BYTES`]. Shas, ids, dates and flags
//!   cannot, and are not listed. `brief` is not here because its reader
//!   resolves a reference (`dispatch_brief::read_at`).
//!
//! WHAT NO TEST HOLDS: that [`KEYS`] names every FIXED key with such a
//! reader. A scan of receivers misses the very reader that cost the
//! review (`obj.get(KEY)`), serde structs and helpers; a scan of words
//! cannot tell a key from any other word (67 of the 787 key names holding
//! 1 KiB or more on 6,054 packets that day were words in the tree, most
//! of them by coincidence). The first half is why that is bearable: such
//! a key moves only on an operator's explicit `--key`.

/// The one key a session's handoff lives under (design e17c81c9): `boss
/// handoff` writes it, `boss orient` parses it in place.
pub const HANDOFF: &str = "handoff";

/// The time a `handoff_*` key's name carries, at the precision it
/// carries it: `YYYYMMDD`, `YYYYMMDDHHMM` or `YYYYMMDDHHMMSS` — the
/// first eight digits in it, then six or four after a `T` or `_`. The
/// record holds `handoff_20261118`, `handoff_20261116_1338Z`,
/// `handoff_20261123T1405Z`, `handoff_20261122T160647Z` and prefixed
/// spellings such as `handoff_90b6_FULL_accepted_20261030T2300Z`.
/// Seconds are kept, not cut to the minute: review 7f9ecf05 found a
/// key 46 s newer than a `handoff`'s `at` read as the same minute and
/// hidden behind the older entry. `boss orient` reads every key this
/// answers for, so the door holds the same ones.
pub fn handoff_stamp(key: &str) -> Option<String> {
    let rest = key.strip_prefix(HANDOFF)?.strip_prefix('_')?;
    let start = (0..rest.len()).find(|&i| {
        rest.get(i..i + 8)
            .is_some_and(|w| w.bytes().all(|b| b.is_ascii_digit()))
    })?;
    let after = &rest[start + 8..];
    let after = after.strip_prefix(['T', '_']).unwrap_or(after);
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    let time = match digits {
        6.. => &after[..6],
        4 | 5 => &after[..4],
        _ => "",
    };
    Some(format!("{}{time}", &rest[start..start + 8]))
}

/// The fixed part of a key a reader builds or matches the rest of. The
/// decisions (`decided_`) and the executor keys are held by their own
/// predicates, below.
pub const FAMILIES: &[&str] = &[
    // Keep both seat-order families readable during the D4 rollout (cd705b61).
    "conductor_order_add_",
    "coordinator_order_add_",
    "david_order_",
    // A person's answer to a flag, `decision_<at>_<person>` (design
    // 59728673 car 3, `crate::flags::DECISION_PREFIX`): the record the
    // flagger reads where it stands, and the job PUT keeps in place.
    "decision_",
    // The restart note the silent-session watch finds by its key having
    // changed, which a move would be (jobs_silent_session_watch.rs).
    "factory_restart_",
    // The settled gate's note on its item, compared whole
    // (gate/reservation/supervisor.rs).
    "gate_settlement_",
    // A relaunched gate-run copies the lost one's (lost_gate.rs).
    "park_",
    // What a release already offered (jobs_reoffer_waiting.rs).
    "reoffer_consumed_",
];

/// Every other key read in place whose value can pass the door's floor.
pub const KEYS: &[&str] = &[
    "annotations",
    "arrival_report",
    "attended_qualification",
    "audit_integrity",
    "base_regate",
    "boarded_jobs",
    // David's recorded words, which the isolation fixture compares. This
    // and `held_by_david_20261009` below (the isolation hold, which a
    // launch looks for) are the two keys source spells with their dates.
    "bounded_isolation_rollout_authorization_20261013",
    "branches_swept",
    "changes_unrepaired_car",
    "checks",
    "ci_verdict_latest",
    "claim_receipt",
    "conditional",
    "context_md",
    "decision",
    "delivery_evidence",
    "delivery_plan",
    "delivery_window",
    "detail",
    "diff",
    "discrepancy_notes",
    "dispositions",
    "ended_at_dispatch",
    "estate_finding",
    "eta_utc",
    "evidence",
    "excludes",
    "execution_inputs",
    "exhibits",
    "factory_turn",
    "failed",
    "failing_logs",
    "findings",
    "finish_line",
    "finish_record",
    "flight",
    "fold_evidence",
    "fold_heads",
    "follow_up_log",
    "frozen_ring",
    "gate_launch_attempt",
    "gate_launch_intent",
    "gate_launch_observation",
    "gate_run",
    "gate_submission",
    "held_by_david_20261009",
    "inspector_notes",
    "items",
    "landings",
    "left_behind",
    "left_behind_history",
    "line_items",
    "machine_gate_window",
    "markdown",
    "measured",
    "merge_preview",
    "needs_david",
    "nomination_requested",
    "note",
    "observation",
    "occurrence_log",
    "operation",
    "order",
    "output",
    "owner",
    "packet_translations",
    "parts_consumed",
    "paths",
    "payload",
    "plan_of_action",
    "pr_state",
    "pr_superseded",
    "proof_attempt",
    "proof_event",
    "proof_expect",
    "proof_probe",
    "proof_probe_verified",
    "proposed",
    "pvc_tree_writeback_latest",
    "questions",
    "recovery",
    "red_error",
    "red_finding",
    "red_trains",
    "regate_excludes",
    "regate_receipt",
    "regate_red_checks",
    "regate_summary",
    "regate_test",
    "regate_verified",
    "released",
    "report",
    "rerail_origins",
    "resolutions",
    "review",
    "scope",
    "seat_act",
    "snapshot",
    "software_tiers",
    "split",
    "steps_for_david",
    "summary",
    "superseded_renders",
    "surfaces",
    "sweep_report",
    "tenant_receipt",
    "train_gate_last_launch_failure",
    "train_gate_reuse",
    "waits_on",
    "work_notes",
    "worker_retirement",
    "worker_session",
    "workflow_spec",
];

/// Does a reader take this key off the row in place, whatever packet it
/// is on? Beyond the lists: the handoff family, a value no executor's
/// brief may drop (the decisions, the scope, the corrections), and the
/// executor's own keys.
pub fn is_read(key: &str) -> bool {
    use crate::execution_inputs::{Source, protected};
    KEYS.contains(&key)
        || key == HANDOFF
        || handoff_stamp(key).is_some()
        || FAMILIES.iter().any(|family| key.starts_with(family))
        || crate::executor_attestation::reserved_key(key)
        || protected(&serde_json::Value::Null, &Source::Job { key: key.into() }).is_some()
}

/// Does the name carry a date, a time or a packet's id: four digits in a
/// row, or a part of eight hex characters holding a digit? The journal
/// keys this repair exists for do (`queue_checkpoint_20261005_…`,
/// `coordinator_cycle_1554`, `memory_merge_pair_archive_e2c2ef49`), and a
/// name somebody reads by spelling it does not.
pub fn is_one_off(key: &str) -> bool {
    let digits = |part: &[u8]| part.iter().all(u8::is_ascii_digit);
    key.as_bytes().windows(4).any(digits)
        || key.split(['_', '-', '.']).any(|part| {
            part.len() == 8
                && part
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && part.bytes().any(|b| b.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names off the three packets past half the bound on 2026-12-01
    /// (05b08868, 6cd6c935, bb85be75), and the fixed names beside them.
    #[test]
    fn a_one_off_name_carries_a_stamp_or_an_id() {
        for key in [
            "delegated_decision_20261123T200219Z",
            "queue_checkpoint_20261005_two_greens_refilled",
            "cli_arrival_and_proof_2026_10_03",
            "coordinator_cycle_1554",
            "memory_lifecycle_pair_archive_72761634",
            "memory_merge_frozen_pair_archive_e2c2ef49",
        ] {
            assert!(is_one_off(key) && !is_read(key), "{key}");
        }
        for key in [
            "handoff",
            "coordinator_cycle",
            "queue_handoff",
            "train1",
            "deadbeef_note",
            "worker_session",
        ] {
            assert!(!is_one_off(key), "{key}");
        }
    }

    #[test]
    fn the_families_are_held_whatever_stamp_they_carry() {
        for key in [
            "handoff_20261123T1405Z",
            "handoff_90b6_FULL_accepted_20261030T2300Z",
            "david_order_20261124T171058Z",
            "conductor_order_add_20261028T2133Z",
            "coordinator_order_add_20261130T022530Z",
            "decided_2026-11-13_6ab85352",
            "factory_restart_20261029T141859Z",
            "gate_settlement_b2cf8d80-cc28-4345-bce4-c038e8fcd2f9",
            "reoffer_consumed_1c03eeb0-0000-4000-8000-000000000001",
            "executor.source_claim",
            "trust_boundary",
        ] {
            assert!(is_read(key), "{key}");
        }
        for key in ["handoff_notes", "s1_repair_handoff", "decidedly_20261123"] {
            assert!(!is_read(key), "{key}");
        }
    }

    #[test]
    fn the_inventory_is_sorted_and_names_each_key_once() {
        assert!(KEYS.windows(2).all(|w| w[0] < w[1]), "{KEYS:?}");
        assert!(FAMILIES.windows(2).all(|w| w[0] < w[1]), "{FAMILIES:?}");
    }
}
