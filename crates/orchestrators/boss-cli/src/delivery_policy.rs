//! WHAT THE CONDUCTOR DECIDES BY. `train.rs` is what it DOES.
//!
//! That sentence is the whole boundary, and it is why this is a separate
//! file (David, 2026-08-24, resolving Q3: "it is part of the platform,
//! but we still want good separation of concerns"). Every number and
//! list in here is a POLICY question somebody could reasonably want
//! answered differently tomorrow; nothing in here merges, pushes, opens
//! a PR, or talks to a forge. `train.rs` does all of that, and now takes
//! its thresholds from a `DeliveryPolicy` handed to it — so a reader can
//! tell at a glance which code decides and which executes.
//!
//! The policy lives in the `delivery_policy` registry
//! (`infra/postgres/schema/202608242117-delivery-policy-registry.sql`),
//! is DECLARED in `infra/platform/delivery-policy/train-conductor.toml`
//! (since 2026-09-18, backlog 393d3234: the platform seed publishes the
//! bundle insert-if-missing by (name, version) at every start; before
//! it, two migrations were the row's only home), is resolved ONCE per
//! conductor invocation, and is threaded to the decision points.
//! Changing it is a version bump in that file that takes effect on the
//! next boarding — no code change, no train
//! (docs/design/delivery-as-protocol.md).
//!
//! THREE RULES KEEP IT FROM BECOMING WHAT IT REPLACES.
//!
//!   - THE FALLBACK IS THE OLD BEHAVIOUR, NOT A FAILURE. An unreachable
//!     or empty registry, or a row that does not parse, drops the
//!     conductor onto `DeliveryPolicy::compiled()` — the exact constants
//!     that were in `train.rs` before this file existed — and journals
//!     one loud line. A policy registry must not become a new way to
//!     wedge every train.
//!   - ALL OR NOTHING. A bad row is refused whole. Half a policy would
//!     silently pair registry values with compiled ones and nobody could
//!     afterwards say which rules a train actually ran under.
//!   - IN-FLIGHT TRAINS PIN. The version resolved at boarding is stamped
//!     on the train Job (`metadata.delivery_policy_version`) and
//!     reconcile judges that train against the version it departed
//!     under, exactly as a packet stays on the workflow version it was
//!     admitted under.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use boss_jobs::delivery::DeliveryPolicyRow;

/// The registry row the train conductor reads. One name, because there
/// is one delivery pipeline; the version is what moves.
pub(crate) const POLICY_NAME: &str = "train-conductor";

/// The version stamped on a policy that did not come from the registry.
/// Never pinned on a train — a record that claims a registry read which
/// never happened is worse than a record that claims nothing.
pub(crate) const NO_VERSION: i32 = 0;

// ---------------------------------------------------------------------------
// The compiled fallback — what `train.rs` used to hold, verbatim.
//
// These are not defaults in the "sensible starting value" sense. They
// are the values the pipeline ran on the day the policy moved into the
// registry, kept here so that losing the registry loses no behaviour.
//
// WHY THEY STAY NOW THAT THE BUNDLE IS THE DECLARED HOME (393d3234,
// car 4, 2026-09-18). The conductor runs outside the cluster with no
// tree and no database of its own; when the registry is unreachable,
// empty, or holds a row that does not parse, THESE are what board the
// train. A fact that lives twice gets an equality test (CLAUDE.md
// §9a): `tests::the_bundle_equals_the_compiled_fallback` holds these
// equal to `infra/platform/delivery-policy/train-conductor.toml` with
// no database, and `db_tests::the_seeded_policy_equals_the_compiled_
// fallback` closes the triangle through the migrations' own row.
// `estate_compare.rs` also reads `COMPILED_CI_HOST_FLOOR_GB` out of
// this file's text for its headroom-ceiling pin.
// ---------------------------------------------------------------------------

/// How many red trains a car may ride before boarding leaves it behind.
/// Two: one red is bad luck — the fault is usually a neighbour's — and a
/// second aboard a different consist is the car itself.
pub(crate) const COMPILED_MAX_RED_TRAINS: i64 = 2;

/// Hours without a step completion before an open train counts stalled.
pub(crate) const COMPILED_STALL_HOURS: i64 = 6;

/// Wall clock the whole consist check may spend before it stops asking
/// and lets the train go. It was 60 when the set cost ~9 seconds; policy
/// v6 (backlog 0491b7d6, 2026-10-01) measured 94 lints at 85-89 s serial,
/// CPU-bound at the conductor's 1-CPU limit, so 60 spent itself after 68
/// of 94 on every board and 26 never ran. 120 is ~40% over that.
pub(crate) const COMPILED_CONSIST_BUDGET_SECS: u64 = 120;

/// How much of a failing lint's output goes on the record: enough to act
/// on, bounded so a chatty check cannot bloat a Job's metadata.
pub(crate) const COMPILED_CONSIST_OUTPUT_BUDGET: usize = 1200;

/// How many files a consist refusal names. The reason string is read on
/// a chip in the yard; past a handful it stops being a hint.
pub(crate) const COMPILED_CONSIST_FILES_NAMED: usize = 6;

/// Character budget for the file list in a conflict skip reason. The
/// reason lands on the car Job's `metadata.skip_reason`, which the
/// yard's PacketCard renders as a chip ("LEFT BEHIND — `<reason>`") — past
/// this budget the list truncates to a count.
pub(crate) const COMPILED_SKIP_REASON_FILE_BUDGET: usize = 96;

/// Character budget for a jobs-API blip's cause in the journal.
pub(crate) const COMPILED_BLIP_CAUSE_BUDGET: usize = 80;

/// GB of free disk the CI host's latest host-scope estate observation
/// must show before boarding assembles a consist (2026-09-03: two
/// consists boarded onto a full CI host and each burned a whole CI
/// cycle discovering it). Unlike its siblings this constant has no
/// pre-registry ancestor in `train.rs` — the check is new — so the
/// number is derived rather than carried over: gate.sh's disk-floor
/// note measured a COLD workspace build at ~74GB on the forge host,
/// and the locomotive's run-START floor of 70 passed that night while
/// the run still died mid-flight, because a start floor cannot see the
/// consist's mid-run consumption. 90 is the measured cold build plus
/// headroom for exactly that growth.
pub(crate) const COMPILED_CI_HOST_FLOOR_GB: i64 = 40;

// THE GATE CAPACITY IS NOT POLICY ANY MORE. It was, from 2026-09-03 to
// 2026-11-03 (`gate_max_concurrent` on the row, `COMPILED_GATE_MAX_
// CONCURRENT` here, moved 3 -> 4 -> 3 -> 4 -> 3 -> 2 by policy v3-v11;
// the bundle file's header keeps each reason). Since item 0a78f8f8
// (factory taxonomy M2) it is the `bays` of the `gates` equipment
// station, read by `crate::gate::max_concurrent`, and its one compiled
// fallback is `boss_jobs::stations::COMPILED_GATE_BAYS` — so the yard's
// copy and this crate's, held equal across crates by a pin, collapsed
// into one constant (CLAUDE.md §9a).

// WHICH LINTS THE CONSIST CHECK LEAVES OUT IS NOT POLICY ANY MORE. It
// was, from 2026-08-24 to 2026-09-18 (`consist_excluded_lints` on the
// row, `COMPILED_EXCLUDED_LINTS` here): a copy of the four names that
// gate.sh also listed, held equal to gate.sh's by nothing — one of five
// copies (tech-debt audit H9, backlog 6fa15484). Whether a lint needs
// more than a tree is a fact about the LINT, known to whoever writes it,
// so each such lint now declares it in its own header and the conductor
// asks the assembled tree's gate.sh (`train.rs::gate_exclusions`). The
// column was dropped with it; the seed migration's four entries stay in
// history as the row they were.

// ---------------------------------------------------------------------------
// The resolved policy
// ---------------------------------------------------------------------------

/// The delivery policy in force for one conductor invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeliveryPolicy {
    /// The registry version this came from, or `NO_VERSION` for the
    /// compiled fallback.
    pub(crate) version: i32,
    pub(crate) max_red_trains: i64,
    pub(crate) stall_hours: i64,
    pub(crate) consist_budget: Duration,
    pub(crate) consist_output_budget: usize,
    pub(crate) consist_files_named: usize,
    pub(crate) skip_reason_file_budget: usize,
    pub(crate) blip_cause_budget: usize,
    pub(crate) ci_host_floor_gb: i64,
    /// Minutes a car gate waits in line before it goes before the dock's
    /// re-gates (backlog 7c2ad89b); a waiting train still goes first.
    pub(crate) car_gate_age_bound_mins: i64,
    pub(crate) gate_queue_resident: bool,
    /// A registry version may authorize a lighter evidence path. Fallbacks
    /// deliberately carry no such authority.
    pub(crate) channels: Value,
}

impl DeliveryPolicy {
    /// The constants `train.rs` held before the registry existed.
    pub(crate) fn compiled() -> Self {
        DeliveryPolicy {
            version: NO_VERSION,
            max_red_trains: COMPILED_MAX_RED_TRAINS,
            stall_hours: COMPILED_STALL_HOURS,
            consist_budget: Duration::from_secs(COMPILED_CONSIST_BUDGET_SECS),
            consist_output_budget: COMPILED_CONSIST_OUTPUT_BUDGET,
            consist_files_named: COMPILED_CONSIST_FILES_NAMED,
            skip_reason_file_budget: COMPILED_SKIP_REASON_FILE_BUDGET,
            blip_cause_budget: COMPILED_BLIP_CAUSE_BUDGET,
            ci_host_floor_gb: COMPILED_CI_HOST_FLOOR_GB,
            // The registry's own default, one constant with the column's
            // DEFAULT rather than a third copy (CLAUDE.md §9a).
            car_gate_age_bound_mins: boss_jobs::delivery::DEFAULT_CAR_GATE_AGE_BOUND_MINS as i64,
            // The bundle's owner since v10 (backlog e1943ef0), held equal
            // by `the_bundle_equals_the_compiled_fallback`. Informational
            // here: `boss gate` reads the owner from the registry only and
            // refuses rather than fall back (gate/reservation/staging.rs).
            gate_queue_resident: true,
            channels: Value::Null,
        }
    }

    /// Did this come out of the registry, or off the fallback?
    pub(crate) fn is_from_registry(&self) -> bool {
        self.version != NO_VERSION
    }
}

// ---------------------------------------------------------------------------
// Parsing — the conductor owns it, because it owns the consequence
// ---------------------------------------------------------------------------

fn positive_i64(field: &str, v: i32) -> Result<i64> {
    if v <= 0 {
        bail!("{field} must be positive, got {v}");
    }
    Ok(v as i64)
}

fn positive_usize(field: &str, v: i32) -> Result<usize> {
    usize::try_from(positive_i64(field, v)?)
        .map_err(|_| anyhow!("{field} does not fit this machine's usize: {v}"))
}

/// A registry row becomes a policy, or it does not become one at all.
pub(crate) fn parse(row: DeliveryPolicyRow) -> Result<DeliveryPolicy> {
    Ok(DeliveryPolicy {
        version: row.version,
        max_red_trains: positive_i64("max_red_trains", row.max_red_trains)?,
        stall_hours: positive_i64("stall_hours", row.stall_hours)?,
        consist_budget: Duration::from_secs(positive_i64(
            "consist_budget_secs",
            row.consist_budget_secs,
        )? as u64),
        consist_output_budget: positive_usize("consist_output_budget", row.consist_output_budget)?,
        consist_files_named: positive_usize("consist_files_named", row.consist_files_named)?,
        skip_reason_file_budget: positive_usize(
            "skip_reason_file_budget",
            row.skip_reason_file_budget,
        )?,
        blip_cause_budget: positive_usize("blip_cause_budget", row.blip_cause_budget)?,
        ci_host_floor_gb: positive_i64("ci_host_floor_gb", row.ci_host_floor_gb)?,
        car_gate_age_bound_mins: positive_i64(
            "car_gate_age_bound_mins",
            row.car_gate_age_bound_mins,
        )?,
        gate_queue_resident: boss_jobs::delivery::resident_gate_queue(&row.gate_queue_owner)
            .map_err(anyhow::Error::msg)?,
        channels: row.channels,
    })
}

/// Turn whatever the registry read produced into the policy to run on.
/// Never fails: the compiled fallback is always available, and every
/// path onto it says so exactly once, in the caller's journal idiom.
pub(crate) fn resolve_from(
    fetched: Result<Option<DeliveryPolicyRow>>,
    journal: &dyn Fn(&str),
) -> DeliveryPolicy {
    let fell_back = |why: String| -> DeliveryPolicy {
        journal(&format!(
            "delivery policy: {why} — running on the compiled defaults \
             (hold {COMPILED_MAX_RED_TRAINS}, stall {COMPILED_STALL_HOURS}h); \
             no policy version will be pinned on this train"
        ));
        DeliveryPolicy::compiled()
    };
    match fetched {
        Err(e) => fell_back(format!("registry unreachable ({})", one_line(&e))),
        Ok(None) => fell_back(format!("no active `{POLICY_NAME}` row")),
        Ok(Some(row)) => match parse(row) {
            Ok(p) => p,
            Err(e) => fell_back(format!("active row is unusable ({e})")),
        },
    }
}

/// The first line of an error chain — the journal already implies the
/// url, and a wrapped cause reads as three copies of one fact.
fn one_line(e: &anyhow::Error) -> String {
    let text = format!("{e}");
    text.lines().next().unwrap_or_default().trim().to_string()
}

// ---------------------------------------------------------------------------
// Pinning — a train is judged by the rules it departed under
// ---------------------------------------------------------------------------

/// What a departing train records about the policy it left on. Empty
/// when the conductor ran on the compiled fallback: there is no version
/// to name, and inventing one would make the record lie.
pub(crate) fn pin_stamps(policy: &DeliveryPolicy) -> Vec<(&'static str, Value)> {
    if !policy.is_from_registry() {
        return Vec::new();
    }
    vec![("delivery_policy_version", json!(policy.version))]
}

/// The policy version a train departed under, if it recorded one.
/// Trains that departed before pinning existed have none, and are
/// judged by whatever is in force — the only honest answer available.
pub(crate) fn pinned_version(train: &Value) -> Option<i32> {
    train
        .get("metadata")?
        .get("delivery_policy_version")?
        .as_i64()?
        .try_into()
        .ok()
}

/// Which version reconcile must go and fetch for this train — `None`
/// when the active policy already IS the pinned one, which is the
/// ordinary case and costs no call.
pub(crate) fn version_to_fetch(train: &Value, active: &DeliveryPolicy) -> Option<i32> {
    let pinned = pinned_version(train)?;
    (pinned != active.version).then_some(pinned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The gate bound, read where it lives: the `gates` equipment
    /// station's bays (item 0a78f8f8), and the one compiled fallback a
    /// dark registry leaves a gate on.
    #[test]
    fn the_micron_gate_drive_bays_admit_a_third_gate_and_refuse_a_fourth() {
        let declared = boss_jobs::seed_loader::load_stations(
            boss_jobs::station_seed::platform_stations_path(),
        )
        .unwrap()
        .into_iter()
        .find(|row| row.name == boss_jobs::stations::GATES_STATION)
        .unwrap()
        .bays
        .unwrap();
        // 121f44a1 D2: two until the drive is replaced, then three, then
        // a measured four. The Kingston delivered 2.62 gates/h with two
        // and 2.38 with three occupied; the Micron 7400 that replaced it
        // on 2026-11-07 left a gate CPU-bound (io.some 9 s of 2081 s,
        // backlog a082371d), so the DRIVE's bound is three and a fourth
        // gate on it waits for its own measurement. Since design f0a10a23
        // a bay is a node's (car 1) and the station's bays are the sum of
        // its gate hosts' (car 5 adds w-4's one, on its own disk), so the
        // Micron drive's three is w-1's host row, read from gates.toml,
        // and the fourth gate the station admits runs on w-4, never on
        // that drive (car 5's first gate 82eaae45 read the station total
        // as the drive's and failed here).
        let text = std::fs::read_to_string(format!(
            "{}/gates.toml",
            boss_jobs::station_seed::platform_stations_path()
        ))
        .unwrap();
        let doc: toml::Value = toml::from_str(&text).unwrap();
        let hosts = doc["station"][0]["gate_hosts"].as_array().unwrap();
        let bays_of = |node: &str| -> i64 {
            hosts
                .iter()
                .filter(|h| h["node"].as_str() == Some(node))
                .map(|h| h["bays"].as_integer().unwrap())
                .sum()
        };
        assert_eq!(bays_of("w-1"), 3, "the Micron drive on w-1 runs three");
        let elsewhere: i64 = hosts
            .iter()
            .filter(|h| h["node"].as_str() != Some("w-1"))
            .map(|h| h["bays"].as_integer().unwrap())
            .sum();
        // Exercise the actual admission predicate, including trains, on
        // declared and dark reads: the bound is the drive's three plus
        // every other host's bays, and one gate more waits.
        for bays in [declared, boss_jobs::stations::COMPILED_GATE_BAYS] {
            assert_eq!(i64::from(bays), 3 + elsewhere, "bays={bays}");
            let bound = usize::try_from(bays).unwrap();
            for who in [crate::gate::Requester::Car, crate::gate::Requester::Train] {
                assert!(
                    crate::gate::admits(bound - 1, 0, bound, who),
                    "the last bay admits its gate; bound={bound}"
                );
                assert!(
                    !crate::gate::admits(bound, 0, bound, who),
                    "a gate beyond the hosts' bays waits; bound={bound}"
                );
            }
        }
    }

    // -- the equality that makes this car a no-op -----------------------

    #[test]
    fn the_compiled_fallback_is_the_conductors_previous_constants() {
        let p = DeliveryPolicy::compiled();
        assert_eq!(p.max_red_trains, 2, "train.rs MAX_RED_TRAINS");
        assert_eq!(p.stall_hours, 6, "Config::stall_hours default");
        assert_eq!(
            p.consist_budget,
            Duration::from_secs(120),
            "policy v6 (backlog 0491b7d6, 2026-10-01): 94 consist lints take 85-89 s \
             serial at the conductor's 1-CPU limit, so 60 s skipped 26 of them"
        );
        assert_eq!(p.consist_output_budget, 1200);
        assert_eq!(p.consist_files_named, 6);
        assert_eq!(p.skip_reason_file_budget, 96);
        assert_eq!(p.blip_cause_budget, 80);
        assert_eq!(
            p.ci_host_floor_gb, 40,
            "policy v3 (approval d99b198d, 2026-09-05): the forge runs lean CI green at \
             60-70GB free and the locomotive's own door was 70 (40 since 2026-09-16, the \
             same number), so the boarding floor sits at or under it; the old 90 measured \
             a FULL gate build that now runs in-cluster"
        );
        assert_eq!(
            p.car_gate_age_bound_mins, 120,
            "policy v13 (backlog 7c2ad89b, 2026-11-18): car gate 476673fa waited over two \
             hours behind dock re-gates; the bound is also the bay line's front-tier age, \
             which 64d960e7 measured at two hours"
        );
        assert_eq!(
            p.version, NO_VERSION,
            "the compiled fallback is not a registry version and must never \
             be pinned on a train as if it were"
        );
    }

    // -- parsing a row -------------------------------------------------

    fn row() -> DeliveryPolicyRow {
        DeliveryPolicyRow {
            name: POLICY_NAME.to_string(),
            version: 7,
            max_red_trains: 3,
            stall_hours: 9,
            consist_budget_secs: 30,
            consist_output_budget: 400,
            consist_files_named: 2,
            skip_reason_file_budget: 50,
            blip_cause_budget: 40,
            ci_host_floor_gb: 120,
            gate_queue_owner: boss_jobs::delivery::legacy_gate_queue_owner(),
            car_gate_age_bound_mins: 45,
            held_review_bound: boss_jobs::delivery::DEFAULT_HELD_REVIEW_BOUND,
            gate_queue_floor: boss_jobs::delivery::DEFAULT_GATE_QUEUE_FLOOR,
            channels: serde_json::Value::Null,
        }
    }

    #[test]
    fn unknown_gate_queue_ownership_is_refused() {
        let mut wire = serde_json::to_value(row()).unwrap();
        wire["gate_queue_owner"] = serde_json::json!("invented-owner");
        let raw: DeliveryPolicyRow = serde_json::from_value(wire).unwrap();
        assert!(
            parse(raw).is_err(),
            "an unrecognized queue owner cannot silently select the legacy launcher"
        );
    }

    #[test]
    fn a_well_formed_row_becomes_the_policy_it_states() {
        let p = parse(row()).expect("a complete row parses");
        assert_eq!(p.version, 7);
        assert_eq!(p.max_red_trains, 3);
        assert_eq!(p.stall_hours, 9);
        assert_eq!(p.consist_budget, Duration::from_secs(30));
        assert_eq!(p.consist_output_budget, 400);
        assert_eq!(p.consist_files_named, 2);
        assert_eq!(p.skip_reason_file_budget, 50);
        assert_eq!(p.blip_cause_budget, 40);
        assert_eq!(p.ci_host_floor_gb, 120);
        assert_eq!(p.car_gate_age_bound_mins, 45);
    }

    /// A zero bound would put every car gate before the dock the moment
    /// it queued — the dock's place gone by accident (backlog 7c2ad89b).
    #[test]
    fn a_non_positive_car_gate_age_bound_is_refused() {
        let mut r = row();
        r.car_gate_age_bound_mins = 0;
        let e = parse(r).expect_err("zero is not a bound");
        assert!(
            format!("{e}").contains("car_gate_age_bound_mins"),
            "the complaint names the field: {e}"
        );
    }

    #[test]
    fn a_non_positive_number_is_refused_rather_than_obeyed() {
        // The schema's CHECKs say the same thing, but the conductor
        // reads over HTTP and must not depend on having been served by
        // the database it thinks it was.
        let mut r = row();
        r.consist_files_named = 0;
        let e = parse(r).expect_err("zero is not a budget");
        assert!(
            format!("{e}").contains("consist_files_named"),
            "the complaint names the field so the fix is obvious: {e}"
        );
    }

    #[test]
    fn a_non_positive_ci_host_floor_is_refused() {
        // A zero floor would wave every boarding through and read as
        // "the check ran"; that is worse than no check at all.
        let mut r = row();
        r.ci_host_floor_gb = 0;
        let e = parse(r).expect_err("zero is not a floor");
        assert!(
            format!("{e}").contains("ci_host_floor_gb"),
            "the complaint names the field: {e}"
        );
    }

    // -- resolution, and the loud fallback -----------------------------

    /// Journal capture — the conductor's loud line is part of the
    /// contract, not decoration. A registry that silently stops
    /// answering must not look like a registry that agrees with the
    /// compiled defaults.
    fn journalled(fetched: Result<Option<DeliveryPolicyRow>>) -> (DeliveryPolicy, Vec<String>) {
        let lines = std::cell::RefCell::new(Vec::new());
        let policy = resolve_from(fetched, &|m: &str| lines.borrow_mut().push(m.to_string()));
        (policy, lines.into_inner())
    }

    #[test]
    fn a_readable_row_is_the_policy_and_says_nothing() {
        let (p, lines) = journalled(Ok(Some(row())));
        assert_eq!(p.version, 7);
        assert!(lines.is_empty(), "the happy path is quiet: {lines:?}");
    }

    #[test]
    fn an_unreachable_registry_falls_back_loudly() {
        let (p, lines) = journalled(Err(anyhow!("Connection refused (os error 61)")));
        assert_eq!(
            p,
            DeliveryPolicy::compiled(),
            "a policy registry must not become a new way to wedge every train"
        );
        assert_eq!(lines.len(), 1, "exactly one line, not a per-decision drip");
        assert!(
            lines[0].contains("compiled defaults") && lines[0].contains("Connection refused"),
            "the line says what was used and why: {lines:?}"
        );
    }

    #[test]
    fn an_empty_registry_falls_back_loudly() {
        let (p, lines) = journalled(Ok(None));
        assert_eq!(p, DeliveryPolicy::compiled());
        assert!(
            lines.iter().any(|l| l.contains("no active")),
            "an empty registry reads differently from an unreachable one: {lines:?}"
        );
    }

    #[test]
    fn a_malformed_row_falls_back_loudly_rather_than_half_applying() {
        let mut r = row();
        r.stall_hours = -1;
        let (p, lines) = journalled(Ok(Some(r)));
        assert_eq!(
            p,
            DeliveryPolicy::compiled(),
            "half a policy is worse than none — the good fields would silently \
             pair with compiled ones and nobody could say which rules ran"
        );
        assert!(lines.iter().any(|l| l.contains("stall_hours")), "{lines:?}");
    }

    // -- pinning -------------------------------------------------------

    /// §9a pin, the half that needs no database: the bundle row
    /// `infra/platform/delivery-policy/train-conductor.toml` — the
    /// declared home of the policy since 393d3234 — parses to exactly
    /// the compiled fallback, version aside. The conductor runs on
    /// these numbers whether or not the registry answered, so the file
    /// an operator edits and the constants a dark registry falls back
    /// to must be one policy. Which one is authoritative is settled:
    /// the bundle; this test is what makes editing it without editing
    /// here a red gate rather than a silent fork.
    #[test]
    fn the_bundle_equals_the_compiled_fallback() {
        let bundle = boss_jobs::seed_loader::load_delivery_policies(
            boss_jobs::delivery_policy_seed::platform_delivery_policy_path(),
        )
        .expect("the platform delivery-policy bundle parses");
        let declared = bundle
            .into_iter()
            .find(|s| s.name() == POLICY_NAME)
            .unwrap_or_else(|| panic!("the bundle declares `{POLICY_NAME}`"));
        let declared = parse(declared.row).expect("the declared row parses");
        assert!(
            declared.is_from_registry(),
            "the bundle declares a real version, so a train departing under it pins one"
        );
        assert_eq!(
            DeliveryPolicy {
                version: NO_VERSION,
                channels: Value::Null,
                ..declared
            },
            DeliveryPolicy::compiled(),
            "infra/platform/delivery-policy/train-conductor.toml drifted from the \
             conductor's compiled fallback — one of them is now changing behaviour \
             the other does not, and which one runs depends on whether the registry \
             answered (left = bundle, right = compiled)"
        );
    }

    #[test]
    fn a_departing_train_carries_the_version_it_left_under() {
        let stamps = pin_stamps(&parse(row()).unwrap());
        assert_eq!(stamps, vec![("delivery_policy_version", json!(7))]);
    }

    #[test]
    fn a_train_departing_on_the_compiled_fallback_pins_nothing() {
        // There is no version to pin, and stamping a fake one would make
        // the record claim a registry read that never happened.
        assert!(pin_stamps(&DeliveryPolicy::compiled()).is_empty());
    }

    #[test]
    fn the_pin_is_read_back_off_the_trains_metadata() {
        let train = json!({"metadata": {"delivery_policy_version": 7}});
        assert_eq!(pinned_version(&train), Some(7));
    }

    #[test]
    fn a_train_that_departed_before_pinning_existed_has_no_pin() {
        assert_eq!(pinned_version(&json!({"metadata": {}})), None);
        assert_eq!(pinned_version(&json!({})), None);
        // A non-numeric stamp is not a version — reading it as one would
        // send reconcile hunting for a policy nobody wrote.
        assert_eq!(
            pinned_version(&json!({"metadata": {"delivery_policy_version": "7"}})),
            None
        );
    }

    #[test]
    fn a_pin_matching_the_active_version_needs_no_second_read() {
        let active = parse(row()).unwrap();
        let train = json!({"metadata": {"delivery_policy_version": 7}});
        assert_eq!(
            version_to_fetch(&train, &active),
            None,
            "the common case is that nothing changed mid-flight; a fetch per \
             train per tick would be pure cost"
        );
    }

    #[test]
    fn a_pin_that_differs_from_the_active_version_is_fetched() {
        let active = parse(row()).unwrap();
        let train = json!({"metadata": {"delivery_policy_version": 5}});
        assert_eq!(
            version_to_fetch(&train, &active),
            Some(5),
            "an edit landed while this train was running — it is judged by the \
             rules it departed under, not the ones in force now"
        );
    }

    #[test]
    fn an_unpinned_train_is_judged_by_whatever_is_in_force() {
        let active = parse(row()).unwrap();
        assert_eq!(version_to_fetch(&json!({"metadata": {}}), &active), None);
    }
}

// ---------------------------------------------------------------------------
// DB-backed test — the pin that makes this car a no-op by construction.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod db_tests {
    use super::*;
    use boss_jobs::delivery::{DeliveryPolicyRepository, PgDeliveryPolicy};

    /// THE CLAIM OF THE WHOLE CAR: moving the numbers into a registry
    /// changed no behaviour. The seeded row, read through the same port
    /// the jobs API serves it from and parsed by the same parser the
    /// conductor uses, must equal the constants `train.rs` held before —
    /// version aside, which the fallback cannot have.
    ///
    /// This is the collapse CLAUDE.md §9a asks for. The numbers are
    /// written down twice by necessity (a migration cannot read Rust and
    /// a Rust fallback cannot read SQL), so equality is the mechanism
    /// rather than a comment asking the next person to keep them in
    /// step. Since 393d3234 the migrations are history and the bundle
    /// is the declared home — `tests::the_bundle_equals_the_compiled_
    /// fallback` pins that side with no database, and boss-jobs'
    /// `the_delivery_policy_bundle_is_the_migrations_pg` holds bundle
    /// and migrations equal; this test keeps the third side of the
    /// triangle, the one that sees what a fresh database actually
    /// serves.
    ///
    /// WHAT A FRESH DATABASE SERVES IS MIGRATIONS THEN SEED. Until
    /// 2026-09-28 this read the migrations' row alone, which was the
    /// served row only while the bundle sat at the migrations' v2. The
    /// first bundle-only bump — v3, the fourth gate bay (backlog
    /// 366c2ed5) — made the migrations HISTORY: every deployment's boot
    /// runs the platform seed, which publishes v3 over them. So this
    /// runs the same seed over the same bundle and reads what the jobs
    /// API would then serve; the migrations stay exactly as they are.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_seeded_policy_equals_the_compiled_fallback() {
        let db = boss_testing::TestDb::new().await;
        let repo = PgDeliveryPolicy::new(db.pool.clone());
        let bundle = boss_jobs::seed_loader::load_delivery_policies(
            boss_jobs::delivery_policy_seed::platform_delivery_policy_path(),
        )
        .expect("the platform delivery-policy bundle parses");
        boss_jobs::delivery_policy_seed::seed_delivery_policies(
            &repo,
            &bundle,
            &boss_core::actor::ActorId::Automation("platform-workflow-seed".into()),
            chrono::Utc::now(),
            false,
        )
        .await
        .expect("the bundle seeds over the migrations, as every boot does");
        let row = repo
            .active_policy(POLICY_NAME)
            .await
            .unwrap()
            .expect("migrations then seed leave one active policy");
        let seeded = parse(row).expect("the seeded row parses");

        let compiled = DeliveryPolicy::compiled();
        assert_eq!(
            DeliveryPolicy {
                version: NO_VERSION,
                channels: Value::Null,
                ..seeded.clone()
            },
            compiled,
            "the seeded delivery policy drifted from the conductor's compiled \
             fallback — one of them is now changing behaviour the other does \
             not, and which one runs depends on whether the registry answered"
        );
        assert!(
            seeded.is_from_registry(),
            "the seed is a real version, so a train departing under it pins one"
        );
    }
}
