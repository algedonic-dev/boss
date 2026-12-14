//! Wire types for the delivery-policy surface.
//!
//! `DeliveryPolicyRow` is deliberately the RAW registry row, exactly as
//! `cadence::types::CadenceRuleRow` is, and for the same reason: the
//! conductor owns the parse because it owns the consequence. A row with
//! a nonsense budget is skipped loudly in the conductor's journal and
//! the compiled fallback carries the train; an API that parsed and
//! 500'd would turn one bad registry row into a pipeline that cannot
//! board at all — a policy registry must not become a new way to wedge
//! every train.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::registry::WorkflowStatus;

/// One row of `delivery_policy`, unparsed.
///
/// ONE ROW IS THE WHOLE POLICY — the `workflows` shape, not the
/// `cadence_rules` shape. A Job pins one workflow version; a train pins
/// one policy version (`metadata.delivery_policy_version`), which is
/// only expressible if the version numbers one bundle rather than one
/// setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryPolicyRow {
    pub name: String,
    pub version: i32,
    /// Strikes before boarding holds a car back.
    pub max_red_trains: i32,
    /// Hours without a step completion before an open train counts stalled.
    pub stall_hours: i32,
    /// Wall clock the whole consist check may spend.
    pub consist_budget_secs: i32,
    /// Characters of a failing lint's output that go on the record.
    pub consist_output_budget: i32,
    /// How many filenames a consist refusal names.
    pub consist_files_named: i32,
    /// Characters of conflicted-file list on a left-behind car's chip.
    pub skip_reason_file_budget: i32,
    /// Characters of a jobs-API blip's cause in the journal.
    pub blip_cause_budget: i32,
    /// GB of free disk the CI host's latest host-scope estate
    /// observation must show before boarding assembles a consist.
    pub ci_host_floor_gb: i32,
    /// Staged ownership cutover. Publishing resident is an explicit
    /// rollout act after compatible writers and legacy drain are proved.
    #[serde(default = "legacy_gate_queue_owner")]
    pub gate_queue_owner: String,
    /// Minutes a car gate may wait in the gate line before it goes
    /// before the dock's re-gates (backlog 7c2ad89b). A waiting train
    /// still goes first. Defaults to the column's own DEFAULT, so a row
    /// served before the column existed reads the same bound.
    #[serde(default = "default_car_gate_age_bound_mins")]
    pub car_gate_age_bound_mins: i32,
    /// Held cars at or over which a review owed on a car outranks urgent
    /// builds at `boss dispatch`'s urgent-first door (backlog 544984e5;
    /// design 3f6b579f D1 rule 2). Defaults to the column's own DEFAULT,
    /// so a row served before the column existed reads the same bound.
    #[serde(default = "default_held_review_bound")]
    pub held_review_bound: i32,
    /// Cars waiting for a gate bay under which the gates' buffer is short
    /// (backlog 9dbac3e7; fb016721, David 2026-12-03: "we like to have at
    /// least a few cars always waiting", 3 to start, his to tune). The yard
    /// serves it beside the cars waiting as `gates.floor`; the conductor
    /// does not read it. Defaults to the column's own DEFAULT, so a row
    /// served before the column existed reads the same floor.
    #[serde(default = "default_gate_queue_floor")]
    pub gate_queue_floor: i32,
    // NO GATE CAPACITY HERE. `gate_max_concurrent` was this row's until
    // policy v11; since item 0a78f8f8 (factory taxonomy M2) the capacity
    // is the `bays` of the `gates` equipment station
    // (`crate::stations::GATES_STATION`), its one home (CLAUDE.md §9a).
    /// Optional lighter-delivery eligibility and evidence contract. Old policy
    /// versions have no such contract and retain image delivery. Consumers
    /// refuse malformed channel data to that same heavier route.
    #[serde(default)]
    pub channels: serde_json::Value,
}

pub fn legacy_gate_queue_owner() -> String {
    "legacy".into()
}

/// The car gates' age bound a row that does not state one carries —
/// the migration's column DEFAULT
/// (`20261118210000-a-car-gate-past-its-bound-goes-before-the-dock.sql`)
/// and the conductor's compiled fallback, one constant (CLAUDE.md §9a).
/// It is also the age at which a request joins the bay line's front tier
/// (`line_order::standing`), so it is the two hours that line measured
/// (backlog 64d960e7): the worst wait on 2026-11-19 was 82 min, inside a
/// burst, and an urgent re-gate must still go before such a first gate;
/// two hours is past any burst that day yet short of a starving gate.
pub const DEFAULT_CAR_GATE_AGE_BOUND_MINS: i32 = 120;

pub fn default_car_gate_age_bound_mins() -> i32 {
    DEFAULT_CAR_GATE_AGE_BOUND_MINS
}

/// The held-review bound a row that does not state one carries — the
/// migration's column DEFAULT
/// (`20261126003000-an-owed-review-outranks-urgent-past-the-held-bound.sql`),
/// one constant (CLAUDE.md §9a). Ten is the start David decided
/// (2026-11-26, design 3f6b579f D1 as amended): on 2026-11-25 the pile
/// stood at 25 to 30 while no train arrived for five hours, and at 14 to
/// 17 the evening before, when reviews ran only when an order named them.
pub const DEFAULT_HELD_REVIEW_BOUND: i32 = 10;

pub fn default_held_review_bound() -> i32 {
    DEFAULT_HELD_REVIEW_BOUND
}

/// The gates' queue floor a row that does not state one carries — the
/// migration's column DEFAULT
/// (`20261203230000-the-gates-keep-a-queue-floor.sql`), one constant
/// (CLAUDE.md §9a). Three is the start David agreed on 2026-12-03 (one per
/// gate bay): read at 20:17Z that day, 2 of 3 bays ran with 0 queued and
/// 2 of 4 builder slots in use while about 1,300 build steps were ready.
pub const DEFAULT_GATE_QUEUE_FLOOR: i32 = 3;

pub fn default_gate_queue_floor() -> i32 {
    DEFAULT_GATE_QUEUE_FLOOR
}

pub fn resident_gate_queue(raw: &str) -> Result<bool, String> {
    match raw {
        "legacy" => Ok(false),
        "resident" => Ok(true),
        _ => Err(format!(
            "gate_queue_owner must name legacy or resident, got {raw}"
        )),
    }
}

impl DeliveryPolicyRow {
    /// Every budget, named as its column is — the eleven values the table
    /// CHECKs above 0.
    pub fn budgets(&self) -> [(&'static str, i32); 11] {
        [
            ("max_red_trains", self.max_red_trains),
            ("stall_hours", self.stall_hours),
            ("consist_budget_secs", self.consist_budget_secs),
            ("consist_output_budget", self.consist_output_budget),
            ("consist_files_named", self.consist_files_named),
            ("skip_reason_file_budget", self.skip_reason_file_budget),
            ("blip_cause_budget", self.blip_cause_budget),
            ("ci_host_floor_gb", self.ci_host_floor_gb),
            ("car_gate_age_bound_mins", self.car_gate_age_bound_mins),
            ("held_review_bound", self.held_review_bound),
            ("gate_queue_floor", self.gate_queue_floor),
        ]
    }
}

/// Would `delivery_policy` admit this row? The table's CHECKs — every
/// budget above 0 — as one Rust check, so a declaration is refused the
/// same way over either adapter.
///
/// WHY IT EXISTS (backlog be459ab9, found by the adapters-agree suite,
/// 2026-09-29). Postgres enforced the CHECKs and `InMemoryDeliveryPolicy`
/// enforced none, so a declaration the database refused as a storage
/// error naming a constraint landed in the double, retired the policy in
/// force, and was served to the conductor. Both adapters now run this
/// before writing and answer `DeliveryPolicyError::BadRequest` naming
/// the policy and the column. `the_policy_check_is_the_tables_check` (in
/// `the_adapters_agree_on_the_delivery_policy_registry_pg.rs`) holds it
/// to the live table BOTH ways. This is the registry's judgement only:
/// the conductor still parses what it reads (the module's `types` doc).
pub fn check_policy(row: &DeliveryPolicyRow) -> Result<(), String> {
    resident_gate_queue(&row.gate_queue_owner)?;
    match row.budgets().into_iter().find(|(_, v)| *v <= 0) {
        Some((column, v)) => Err(format!(
            "delivery policy {}@{}: {column} must be above 0, got {v}",
            row.name, row.version
        )),
        None => Ok(()),
    }
}

/// One row of `delivery_policy` as DECLARED — the wire row (which
/// already carries `name` and `version`) plus the column the conductor
/// never reads (`status`) and the one the seed stamps (`created_at`).
/// This is what the platform bundle
/// (`infra/platform/delivery-policy/<name>.toml`) declares and what
/// `DeliveryPolicyRegistry::live_versions` reads back, so the equality
/// pin compares the same shape on both sides. The columns live ONCE,
/// in [`DeliveryPolicyRow`], flattened here rather than repeated
/// (CLAUDE.md §9a): a budget added to the row is added to the
/// declaration by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryPolicySpec {
    pub status: WorkflowStatus,
    #[serde(flatten)]
    pub row: DeliveryPolicyRow,
    /// When the deployment was built — stamped by the seed's clock on
    /// the row it writes; never part of the declaration.
    pub created_at: DateTime<Utc>,
}

impl DeliveryPolicySpec {
    pub fn name(&self) -> &str {
        &self.row.name
    }

    pub fn version(&self) -> i32 {
        self.row.version
    }
}
