//! The station tree and the pools it holds from — T2+T5 of design
//! 4b27a65a (backlog 3f58c823), carried as one bundle car by David's
//! `bundle_decision_20261106_1944Z`, whose acceptance is pinned here:
//!
//! 1. **The paper reorganization is row edits alone.** Handoff §10: "drop
//!    Documentation, add Operations, move the back half of pr-train" is
//!    one station row deleted, four added and three `parent` edits — done
//!    here to the bundle's own TOML files, published through the seed,
//!    and judged by the tree rules, with no code between. So is
//!    re-parenting one station: one field and its version bump.
//! 2. **An old build reads the new rows.** The rollback pin, in the shape
//!    backlog fb893bba set for pools: the readers of the build before
//!    this car, frozen below, read every new station and pool row.
//! 3. **The tree read serves the real hosts** from the estate registry —
//!    every node infra/estate/estate.toml declares, joined to its pool.
//!
//! And the pins that keep the bundle one tree: one root, every row in it,
//! every automation row a station's machine, every estate node its host pool.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::actor::ActorId;
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::pools::{InMemoryPools, PoolSpec, load_pools, platform_pools_path, seed_pools};
use boss_jobs::registry::WorkflowStatus;
use boss_jobs::seed_loader::load_stations;
use boss_jobs::station_seed::{platform_stations_path, seed_stations};
use boss_jobs::station_tree::{
    address_of, host_of, protocol_owner, subtree, validate_automation_stations,
    validate_protocol_owners, validate_protocol_subtree, validate_station_tree,
};
use boss_jobs::stations::{LinkedStationVersion, StationError, TreeJudge};
use boss_jobs::{InMemoryJobs, InMemoryStations, JobsRepository, StationRegistry, StationSpec};
use boss_policy_client::types::{AccessTier, User};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use tower::ServiceExt;

/// The seed's root station, by its row's NAME. Addresses here are built
/// from it, never spelled whole: the address lives in the rows (handoff
/// §8.1), and these tests check that the rows derive the one asserted.
const ROOT: &str = "algedonic";

fn stations() -> Vec<StationSpec> {
    load_stations(platform_stations_path()).expect("the platform station bundle parses")
}

fn pools() -> Vec<PoolSpec> {
    load_pools(platform_pools_path()).expect("the platform pool bundle parses")
}

#[test]
fn engineering_account_capacity_can_change_without_a_station_edit() {
    use boss_jobs::pools::{PoolCapacity, registry_change_failures};

    let stations = stations();
    let before = pools();
    let mut after = before.clone();
    let engineering = stations
        .iter()
        .find(|station| station.name == "engineering")
        .expect("the Engineering station is declared");

    for (name, slots) in [
        ("account:anthropic:claude-a", 3),
        ("account:openai:codex", 1),
    ] {
        let account = after
            .iter_mut()
            .find(|pool| pool.name == name)
            .unwrap_or_else(|| panic!("{name} is declared"));
        account.capacity = PoolCapacity::Configured {
            amount: slots.into(),
        };
        assert!(!engineering.borrow_limit.contains_key(name), "{name}");
    }

    let failures = registry_change_failures(&before, &after, &stations, &[]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn named<'a>(rows: &'a [StationSpec], name: &str) -> &'a StationSpec {
    rows.iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("the bundle declares `{name}`"))
}

fn id_of(rows: &[StationSpec], name: &str) -> String {
    named(rows, name).id.clone().expect("a tree row has an id")
}

fn actor() -> ActorId {
    ActorId::Automation("platform-workflow-seed".into())
}

fn at(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_762_000_000 + secs, 0).expect("fixed instant")
}

/// A station registry that judges `admits_with` against the Workflow
/// bundle, published first as the platform seed publishes it (the
/// admission station admits with marshal-a-car, 00fa31bf).
async fn stations_with_the_workflow_bundle() -> InMemoryStations {
    use boss_jobs::WorkflowRegistry as _;
    let workflows = Arc::new(boss_jobs::registry::InMemoryWorkflows::for_fixture());
    let bundle =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the Workflow bundle parses");
    workflows
        .bootstrap_reconcile(&bundle, &actor(), at(0))
        .await
        .expect("the Workflow bundle publishes");
    InMemoryStations::new().with_admission_workflows(workflows)
}

// -- every protocol names its owner (T6, backlog baac0b65) -------------------

/// Design c0ae096f §1 (David, 2026-11-10 ~19:40Z; car 2 of that design,
/// backlog baac0b65): the owner of every platform protocol, by station
/// NAME so the ids stay in rows. It supersedes the first assignment
/// (docs/design/station-tree.md §2, landed by car c5894471) on twelve
/// rows; the two maintenance families the table does not name follow
/// its prose: every `maintenance-*` row but the ledger two is
/// Operations', as is every `prepare-*-deposit-key` row.
const DECIDED_OWNERS: [(&str, &[&str]); 8] = [
    // Not placed by c0ae096f, which predates it: Engineering's admission
    // protocol (00fa31bf), namespaced to the station that admits with it
    // (design ac03ddee D1).
    ("admission", &["marshal-a-car"]),
    // Nor was the Testing station's (4d416279, design ac03ddee position
    // 5): the gates row admits with it, so it is namespaced to gates.
    ("gates", &["test-a-change"]),
    // The other stations a change goes round (4d416279 slice (b2)).
    ("development", &["develop-a-change"]),
    ("loading-dock", &["load-a-change"]),
    (
        "engineering",
        &[
            "make-a-change",
            "ship-a-change",
            "gate-run",
            "pr-train",
            "rerail-a-car",
            "park-a-job",
            "emergency-merge",
            "flight-a-change",
            "station-hold",
            "agent-run",
            "agent-execution",
            "enroll-a-managed-agent",
            "design-doc",
            "design-doc-review",
            "workflow-design",
            "protocol-experiment",
            "protocol-retro",
            "publish-a-protocol",
            "publish-to-github",
            "page-audit",
            "doc-flatten",
            "browser-renderer-observation",
            // Not placed by c0ae096f, which predates it: the packet a
            // nonauthor's qualification of a landed car runs on (design
            // 4943a537) belongs to the line the car came off.
            "car-qualification",
            // Not placed by c0ae096f, which predates it: the owner's
            // passkey approval of an automation row's read tier (backlog
            // fdc9901d, design 308ccde1 Q1) guards the automation
            // registry Engineering's tier door writes, as
            // publish-a-protocol guards the workflow registry.
            "record-an-automation-tier",
            // Not placed by c0ae096f, which predates it: the founder's
            // passkey approval of correcting a held car's reservation
            // (backlog c3e83668, design 2b3a267e Q1) guards the line the
            // car waits on.
            "correct-a-release-reservation",
            // Not placed by c0ae096f, which predates it: the weekly
            // comparison of the agent CLI pin with its published release
            // (backlog be33c405) guards the tools Engineering's agents
            // run on, beside enroll-a-managed-agent.
            "agent-cli-version-review",
        ],
    ),
    (
        "operations",
        &[
            "node-maintenance-window",
            "join-a-node",
            "replace-a-disk",
            "regenerate-deployment",
            "roll-the-dev-pod",
            "ops-request",
            "diagnostic-request",
            "diagnostic-recovery-assessment",
            "incident",
            "dns-zone-observation",
            "inspect-a-github-installation",
            "rotate-a-credential",
            "confirm-recovery-sheet-kept",
            "reprint-recovery-sheet",
            "break-glass-enrolment",
            "runtime-roster-capture",
            // Not placed by c0ae096f, which predates it: the weekly
            // capacity review (design 27c94d85, backlog f75cebe0)
            // measures the estate Operations runs and asks before any
            // hardware is bought for it.
            "capacity-review",
            // The seat supervisor raises an operational alarm for the
            // platform owner, including while the seat cannot run (1bbbd7c5).
            "factory-seat-alarm",
        ],
    ),
    (
        ROOT,
        &[
            "backlog-item",
            "user-feedback",
            "approval",
            "publish-request",
            "passkey-promotion",
            "work-session",
            "department-retro",
            "correct-the-record",
            "learning",
            // Not placed by c0ae096f, which predates it: the envelope a
            // delayed rule's child waits in (backlog 84a010cb), and any
            // station's rule may declare one, so it is the root's like
            // `approval`.
            "delayed-admission",
            // Not placed by c0ae096f, which predates it: a dated release
            // milestone on a person's calendar (backlog fe199985, design
            // e1dba350) is the company's plan, not engineering's work,
            // and its one step stands on no queue but a calendar.
            "release-milestone",
            // Not placed by c0ae096f, which predates it: who may do what is
            // the company's to grant, whichever station's work the grant
            // is for (backlog 844aa03d, design 71f1113a), so it is the
            // root's like `approval`.
            "change-a-privilege",
        ],
    ),
    (
        "finance",
        &["maintenance-ledger-recognize", "maintenance-ledger-replay"],
    ),
];

/// The decided owner's station name for `kind`, if c0ae096f places it.
fn decided_owner(kind: &str) -> Option<&'static str> {
    let listed = DECIDED_OWNERS
        .iter()
        .find(|(_, kinds)| kinds.contains(&kind))
        .map(|(station, _)| *station);
    let family = (kind.starts_with("maintenance-")
        || (kind.starts_with("prepare-") && kind.ends_with("-deposit-key")))
    .then_some("operations");
    // The company's own: every standing station may admit with it (187ab077 D1).
    let shared = (kind == boss_jobs::station_frames::DEFAULT_ADMISSION_WORKFLOW).then_some(ROOT);
    listed.or(family).or(shared)
}

/// A HELD row (infra/platform/workflow-holds/) whose move the decided
/// table makes but no car makes for it: the row goes live only at the
/// platform owner's deliberate publish, so its move rides with his
/// next edit of it. Each names the owner it still carries, so the
/// exception cannot drift in silence and is deleted when the row moves.
const HELD_AWAITING_THE_OWNERS_PUBLISH: [(&str, &str); 1] = [("publish-a-protocol", ROOT)];

#[test]
fn every_platform_protocol_names_a_standing_owner_station() {
    let rows = stations();
    let workflows =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform workflow bundle parses");
    let failures = validate_protocol_owners(&workflows, &rows);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let misplaced: Vec<String> = workflows
        .iter()
        .filter_map(|w| {
            let Some(decided) = decided_owner(&w.kind) else {
                return Some(format!("{}: design c0ae096f places no owner", w.kind));
            };
            let station = HELD_AWAITING_THE_OWNERS_PUBLISH
                .iter()
                .find(|(kind, _)| *kind == w.kind)
                .map_or(decided, |(_, carried)| *carried);
            (protocol_owner(w) != Some(id_of(&rows, station).as_str())).then(|| {
                format!(
                    "{}: owner {:?}, but design c0ae096f places it at {station}",
                    w.kind,
                    protocol_owner(w)
                )
            })
        })
        .collect();
    assert!(misplaced.is_empty(), "{}", misplaced.join("\n"));
}

#[test]
fn the_default_admission_protocol_names_the_standing_root() {
    let rows = stations();
    let workflow_path =
        boss_testing::repo_root().join("infra/platform/workflows/default-station-admission.toml");
    let workflows = boss_jobs::seed_loader::load_workflows(workflow_path)
        .expect("the default admission protocol parses");
    let [default] = workflows.as_slice() else {
        panic!("expected one default admission protocol");
    };
    let failures = validate_protocol_owners(&workflows, &rows);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(protocol_owner(default), Some(id_of(&rows, ROOT).as_str()));
}

/// The twelve rows sweep 1 of design c0ae096f moves to their decided
/// owner (car db099d49, backlog baac0b65).
const MOVED_BY_SWEEP_1: [&str; 12] = [
    "incident",
    "break-glass-enrolment",
    "workflow-design",
    "protocol-experiment",
    "protocol-retro",
    "enroll-a-managed-agent",
    "correct-the-record",
    "work-session",
    "maintenance-codebase-metrics",
    "maintenance-protocol-drift",
    "maintenance-ledger-recognize",
    "maintenance-ledger-replay",
];

/// Every authored dispatcher rule, in the shape `GET /api/dispatcher/rules`
/// answers: one JSON object per `[[rule]]` of infra/dispatcher/rules/.
fn shipped_rules() -> Vec<serde_json::Value> {
    let dir = boss_testing::repo_root().join("infra/dispatcher/rules");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("the rules directory reads")
        .map(|e| e.expect("a rules entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    files.sort();
    files
        .iter()
        .flat_map(|path| {
            let text = std::fs::read_to_string(path).expect("a rule file reads");
            let doc: toml::Table = text
                .parse()
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let rules = doc
                .get("rule")
                .and_then(toml::Value::as_array)
                .cloned()
                .unwrap_or_default();
            rules
                .into_iter()
                .map(|r| serde_json::to_value(r).expect("a rule is JSON"))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// A MOVED ROW THE SERVER PROTECTS GOES LIVE AT A SIGNED PUBLISH (review
/// 6254feec of car db099d49, B1). The publish door refuses an unsigned
/// publish over a passkey-protected live row (`publish_passkey`: a
/// presence step, or an edge to a protected kind, closed transitively),
/// but the unattended drift publish's dry run does not judge the passkey:
/// an unheld protected row reads "would publish", the real run leaves a
/// refused draft, and that draft refuses every later check for every
/// kind, while `publish-drift --file-held` files a signing packet only
/// for a HELD kind. So each moved row the server protects carries a file
/// under infra/platform/workflow-holds/, and a moved row it does not
/// protect carries none, so an agent's publish is not held for nothing.
#[test]
fn every_moved_row_the_server_protects_waits_for_its_signed_publish() {
    let workflows =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform workflow bundle parses");
    let rules = shipped_rules();
    let edges = boss_jobs::publish_passkey::edges(&rules, &workflows);
    let protected = boss_jobs::publish_passkey::protected_kinds(&workflows, &edges);
    // Control: a presence row, and one protected only through an edge,
    // so an empty rule read cannot pass this pin by protecting nothing.
    for kind in ["break-glass-enrolment", "workflow-design"] {
        assert!(
            protected.contains_key(kind),
            "{kind} is protected on the shipped rows and rules: {protected:?}"
        );
    }
    let holds = boss_testing::repo_root().join("infra/platform/workflow-holds");
    let failures: Vec<String> = MOVED_BY_SWEEP_1
        .iter()
        .filter_map(|kind| {
            let held = holds.join(format!("{kind}.toml")).is_file();
            match (protected.get(*kind), held) {
                (Some(why), false) => Some(format!(
                    "{kind} is passkey-protected ({why}) and carries no \
                     infra/platform/workflow-holds/{kind}.toml"
                )),
                (None, true) => Some(format!(
                    "{kind} is not passkey-protected; a hold keeps an agent's publish of it waiting for nothing"
                )),
                _ => None,
            }
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// An owner names a station OF THE TREE: an ACTIVE row with that id
/// (tree_rows), the set the parent validation reads. A retired row kept
/// for its history is no owner, and a retired version listed before its
/// active successor does not mask the successor (Codex review of car
/// c5894471, R1).
/// A step's `at` names an ACTIVE row of the tree, the same set an owner
/// resolves in: a retired station is no place to stand, and a retired
/// version listed first does not mask its active successor.
#[test]
fn a_step_at_a_retired_station_is_named_and_a_retired_version_masks_nothing() {
    let rows = stations();
    let workflows: Vec<_> =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform workflow bundle parses")
            .into_iter()
            .filter(|w| w.kind == "gate-run")
            .collect();
    assert_eq!(
        validate_protocol_subtree(&workflows, &rows),
        Vec::<String>::new()
    );
    let gates = id_of(&rows, "gates");
    let retired: Vec<StationSpec> = rows
        .iter()
        .cloned()
        .map(|mut s| {
            if s.name == "gates" {
                s.status = WorkflowStatus::Retired;
            }
            s
        })
        .collect();
    let failures = validate_protocol_subtree(&workflows, &retired);
    assert!(
        !failures.is_empty()
            && failures
                .iter()
                .all(|f| f.contains(&format!("at {gates} is no active station of the tree"))),
        "{failures:?}"
    );
    let mut history = vec![named(&retired, "gates").clone()];
    history.extend(rows.iter().cloned());
    assert_eq!(
        validate_protocol_subtree(&workflows, &history),
        Vec::<String>::new()
    );
}

#[test]
fn a_retired_owner_is_no_owner_and_cannot_mask_its_active_successor() {
    let rows = stations();
    let mut workflows =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform workflow bundle parses");
    workflows.truncate(1);
    let engineering = id_of(&rows, "engineering");
    workflows[0].metadata["owner"] = serde_json::json!(engineering);
    assert_eq!(
        validate_protocol_owners(&workflows, &rows),
        Vec::<String>::new()
    );

    let retired: Vec<StationSpec> = rows
        .iter()
        .cloned()
        .map(|mut s| {
            if s.name == "engineering" {
                s.status = WorkflowStatus::Retired;
            }
            s
        })
        .collect();
    let failures = validate_protocol_owners(&workflows, &retired);
    assert_eq!(
        failures,
        vec![format!(
            "{}: owner {engineering} is no active station of the tree",
            workflows[0].kind
        )],
    );

    let mut history = vec![named(&retired, "engineering").clone()];
    history.extend(rows.iter().cloned());
    assert_eq!(
        validate_protocol_owners(&workflows, &history),
        Vec::<String>::new(),
        "a retired version listed first masks no active successor"
    );
}

#[test]
fn an_owner_that_is_no_standing_station_is_named() {
    let rows = stations();
    let mut workflows =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform workflow bundle parses");
    workflows.truncate(3);
    workflows[0].metadata["owner"] = serde_json::json!("00000000-0000-4000-8000-000000000000");
    workflows[1]
        .metadata
        .as_object_mut()
        .expect("metadata is a table")
        .remove("owner");
    let ad_hoc = rows
        .iter()
        .find(|s| s.mode == Some(boss_jobs::stations::StationMode::AdHoc))
        .and_then(|s| s.id.clone());
    if let Some(id) = &ad_hoc {
        workflows[2].metadata["owner"] = serde_json::json!(id);
    }
    let failures = validate_protocol_owners(&workflows, &rows);
    assert!(
        failures
            .iter()
            .any(|f| f.starts_with(&format!("{}: owner ", workflows[0].kind))
                && f.contains("00000000-0000-4000-8000-000000000000")),
        "{failures:?}"
    );
    assert!(
        failures.iter().any(|f| f
            == &format!(
                "{}: names no owner station (metadata.owner)",
                workflows[1].kind
            )),
        "{failures:?}"
    );
    assert_eq!(
        failures.len(),
        2 + usize::from(ad_hoc.is_some()),
        "{failures:?}"
    );
}

/// The bundle's workflows, as the seed reads them.
fn workflows() -> Vec<boss_jobs::registry::WorkflowSpec> {
    boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
        .expect("the platform workflow bundle parses")
}

fn step_mut<'a>(
    rows: &'a mut [boss_jobs::registry::WorkflowSpec],
    kind: &str,
    title: &str,
) -> &'a mut boss_jobs::registry::StepSpec {
    rows.iter_mut()
        .find(|w| w.kind == kind)
        .and_then(|w| w.steps.iter_mut().find(|s| s.title == title))
        .unwrap_or_else(|| panic!("the bundle declares `{kind}` step `{title}`"))
}

fn set(step: &mut boss_jobs::registry::StepSpec, key: &str, value: &str) {
    if !step.metadata_defaults.is_object() {
        step.metadata_defaults = serde_json::json!({});
    }
    step.metadata_defaults[key] = serde_json::json!(value);
}

/// station-tree.md §1: "A protocol names only stations in its owner's
/// subtree. Work that crosses a boundary is a hand-off, never a
/// reference." The invariant a-protocol-names-only-its-owners-subtree,
/// enforced here on the bundle.
#[test]
fn every_platform_step_stands_in_its_owners_subtree() {
    let rows = stations();
    let flows = workflows();
    let failures = validate_protocol_subtree(&flows, &rows);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // The first station the bundle names: a gate's verdict is recorded
    // at the gates, inside engineering, which owns gate-run.
    let verdict = flows
        .iter()
        .find(|w| w.kind == "gate-run")
        .and_then(|w| w.steps.iter().find(|s| s.title == "record-verdict"))
        .expect("gate-run records a verdict");
    assert_eq!(
        verdict.metadata_defaults.get("at").and_then(|v| v.as_str()),
        Some(id_of(&rows, "gates").as_str())
    );
}

#[test]
fn a_step_outside_its_owners_subtree_or_a_hand_off_to_nothing_is_named() {
    let rows = stations();
    let mut flows = workflows();
    // ship-a-change is engineering's; the estate is operations'.
    set(
        step_mut(&mut flows, "ship-a-change", "scope"),
        "at",
        &id_of(&rows, "estate"),
    );
    set(
        step_mut(&mut flows, "pr-train", "scheduled"),
        "at",
        "00000000-0000-4000-8000-000000000000",
    );
    set(
        step_mut(&mut flows, "incident", "raised"),
        "fulfilled_by",
        "no-such-protocol",
    );
    let both = step_mut(&mut flows, "backlog-item", "triage");
    set(both, "at", &id_of(&rows, "engineering"));
    set(both, "fulfilled_by", "ship-a-change");
    // Inside the owner's subtree and a real hand-off pass.
    set(
        step_mut(&mut flows, "pr-train", "collect"),
        "at",
        &id_of(&rows, "loading-dock"),
    );
    set(
        step_mut(&mut flows, "maintenance-ledger-recognize", "run"),
        "fulfilled_by",
        "ops-request",
    );
    let failures = validate_protocol_subtree(&flows, &rows);
    let named = |needle: &str| failures.iter().any(|f| f.contains(needle));
    assert!(
        named("ship-a-change step `scope`: at") && named("outside"),
        "{failures:?}"
    );
    assert!(
        named(
            "pr-train step `scheduled`: at 00000000-0000-4000-8000-000000000000 is no active station"
        ),
        "{failures:?}"
    );
    assert!(
        named("incident step `raised`: fulfilled_by no-such-protocol is no protocol"),
        "{failures:?}"
    );
    assert!(
        named("backlog-item step `triage`: names both"),
        "{failures:?}"
    );
    assert_eq!(failures.len(), 4, "{failures:?}");
}

/// A PRESENT placement that is no id is named, never read as absent
/// (Codex review of T6 car B, 2026-11-08). gate-run's record-verdict
/// declares `at`; read through the seed loader with that value made a
/// list, a number or a blank string, the loader accepts the row and the
/// subtree check used to see no placement at all, so the bundle
/// invariant passed on a declaration it had dropped. The same holds for
/// `fulfilled_by`, and for both keys at once.
#[test]
fn a_present_placement_that_is_no_id_is_named() {
    let rows = stations();
    let path = Path::new(boss_jobs::registry::platform_bundle_path()).join("gate-run.toml");
    let text = std::fs::read_to_string(&path).expect("gate-run.toml reads");
    let gates = id_of(&rows, "gates");
    let declared = format!("at = \"{gates}\"");
    assert!(
        text.contains(&declared),
        "record-verdict stands at the gates"
    );
    let validate = |replacement: &str| {
        let flows = boss_jobs::seed_loader::parse_workflows(
            &text.replace(&declared, replacement),
            "platform",
            "gate-run.toml",
        )
        .expect("the loader accepts the row; the shape is the subtree check's to name");
        validate_protocol_subtree(&flows, &rows)
    };
    // The control: the shipped declaration passes.
    assert_eq!(validate(&declared), Vec::<String>::new());
    for (replacement, key) in [
        ("at = [\"outside-the-owner-subtree\"]", "at"),
        ("at = 7", "at"),
        ("at = \"  \"", "at"),
        ("fulfilled_by = [\"ops-request\"]", "fulfilled_by"),
        ("fulfilled_by = \"\"", "fulfilled_by"),
    ] {
        let failures = validate(replacement);
        assert_eq!(failures.len(), 1, "{replacement}: {failures:?}");
        assert!(
            failures[0].contains("gate-run step `record-verdict`")
                && failures[0].contains(&format!("{key} must name")),
            "{replacement}: {failures:?}"
        );
    }
    // Both keys, one malformed: still a step that names both.
    let both = validate(&format!("{declared}, fulfilled_by = 7"));
    assert!(
        both.len() == 1 && both[0].contains("names both"),
        "{both:?}"
    );
}

// -- every engineering step names where it runs (sweep 2, c0ae096f) ----------

/// Where a step stands: a station of the tree, by NAME so the ids stay in
/// rows, or the protocol whose packet fulfils it.
#[derive(Debug, Clone, Copy)]
enum Placed {
    At(&'static str),
    By(&'static str),
}

/// Sweep 2 of design c0ae096f car 2 (backlog baac0b65; David's data
/// sequence of 2026-11-12, step 1): every step of engineering's protocols
/// names the station it runs at, so the engineering page's StationLine
/// (design 08d1530e) draws each stop where it stands instead of in an
/// unplaced tray. Read by station NAME, so the ids stay in rows.
///
/// The station each step stands at, and why:
/// - `build` holds every robot slot (build.toml), so the work a robot
///   does stands there: a car scoped and built, a run briefed, building
///   and reporting, a rerail, a native execution observed.
/// - `review` is engineering's review stage: a car's `review` step stays
///   ready while the car is held for its review and while it rides its
///   train, so it stands there. Never at `loading-dock`: a queue is its
///   predicate OR its tree address, so an `at` of the dock would put
///   held and train-borne cars in the queue whose predicate keeps them
///   out; a boardable car stands at the dock through that predicate
///   (review a3a25eb2, B1).
/// - `loading-dock`'s one bay is the train boarding: a train collects
///   and assembles there.
/// - `forge` holds the repository: a train's PR is opened and merged on
///   it; `forge-ci` is its runner, already the queue of a train at `ci`.
/// - `probe-shed` and `landed-review` are the queues of a landed car's
///   two debts, `proven` and `landed-review`.
/// - `design-review` is the queue of a design's open questions, and
///   `design` the stage where decided designs fold into current truth
///   and where protocols are experimented on and reviewed (sweep 3) and
///   designed, approved and published (workflow-design).
/// - A step that WAITS on another packet names it as a hand-off: a car's
///   gate and a run's verdict are a gate-run's, which stands at `gates`.
const ENGINEERING_PLACED: [(&str, &str, Placed); 39] = [
    ("ship-a-change", "scope", Placed::At("build")),
    ("ship-a-change", "build", Placed::At("build")),
    ("ship-a-change", "gate", Placed::By("gate-run")),
    ("ship-a-change", "review", Placed::At("review")),
    ("ship-a-change", "proven", Placed::At("probe-shed")),
    (
        "ship-a-change",
        "landed-review",
        Placed::At("landed-review"),
    ),
    ("gate-run", "record-verdict", Placed::At("gates")),
    ("pr-train", "collect", Placed::At("loading-dock")),
    ("pr-train", "assemble", Placed::At("loading-dock")),
    ("pr-train", "pr", Placed::At("forge")),
    ("pr-train", "ci", Placed::At("forge-ci")),
    ("pr-train", "merged", Placed::At("forge")),
    ("design-doc", "review", Placed::At("design-review")),
    ("design-doc", "fold", Placed::At("architecture")),
    ("agent-run", "briefed", Placed::At("build")),
    ("agent-run", "building", Placed::At("build")),
    ("agent-run", "verdict", Placed::By("gate-run")),
    ("agent-run", "reported", Placed::At("build")),
    ("rerail-a-car", "rerail", Placed::At("build")),
    ("agent-execution", "observing", Placed::At("build")),
    ("design-doc-review", "review", Placed::At("design-review")),
    ("doc-flatten", "survey", Placed::At("architecture")),
    ("doc-flatten", "fold", Placed::At("architecture")),
    ("doc-flatten", "curate", Placed::At("architecture")),
    ("doc-flatten", "verify", Placed::At("architecture")),
    ("doc-flatten", "review", Placed::At("architecture")),
    // Sweep 3 (backlog baac0b65): two of the four rows sweep 1 moved
    // into engineering. `architecture` is the stage of "drafting design docs,
    // workflow design and protocol experiments" (architecture.toml, design
    // c0ae096f §2), so an experiment on a protocol and the weekly retro
    // that proposes protocol changes both stand there.
    ("protocol-experiment", "state", Placed::At("architecture")),
    ("protocol-experiment", "run", Placed::At("architecture")),
    ("protocol-experiment", "measure", Placed::At("architecture")),
    ("protocol-experiment", "decide", Placed::At("architecture")),
    ("protocol-retro", "collect", Placed::At("architecture")),
    ("protocol-retro", "analyze", Placed::At("architecture")),
    ("protocol-retro", "gaps", Placed::At("architecture")),
    ("protocol-retro", "report", Placed::At("architecture")),
    ("protocol-retro", "review", Placed::At("architecture")),
    // The third (backlog baac0b65, 2026-12-13): workflow-design is the
    // "workflow design" those same words name, and architecture.toml's title
    // says the stage decides protocols too, so authoring, validating,
    // approving and publishing a spec all stand at `architecture`. The row is
    // held (infra/platform/workflow-holds/workflow-design.toml): this
    // placement is in the tree now and goes live at the platform owner's
    // signed publish. The fourth, enroll-a-managed-agent, keeps
    // MOVED_IN_BY_SWEEP_1: no stage of engineering is named for enrolling
    // an agent's account.
    ("workflow-design", "author", Placed::At("architecture")),
    ("workflow-design", "validate", Placed::At("architecture")),
    ("workflow-design", "approve", Placed::At("architecture")),
    ("workflow-design", "publish", Placed::At("architecture")),
];

/// The engineering steps that name no station, each with why. A step
/// leaves this list in the car that places it: the pin refuses an entry
/// whose step has since been placed, so the list cannot outlive its
/// reason.
const ENGINEERING_UNPLACED: [(&str, &str, &str); 48] = [
    (
        "make-a-change",
        "enter",
        "a hand-off that names its station in `station`; the change stands there on that station's own frame, so placed as well it would be counted twice",
    ),
    (
        "ship-a-change",
        "line",
        "a hand-off as make-a-change's `enter` is: a marked change stands on the frame of the station it names",
    ),
    ("pr-train", "deployed", PR_TRAIN_PAST_THE_IMAGE),
    ("pr-train", "converged", PR_TRAIN_PAST_THE_IMAGE),
    (
        "browser-renderer-observation",
        "observe",
        "a signed-in person's own browser, which no station of the tree holds",
    ),
    (
        "browser-renderer-observation",
        "qualify",
        "an independent qualification of attended evidence; the review stage queues car reviews, not this",
    ),
    (
        "car-qualification",
        "qualify",
        "a nonauthor's qualification of a landed car, opened and taken by `boss dispatch --qualify`; the review stages queue car reviews and the probe shed's bay is the shed's own, so it waits at neither",
    ),
    ("correct-the-record", "evidence", CORRECTS_ANY_RECORD),
    ("correct-the-record", "review", CORRECTS_ANY_RECORD),
    ("correct-the-record", "applied", CORRECTS_ANY_RECORD),
    ("emergency-merge", "undo-first", RUNS_WHEN_THE_LINE_IS_DOWN),
    (
        "emergency-merge",
        "gate-locally",
        RUNS_WHEN_THE_LINE_IS_DOWN,
    ),
    ("emergency-merge", "approve", RUNS_WHEN_THE_LINE_IS_DOWN),
    ("emergency-merge", "merge", RUNS_WHEN_THE_LINE_IS_DOWN),
    ("emergency-merge", "converged", RUNS_WHEN_THE_LINE_IS_DOWN),
    ("emergency-merge", "retro", RUNS_WHEN_THE_LINE_IS_DOWN),
    ("flight-a-change", "ship", A_FLIGHT_IS_WATCHED_IN_PRODUCTION),
    (
        "flight-a-change",
        "turn-on",
        A_FLIGHT_IS_WATCHED_IN_PRODUCTION,
    ),
    (
        "flight-a-change",
        "observe",
        A_FLIGHT_IS_WATCHED_IN_PRODUCTION,
    ),
    (
        "flight-a-change",
        "widen",
        A_FLIGHT_IS_WATCHED_IN_PRODUCTION,
    ),
    (
        "flight-a-change",
        "extend",
        A_FLIGHT_IS_WATCHED_IN_PRODUCTION,
    ),
    (
        "flight-a-change",
        "reobserve",
        A_FLIGHT_IS_WATCHED_IN_PRODUCTION,
    ),
    ("flight-a-change", "pull", A_FLIGHT_IS_WATCHED_IN_PRODUCTION),
    (
        "flight-a-change",
        "decide",
        A_FLIGHT_IS_WATCHED_IN_PRODUCTION,
    ),
    (
        "flight-a-change",
        "cleanup",
        A_FLIGHT_IS_WATCHED_IN_PRODUCTION,
    ),
    ("page-audit", "measure", A_PAGE_OF_ANY_DEPARTMENT),
    ("page-audit", "file", A_PAGE_OF_ANY_DEPARTMENT),
    ("page-audit", "test", A_PAGE_OF_ANY_DEPARTMENT),
    ("page-audit", "review", A_PAGE_OF_ANY_DEPARTMENT),
    ("page-audit", "revise", A_PAGE_OF_ANY_DEPARTMENT),
    (
        "park-a-job",
        "park",
        "an operation on any packets, which stand wherever they stand",
    ),
    (
        "park-a-job",
        "unblock",
        "an operation on any packets, which stand wherever they stand",
    ),
    ("publish-to-github", "measure", THE_MIRROR_IS_OFF_THE_TREE),
    ("publish-to-github", "review", THE_MIRROR_IS_OFF_THE_TREE),
    ("publish-to-github", "approve", THE_MIRROR_IS_OFF_THE_TREE),
    ("publish-to-github", "open-pr", THE_MIRROR_IS_OFF_THE_TREE),
    (
        "publish-to-github",
        "read-checks",
        THE_MIRROR_IS_OFF_THE_TREE,
    ),
    (
        "publish-to-github",
        "judge-checks",
        THE_MIRROR_IS_OFF_THE_TREE,
    ),
    ("publish-to-github", "merge", THE_MIRROR_IS_OFF_THE_TREE),
    (
        "station-hold",
        "release",
        "a hold names its station per packet (metadata.station), which one row cannot",
    ),
    (
        "work-session",
        "active",
        "an operator's session; a person's seat is no station of the tree yet",
    ),
    ("enroll-a-managed-agent", "scope", MOVED_IN_BY_SWEEP_1),
    ("enroll-a-managed-agent", "enroll", MOVED_IN_BY_SWEEP_1),
    ("enroll-a-managed-agent", "install", MOVED_IN_BY_SWEEP_1),
    ("enroll-a-managed-agent", "verify", MOVED_IN_BY_SWEEP_1),
    (
        "record-an-automation-tier",
        "approve",
        "the platform owner's own passkey on the website (design 308ccde1 Q1); a person's seat is no station of the tree yet",
    ),
    (
        "correct-a-release-reservation",
        "approve",
        "the founder's own passkey on the website (design 2b3a267e Q1); a person's seat is no station of the tree yet",
    ),
    (
        "agent-cli-version-review",
        "compare",
        "a weekly read of the dev pod's installed CLIs against a published release (backlog be33c405); what it files enters at the backlog, and no stage of the line builds or reviews the reading itself",
    ),
];

/// As of 2026-12-13 a train merges first, then deploys and converges at
/// operations' `deploy` and `converge`, outside engineering's subtree, and
/// `converged` already stands at `converge` by its `equipment:` executor.
/// Design d3870570 decided another order: engineering hands over a tested
/// train that has not merged, and operations deploys, converges, probes,
/// then merges on proof. That split makes these steps a hand-off; a
/// `fulfilled_by` here before operations has a protocol for it would take
/// the train off the converge queue.
const PR_TRAIN_PAST_THE_IMAGE: &str = "deploy and converge are operations' stations, outside engineering's subtree (design d3870570 splits pr-train before the merge: operations deploys, converges, probes, then merges on proof; today the merge still comes first)";
const CORRECTS_ANY_RECORD: &str =
    "a correction of any completed step in the record, whose station is the corrected packet's";
const RUNS_WHEN_THE_LINE_IS_DOWN: &str =
    "the lane for when the pipeline's own stations are down, so its steps run outside them";
const A_FLIGHT_IS_WATCHED_IN_PRODUCTION: &str =
    "a flight is watched in production for an audience, and no station of the tree holds flights";
const A_PAGE_OF_ANY_DEPARTMENT: &str =
    "a page of any department's surface, whose station is that department's, read off the packet";
const THE_MIRROR_IS_OFF_THE_TREE: &str =
    "the public GitHub mirror is outside the company, and no station of the tree holds it";
/// Sweep 1 of design c0ae096f (car db099d49, parked beside this one)
/// moves four rows INTO engineering: workflow-design, protocol-experiment,
/// protocol-retro and enroll-a-managed-agent. Their steps were measured by
/// neither sweep, and without an entry here the tree the two cars make
/// together refuses this pin, whichever lands first. An excuse needs only
/// its step to exist, so on a tree without that move these entries are
/// inert; the next engineering sweep places them. The rows that car moves
/// OUT of engineering (correct-the-record and work-session) keep their
/// entries until then for the same reason; the two maintenance rows it
/// moved out left this list when the first operations sweep placed their
/// `run` steps at estate.
const MOVED_IN_BY_SWEEP_1: &str = "moved into engineering by car db099d49 (design c0ae096f sweep 1) after this sweep was measured; the next engineering sweep places it";

#[test]
fn every_engineering_work_step_names_where_it_runs_or_why_not() {
    let rows = stations();
    let engineering = id_of(&rows, "engineering");
    let registry = boss_jobs::step_registry::StepRegistry::v1();
    let flows = workflows();
    let declared = |step: &boss_jobs::registry::StepSpec, key: &str| {
        step.metadata_defaults
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let step_of = |kind: &str, title: &str| {
        flows
            .iter()
            .find(|w| w.kind == kind)
            .and_then(|w| w.steps.iter().find(|s| s.title == title))
            .unwrap_or_else(|| panic!("the bundle declares `{kind}` step `{title}`"))
    };
    let mut failures = Vec::new();
    for (kind, title, placed) in ENGINEERING_PLACED {
        let step = step_of(kind, title);
        let (key, want) = match placed {
            Placed::At(station) => ("at", id_of(&rows, station)),
            Placed::By(protocol) => ("fulfilled_by", protocol.to_string()),
        };
        if declared(step, key).as_deref() != Some(want.as_str()) {
            failures.push(format!(
                "{kind} step `{title}`: {key} should name {placed:?} ({want}), names {:?}",
                declared(step, key)
            ));
        }
    }
    // A marker (a trigger, an outcome) is state the machine reaches on
    // its own, completed the instant it is ready, so it never stands
    // anywhere. Every other step of an engineering protocol is placed,
    // or named unplaced with its reason.
    for w in flows
        .iter()
        .filter(|w| protocol_owner(w) == Some(engineering.as_str()))
    {
        for step in &w.steps {
            if registry.get(&step.kind).is_some_and(|t| t.is_marker()) {
                continue;
            }
            let placed = declared(step, "at").is_some() || declared(step, "fulfilled_by").is_some();
            let excused = ENGINEERING_UNPLACED
                .iter()
                .any(|(k, s, _)| *k == w.kind && *s == step.title);
            match (placed, excused) {
                (false, false) => failures.push(format!(
                    "{} step `{}` names no station and is not named unplaced",
                    w.kind, step.title
                )),
                (true, true) => failures.push(format!(
                    "{} step `{}` is placed; drop it from ENGINEERING_UNPLACED",
                    w.kind, step.title
                )),
                _ => {}
            }
        }
    }
    // Every excused step exists, so a renamed step cannot leave a stale
    // excuse behind.
    for (kind, title, why) in ENGINEERING_UNPLACED {
        assert!(!why.trim().is_empty(), "{kind} `{title}` names its reason");
        step_of(kind, title);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// -- operations' automata stand where they are provisioned (c0ae096f) -------

/// The operations steps an automaton runs whose host station is outside
/// operations' subtree, each with why. An `at` there would be refused by
/// station_tree::validate_protocol_subtree, so placing them is a hand-off
/// or a move of the automation, not a row edit. An entry whose automation
/// has since moved inside is refused, so the list cannot outlive its
/// reason.
const OPERATIONS_AUTOMATA_HOSTED_ELSEWHERE: [(&str, &str, &str); 2] = [
    ("diagnostic-request", "execute", RUN_BY_THE_TRAIN_CONDUCTOR),
    (
        "diagnostic-recovery-assessment",
        "execute",
        RUN_BY_THE_TRAIN_CONDUCTOR,
    ),
];
const RUN_BY_THE_TRAIN_CONDUCTOR: &str = "run by automation:train-conductor, whose host station is engineering's loading-dock, outside operations' subtree";

/// The first operations sweep of design c0ae096f car 2 (backlog baac0b65,
/// T6 station tree). docs/design/station-tree.md §4: "every
/// `maintenance-*` runs at an `ops/<run>` ad hoc station or a seat at
/// estate", and §6 item 4: an automation row names the station it is
/// provisioned in. No ad hoc station resolves yet, so a step of an
/// operations protocol that an automation runs (its `audience` names
/// that automation) stands where the automation stands: its `at` is the
/// automation row's host station. Measured 2026-12-08 on origin/main
/// 598fd6d6: 28 operations chores' `run` steps, every one run by
/// automation:boss-step or automation:dev-scratch-reclaim, both hosted at
/// `estate`, and none placed, so each claim resolved to operations itself
/// through its owner rather than to the station that runs it.
///
/// Read off the two rows and listed nowhere here, so a new chore is held
/// to this the day its row names its automation, and an automation moved
/// to another station takes its steps' `at` with it or this names them.
#[test]
fn every_operations_step_an_automaton_runs_stands_at_its_host_station() {
    use boss_jobs::audience::Audience;
    let rows = stations();
    let operations = id_of(&rows, "operations");
    let inside: BTreeSet<String> = subtree(&rows, &[], &operations)
        .expect("operations is a station of the tree")
        .into_iter()
        .filter_map(|n| n.station.id)
        .collect();
    let automations = boss_jobs::agents::automations::load_automations_dir(Path::new(
        boss_jobs::agents::automations::platform_automations_path(),
    ))
    .expect("the platform automation bundle parses");
    let host_of_automation = |id: &str| {
        automations
            .iter()
            .find(|a| a.id == id)
            .and_then(|a| a.station.clone())
    };
    let flows = workflows();
    let mut failures = Vec::new();
    let mut placed = 0;
    for w in flows
        .iter()
        .filter(|w| protocol_owner(w) == Some(operations.as_str()))
    {
        for step in &w.steps {
            let Some(Audience::Individual(executor)) = &step.audience else {
                continue;
            };
            let Some(host) = host_of_automation(executor) else {
                continue;
            };
            let at = step.metadata_defaults.get("at").and_then(|v| v.as_str());
            let excused = OPERATIONS_AUTOMATA_HOSTED_ELSEWHERE
                .iter()
                .any(|(k, s, _)| *k == w.kind && *s == step.title);
            match (inside.contains(&host), excused) {
                (true, true) => failures.push(format!(
                    "{} step `{}`: {executor} now stands inside operations; drop it from \
                     OPERATIONS_AUTOMATA_HOSTED_ELSEWHERE",
                    w.kind, step.title
                )),
                (true, false) if at == Some(host.as_str()) => placed += 1,
                (true, false) => failures.push(format!(
                    "{} step `{}` is run by {executor}, provisioned at station {host}; its \
                     metadata_defaults.at should name that station, names {at:?}",
                    w.kind, step.title
                )),
                (false, false) => failures.push(format!(
                    "{} step `{}` is run by {executor}, provisioned outside operations' \
                     subtree at {host}, and is not named in \
                     OPERATIONS_AUTOMATA_HOSTED_ELSEWHERE",
                    w.kind, step.title
                )),
                (false, true) => {}
            }
        }
    }
    for (kind, title, why) in OPERATIONS_AUTOMATA_HOSTED_ELSEWHERE {
        assert!(!why.trim().is_empty(), "{kind} `{title}` names its reason");
        assert!(
            flows
                .iter()
                .filter(|w| w.kind == kind)
                .flat_map(|w| &w.steps)
                .any(|s| s.title == title),
            "the bundle declares `{kind}` step `{title}`"
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // Not vacuous: a loader that dropped every audience would pass the
    // loop above with nothing judged.
    assert!(
        placed > 0,
        "no operations step run by an automaton was judged"
    );
}

// -- every operations step names where it runs (c0ae096f) --------------------

/// The operations protocols whose every work step stands at one station,
/// by station NAME so the ids stay in rows. The second operations sweep
/// of design c0ae096f car 2 (backlog baac0b65, T6 station tree): the
/// three protocols that keep a box of the estate by hand stand at
/// `estate`, the station whose row titles it "the hosts, observed and
/// kept". join-a-node and replace-a-disk take a host as their subject
/// (station-tree.md §3: "Operations maintains every box"), and
/// node-maintenance-window takes one node down and brings it back.
/// Measured 2026-12-08 on origin/main 67ab44e2: their 28 work steps, run
/// by a person or an agent, placed none, so a claim on any of them
/// resolved to operations itself through its owner rather than to the
/// station that keeps the hosts.
///
/// The third operations sweep (backlog baac0b65) places the eight rows
/// this list's excuse named "not this sweep's choice", because design
/// 4c92860f has since chosen (2026-12-10, q1-ops-undecided and the
/// maintenance-sweep half of q2-incident-sweep): each observes or acts on
/// the hosts, so each stands at `estate` with the maintenance runs and
/// the three rows above. Measured 2026-12-12 on origin/main 116cefcf:
/// their 33 work steps placed none.
///
/// `incident` stands at `operations` itself (design e7da3143, backlog
/// bced966e, 2026-12-13): an outage can be a host, software or a
/// supplier, so no station under operations holds all of it. That
/// replaces 4c92860f q2's `repair`, which design d3870570 moved under
/// engineering, where an operations step may not stand.
const OPERATIONS_STAND_AT: [(&str, &str); 12] = [
    ("capacity-review", "estate"),
    ("dns-zone-observation", "estate"),
    ("factory-seat-alarm", "estate"),
    ("incident", "operations"),
    ("inspect-a-github-installation", "estate"),
    ("join-a-node", "estate"),
    ("maintenance-sweep", "estate"),
    ("node-maintenance-window", "estate"),
    ("regenerate-deployment", "estate"),
    ("replace-a-disk", "estate"),
    ("roll-the-dev-pod", "estate"),
    ("runtime-roster-capture", "estate"),
];

/// Why an operations protocol's steps name no station yet.
#[derive(Debug, Clone, Copy)]
enum Unplaced {
    /// A held kind (infra/platform/workflow-holds/): its row goes live
    /// only at the platform owner's own publish, so a placement waits
    /// for that publish rather than riding an agent's.
    Held,
    /// The server protects its row (publish_passkey: a presence step, or
    /// an edge to one), so it goes live only at a signed publish.
    /// station-tree.md §2 puts credentials and deposits at `vault`.
    SignedPublish,
}

/// The operations protocols that name no station, each with why. The
/// pin refuses an entry once any of its steps is placed, and an entry
/// whose reason no longer holds (a hold lifted, a protection gone), so
/// the list cannot outlive its reason. Steps an automaton runs are the
/// pin above's, not this list's.
const OPERATIONS_UNPLACED: [(&str, Unplaced); 8] = [
    ("break-glass-enrolment", Unplaced::Held),
    ("ops-request", Unplaced::Held),
    ("rotate-a-credential", Unplaced::Held),
    ("confirm-recovery-sheet-kept", Unplaced::SignedPublish),
    ("prepare-a-deposit-key", Unplaced::SignedPublish),
    (
        "prepare-the-machine-token-deposit-key",
        Unplaced::SignedPublish,
    ),
    ("prepare-the-root-tree-deposit-key", Unplaced::SignedPublish),
    ("reprint-recovery-sheet", Unplaced::SignedPublish),
];

/// The operations sibling of the engineering pin above: every work step
/// of an operations protocol stands at a station, or its protocol is
/// named in OPERATIONS_UNPLACED with why. A marker never stands
/// anywhere, and a step an automaton runs is judged by
/// every_operations_step_an_automaton_runs_stands_at_its_host_station.
#[test]
fn every_operations_work_step_names_where_it_runs_or_why_not() {
    let rows = stations();
    let operations = id_of(&rows, "operations");
    let registry = boss_jobs::step_registry::StepRegistry::v1();
    let flows = workflows();
    let rules = shipped_rules();
    let edges = boss_jobs::publish_passkey::edges(&rules, &flows);
    let protected = boss_jobs::publish_passkey::protected_kinds(&flows, &edges);
    let holds = boss_testing::repo_root().join("infra/platform/workflow-holds");
    let declared = |step: &boss_jobs::registry::StepSpec, key: &str| {
        step.metadata_defaults
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let mut failures = Vec::new();
    let mut placed = 0;
    for w in flows
        .iter()
        .filter(|w| protocol_owner(w) == Some(operations.as_str()))
    {
        let stands_at = OPERATIONS_STAND_AT
            .iter()
            .find(|(k, _)| *k == w.kind)
            .map(|(_, station)| (*station, id_of(&rows, station)));
        let excused = OPERATIONS_UNPLACED.iter().any(|(k, _)| *k == w.kind);
        for step in &w.steps {
            if registry.get(&step.kind).is_some_and(|t| t.is_marker()) {
                continue;
            }
            let run_by_an_automaton = OPERATIONS_AUTOMATA_HOSTED_ELSEWHERE
                .iter()
                .any(|(k, s, _)| *k == w.kind && *s == step.title);
            let at = declared(step, "at");
            let is_placed = at.is_some() || declared(step, "fulfilled_by").is_some();
            match (&stands_at, is_placed) {
                (Some((_, id)), _) if at.as_deref() == Some(id.as_str()) => placed += 1,
                (Some((name, id)), _) => failures.push(format!(
                    "{} step `{}` should stand at {name} ({id}); its metadata_defaults.at \
                     names {at:?}",
                    w.kind, step.title
                )),
                (None, true) if excused => failures.push(format!(
                    "{} step `{}` is placed; drop {} from OPERATIONS_UNPLACED",
                    w.kind, step.title, w.kind
                )),
                (None, true) => {}
                (None, false) if excused || run_by_an_automaton => {}
                (None, false) => failures.push(format!(
                    "{} step `{}` names no station and its protocol is not named in \
                     OPERATIONS_UNPLACED",
                    w.kind, step.title
                )),
            }
        }
    }
    // Every entry names an operations protocol, and its reason still
    // holds, so a lifted hold or a dropped presence step cannot leave a
    // stale excuse behind.
    let owned_by_operations = |kind: &str| {
        flows
            .iter()
            .any(|w| w.kind == kind && protocol_owner(w) == Some(operations.as_str()))
    };
    for (kind, _) in OPERATIONS_STAND_AT {
        assert!(
            owned_by_operations(kind),
            "{kind} is an operations protocol"
        );
    }
    for (kind, why) in OPERATIONS_UNPLACED {
        assert!(
            owned_by_operations(kind),
            "{kind} is an operations protocol"
        );
        let held = holds.join(format!("{kind}.toml")).is_file();
        match why {
            Unplaced::Held if !held => failures.push(format!(
                "{kind} is named Held and carries no infra/platform/workflow-holds/{kind}.toml"
            )),
            Unplaced::SignedPublish if !protected.contains_key(kind) => failures.push(format!(
                "{kind} is named SignedPublish and the server no longer protects its row"
            )),
            _ => {}
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // Not vacuous: a loader that dropped every step would pass the loop
    // above with nothing judged.
    assert!(placed > 0, "no operations step was judged placed");
}

// -- finance's ledger runs stand elsewhere, by decision (e7da3143) -----------

/// The finance steps an automaton runs whose host station is outside
/// finance's subtree, each with why: the finance sibling of
/// OPERATIONS_AUTOMATA_HOSTED_ELSEWHERE. Design e7da3143 (backlog
/// bced966e, 2026-12-13) keeps finance the owner, declares no station on
/// them and records them here. It replaces 4c92860f q3's `fulfilled_by`
/// naming the automaton: that key names a protocol, and
/// station_tree::validate_protocol_subtree refuses anything else.
const FINANCE_AUTOMATA_HOSTED_ELSEWHERE: [(&str, &str, &str); 2] = [
    (
        "maintenance-ledger-recognize",
        "run",
        RUN_BY_THE_ESTATES_STEP_RUNNER,
    ),
    (
        "maintenance-ledger-replay",
        "run",
        RUN_BY_THE_ESTATES_STEP_RUNNER,
    ),
];
const RUN_BY_THE_ESTATES_STEP_RUNNER: &str = "run by automation:boss-step, whose host station is operations' estate, outside finance's subtree; fulfilled_by names a protocol, not an automaton";

/// Where finance's work steps break that record, one line each: a step
/// that names no station and no excuse, and an excuse whose reason is
/// gone (the step is placed, its automaton now stands in finance or no
/// longer runs it, or finance no longer owns it).
fn finance_placement_failures(
    flows: &[boss_jobs::registry::WorkflowSpec],
    rows: &[StationSpec],
    automations: &[boss_jobs::agents::AutomationActor],
) -> Vec<String> {
    use boss_jobs::audience::Audience;
    let finance = id_of(rows, "finance");
    let inside: BTreeSet<String> = subtree(rows, &[], &finance)
        .expect("finance is a station of the tree")
        .into_iter()
        .filter_map(|n| n.station.id)
        .collect();
    let registry = boss_jobs::step_registry::StepRegistry::v1();
    let mut failures = Vec::new();
    let mut excuses_met = BTreeSet::new();
    for w in flows
        .iter()
        .filter(|w| protocol_owner(w) == Some(finance.as_str()))
    {
        for step in &w.steps {
            if registry.get(&step.kind).is_some_and(|t| t.is_marker()) {
                continue;
            }
            let here = format!("{} step `{}`", w.kind, step.title);
            let placed = ["at", "fulfilled_by"]
                .iter()
                .any(|key| step.metadata_defaults.get(key).is_some());
            let hosted_elsewhere = match &step.audience {
                Some(Audience::Individual(executor)) => automations
                    .iter()
                    .find(|a| a.id == *executor)
                    .and_then(|a| a.station.as_ref())
                    .is_some_and(|host| !inside.contains(host)),
                _ => false,
            };
            let excused = FINANCE_AUTOMATA_HOSTED_ELSEWHERE
                .iter()
                .any(|(k, s, _)| *k == w.kind && *s == step.title);
            if excused {
                excuses_met.insert((w.kind.as_str(), step.title.as_str()));
            }
            match (excused, placed) {
                (true, true) => failures.push(format!(
                    "{here} is placed; drop it from FINANCE_AUTOMATA_HOSTED_ELSEWHERE"
                )),
                (true, false) if !hosted_elsewhere => failures.push(format!(
                    "{here} is run by no automaton hosted outside finance; place it and drop \
                     it from FINANCE_AUTOMATA_HOSTED_ELSEWHERE"
                )),
                (false, false) => failures.push(format!(
                    "{here} names no station and is not named in \
                     FINANCE_AUTOMATA_HOSTED_ELSEWHERE"
                )),
                _ => {}
            }
        }
    }
    for (kind, title, why) in FINANCE_AUTOMATA_HOSTED_ELSEWHERE {
        assert!(!why.trim().is_empty(), "{kind} `{title}` names its reason");
        if !excuses_met.contains(&(kind, title)) {
            failures.push(format!(
                "{kind} step `{title}` is no work step finance owns; drop it from \
                 FINANCE_AUTOMATA_HOSTED_ELSEWHERE"
            ));
        }
    }
    failures
}

#[test]
fn every_finance_work_step_names_where_it_runs_or_why_not() {
    let failures = finance_placement_failures(&workflows(), &stations(), &automations());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The record above fails once its reason is gone, each way it can go.
#[test]
fn a_finance_excuse_whose_reason_is_gone_is_named() {
    const KIND: &str = "maintenance-ledger-replay";
    let rows = stations();
    let finance = id_of(&rows, "finance");
    let named = |flows: &[_], automations: &[_], why: &str| {
        let failures = finance_placement_failures(flows, &rows, automations);
        assert!(
            failures.len() == 1 && failures[0].starts_with(&format!("{KIND} step `run` {why}")),
            "{why}: {failures:?}"
        );
    };

    let mut placed = workflows();
    set(step_mut(&mut placed, KIND, "run"), "at", &finance);
    named(&placed, &automations(), "is placed");

    let mut a_persons = workflows();
    step_mut(&mut a_persons, KIND, "run").audience = None;
    named(&a_persons, &automations(), "is run by no automaton");

    let mut moved = workflows();
    let row = moved
        .iter_mut()
        .find(|w| w.kind == KIND)
        .expect("the bundle declares the ledger replay");
    row.metadata["owner"] = serde_json::json!(id_of(&rows, "operations"));
    named(&moved, &automations(), "is no work step finance owns");

    // The automaton provisioned in finance takes both excuses with it.
    let mut hosted = automations();
    hosted
        .iter_mut()
        .find(|a| a.id == "automation:boss-step")
        .expect("the bundle declares boss-step")
        .station = Some(finance.clone());
    let failures = finance_placement_failures(&workflows(), &rows, &hosted);
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert!(
        failures
            .iter()
            .all(|f| f.contains("is run by no automaton hosted outside finance")),
        "{failures:?}"
    );
}

// -- the bundle is one tree --------------------------------------------------

#[test]
fn engineering_admission_only_selects_explicit_arrivals() {
    let rows = stations();
    let admission = named(&rows, "admission");
    assert_eq!(admission.parent, named(&rows, "engineering").id);
    assert_eq!(
        admission.mode,
        Some(boss_jobs::stations::StationMode::Standing)
    );
    assert!(admission.allocation.is_empty());
    assert_eq!(
        address_of(&rows, "admission"),
        Some(format!("/{ROOT}/engineering/admission"))
    );
    assert_eq!(admission.predicate.tags_any, ["station:admission"]);

    let mut item = open_job("backlog-item");
    assert!(!admission.predicate.matches(&item, &[]));
    item.tags.push("station:admission".into());
    assert!(admission.predicate.matches(&item, &[]));
}

/// Design 4c92860f q4 (closed 2026-12-10; backlog baac0b65, T6 station
/// tree): "marshal-a-car at admission (its own station)". A protocol the
/// admission station owns is the frame it admits with (00fa31bf), so
/// every work step of it stands at admission, by `at`, rather than
/// resolving there only through its owner. Read off the owner and
/// listed nowhere, so a second protocol admission comes to own is held
/// to the same the day its row names it. Before this, measured
/// 2026-12-12 on origin/main 3a92123c: marshal-a-car's five work steps
/// placed none, and the live row (version 1) carries no `at`.
#[test]
fn every_work_step_of_an_admission_protocol_stands_at_admission() {
    let rows = stations();
    let admission = id_of(&rows, "admission");
    let registry = boss_jobs::step_registry::StepRegistry::v1();
    let mut failures = Vec::new();
    let mut judged = BTreeSet::new();
    for w in workflows()
        .iter()
        .filter(|w| protocol_owner(w) == Some(admission.as_str()))
    {
        for step in &w.steps {
            if registry.get(&step.kind).is_some_and(|t| t.is_marker()) {
                continue;
            }
            let at = step.metadata_defaults.get("at").and_then(|v| v.as_str());
            if at != Some(admission.as_str()) {
                failures.push(format!(
                    "{} step `{}` should stand at admission ({admission}); its \
                     metadata_defaults.at names {at:?}",
                    w.kind, step.title
                ));
            }
            judged.insert(w.kind.clone());
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // Not vacuous: a loader that dropped the owner or the steps would
    // pass the loop above with nothing judged.
    assert!(
        judged.contains("marshal-a-car"),
        "marshal-a-car's work steps were judged: {judged:?}"
    );
}

#[test]
fn the_platform_stations_make_one_tree_with_every_row_in_it() {
    let rows = stations();
    let failures = validate_station_tree(&rows, &pools());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let outside: Vec<&str> = rows
        .iter()
        .filter(|s| s.id.is_none())
        .map(|s| s.name.as_str())
        .collect();
    assert!(
        outside.is_empty(),
        "platform rows outside the tree: {outside:?}"
    );
    let roots: Vec<&str> = rows
        .iter()
        .filter(|s| s.parent.is_none())
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(roots, vec![ROOT], "the company is the one root");
    for name in ["engineering", "operations", "finance"] {
        assert_eq!(
            address_of(&rows, name),
            Some(format!("/{ROOT}/{name}")),
            "the departments of handoff section 1 stand under the root"
        );
    }
    // Every row reaches the root, so every row has an address.
    for row in &rows {
        assert!(
            address_of(&rows, &row.name).is_some(),
            "`{}` has no address",
            row.name
        );
    }
}

fn automations() -> Vec<boss_jobs::agents::AutomationActor> {
    boss_jobs::agents::automations::load_automations_dir(Path::new(
        boss_jobs::agents::automations::platform_automations_path(),
    ))
    .expect("the automation bundle parses")
}

/// A STATION'S MACHINES ARE READ FROM THE AUTOMATION ROWS (backlog
/// 096a4354, the remainder of 6ecb5480). The automation row names the
/// station it is provisioned in, so the station's machines are the rows
/// that name it, and the fact lives once (CLAUDE.md §9a). Until this car
/// seven station rows also carried a `machines` list, and every list was a
/// partial copy: deploy's named two of the five automations at deploy, and
/// estate's nine of sixteen.
#[test]
fn a_stations_machines_are_the_automation_rows_that_name_it() {
    let rows = stations();
    let automations = automations();
    let nodes = subtree(&rows, &automations, ROOT).expect("the root");
    for node in &nodes {
        let mut want: Vec<&str> = automations
            .iter()
            .filter(|a| a.station.is_some() && a.station == node.station.id)
            .map(|a| a.id.as_str())
            .collect();
        want.sort_unstable();
        assert_eq!(node.machines, want, "{}", node.station.name);
    }
    let machines_of = |name: &str| {
        nodes
            .iter()
            .find(|n| n.station.name == name)
            .unwrap_or_else(|| panic!("`{name}` stands in the tree"))
            .machines
            .clone()
    };
    assert_eq!(machines_of("gates"), ["automation:gate-runner"]);
    assert!(machines_of(ROOT).contains(&"automation:dispatcher".to_string()));
    // Every automation row stands at exactly one station of the tree.
    let placed: usize = nodes.iter().map(|n| n.machines.len()).sum();
    assert_eq!(placed, automations.len());
}

/// The list is gone from the rows, and a row that still declares one is
/// refused at the seed's load, naming the key: the bundle TOML denies an
/// unknown field, so a `machines` list cannot come back as a second copy
/// that nothing reads.
#[test]
fn a_station_row_declaring_machines_is_refused() {
    let dir = bundle_copy("a-station-row-declaring-machines");
    let file = dir.join("gates.toml");
    let text = std::fs::read_to_string(&file).expect("read the row");
    assert!(
        !text.lines().any(|l| l.starts_with("machines")),
        "the bundle's gates row declares no machines"
    );
    std::fs::write(
        &file,
        text.replacen(
            "mode = \"standing\"\n",
            "mode = \"standing\"\nmachines = [\"automation:gate-runner\"]\n",
            1,
        ),
    )
    .expect("write the row");
    let why = load_stations(&dir)
        .expect_err("a machines list is refused")
        .to_string();
    assert!(why.contains("machines"), "{why}");
}

/// Design c4854fd4 (backlog 85cb2103): a card's rail is the line its
/// nearest row up the tree names, so the root and every department under
/// it name one and each station below inherits it by walking parents. The
/// code is a Design token, declared once in the web stylesheet, so this
/// holds the two together (CLAUDE.md §9a): a row naming a code the
/// stylesheet does not declare would draw night ink and say nothing.
///
/// A department is a child of the root WITH a line of its own. Since the
/// executive desk dissolved into the company (design 2910ec3d car 1,
/// backlog 878fd1e7) the root also hosts stations of its own that are no
/// department and draw the company's line (since backlog 5cb56bb3, the
/// person's own station `me`); they are named in
/// [`HOSTED_AT_THE_COMPANY`], so a new department that forgets its line
/// is refused by name rather than read as one of them.
#[test]
fn every_top_level_station_names_a_line_the_stylesheet_declares() {
    let rows = stations();
    let root = id_of(&rows, ROOT);
    let css = std::fs::read_to_string(boss_testing::repo_root().join("apps/web/src/styles.css"))
        .expect("read the web stylesheet");
    let mut lineless: Vec<&str> = rows
        .iter()
        .filter(|s| s.parent.as_deref() == Some(root.as_str()) && s.line.is_none())
        .map(|s| s.name.as_str())
        .collect();
    lineless.sort_unstable();
    assert_eq!(
        lineless, HOSTED_AT_THE_COMPANY,
        "a child of the root names a line unless it is a queue the company hosts itself"
    );
    let top: Vec<&StationSpec> = rows
        .iter()
        .filter(|s| s.parent.is_none() || s.parent.as_deref() == Some(root.as_str()))
        .filter(|s| !HOSTED_AT_THE_COMPANY.contains(&s.name.as_str()))
        .collect();
    assert!(top.len() >= 4, "the root and its departments: {top:?}");
    let failures: Vec<String> = top
        .iter()
        .filter_map(|s| match s.line.as_deref() {
            None => Some(format!("`{}` names no line", s.name)),
            Some(code) if !css.contains(&format!("--map-line-{code}:")) => Some(format!(
                "`{}` names line `{code}`, which apps/web/src/styles.css does not declare",
                s.name
            )),
            Some(_) => None,
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // The lines the design decided from the company frame.
    for (name, line) in [
        // Design 08d1530e Q2 (backlog 950ad972): its own line, at
        // today's IT blue, because IT is retiring (df0ecd8b).
        ("engineering", "engineering"),
        ("operations", "hosting"),
        // Design c0ae096f (backlog 599fec3e): Finance returns on its own line.
        ("finance", "finance"),
    ] {
        assert_eq!(named(&rows, name).line.as_deref(), Some(line), "{name}");
    }
}

/// Backlog e3a927c3 (David 2026-11-19, the Plan artboard of
/// https://claude.ai/artifact/DriP1eEZq8zSxj1oTRuYs8): the company's
/// children and Engineering's stand at fixed places on their parent's
/// floor, in that artboard's own 1440 x 900 units. Engineering's boxes are
/// the artboard's, copied; the prototype's `train` is the forge, where
/// trains run (forge-ci stands in it); `design`, which the artboard does
/// not draw, takes the free bay under build; the company floor, which no
/// artboard draws yet, puts Engineering beside Operations, the station
/// its outbound addresses, with Finance under Operations. Executive is
/// not placed: it retires into the root (backlog 878fd1e7), and the
/// queues it leaves at the root carry no placement, so the view's
/// fallback grid draws them. Every active child of Engineering is
/// placed, and the placements pass the seed's own overlap check.
/// Build and review left Engineering's floor for Development's (design
/// d3870570, backlog b6c74d34), and Development takes the free bay
/// between gates and review's old box, which overlaps neither old box
/// while the seed moves them
/// (`development_publishes_over_the_live_tree_before_the_rows_that_move_into_it`).
#[test]
fn the_company_and_engineering_floors_place_every_child_where_the_plan_does() {
    let rows = stations();
    let expected: [(&str, [u32; 4]); 9] = [
        ("engineering", [120, 120, 600, 420]),
        ("operations", [780, 120, 540, 420]),
        ("finance", [780, 600, 540, 200]),
        ("development", [590, 320, 230, 240]),
        ("gates", [590, 120, 230, 170]),
        ("loading-dock", [880, 360, 140, 140]),
        ("forge", [880, 120, 140, 140]),
        ("probe-shed", [880, 590, 230, 190]),
        ("architecture", [300, 600, 230, 190]),
    ];
    for (name, [x, y, w, h]) in expected {
        assert_eq!(
            named(&rows, name).placement,
            Some(boss_jobs::stations::StationPlacement { x, y, w, h }),
            "{name}"
        );
    }
    let engineering = id_of(&rows, "engineering");
    let unplaced: Vec<&str> = rows
        .iter()
        .filter(|s| s.parent.as_deref() == Some(engineering.as_str()))
        .filter(|s| s.placement.is_none())
        .map(|s| s.name.as_str())
        .collect();
    assert!(
        unplaced.is_empty(),
        "engineering's floor leaves {unplaced:?} unplaced"
    );
    assert_eq!(
        boss_jobs::stations::validate_station_placements(&rows, &rows),
        Vec::new()
    );
    assert!(
        named(&rows, ROOT).placement.is_none(),
        "the root stands on no floor"
    );
}

/// The stations the company station hosts itself, by name, sorted: each
/// is a child of the root and no department, so it declares no line and
/// draws the company's. The person's two queues stood here when the
/// executive desk dissolved (design 2910ec3d car 1, backlog 878fd1e7),
/// until design 01fa5bdf step 3 gave them `me`, the person's own station
/// (backlog 5cb56bb3), which is the one row left here.
const HOSTED_AT_THE_COMPANY: [&str; 1] = ["me"];

/// DESIGN 2910ec3d, car 1 (backlog 878fd1e7; David, 2026-11-10: "the
/// Executive station is actually the same as the Algedonic station in
/// theory"), re-checked against design 01fa5bdf (David, 2026-11-17).
/// The executive desk was allocated nothing and held no executor the root
/// does not, so its row is gone and nothing stands in it. Its rows MOVED,
/// they were not rebuilt: each keeps its stable `id`, and a move is a
/// `parent` edit that gains no capability. The person's queues stood at
/// the company until `me`, the person's own station, existed to take them
/// (design 01fa5bdf step 3, backlog 5cb56bb3); the decided-designs board, the OUT of
/// the Architecture station's page, stands beside `design-review` in
/// engineering's Architecture station, where 01fa5bdf places design.
#[test]
fn the_executive_desk_dissolved_into_the_company_and_its_rows_kept_their_identity() {
    let rows = stations();
    assert!(
        !rows.iter().any(|s| s.name == "executive"),
        "the executive station row is retired"
    );
    // The desk's id, spelled once because it is now history.
    const DESK: &str = "5f922a2a-31f5-4f07-acf1-41dc140687a4";
    let in_desk: Vec<&str> = rows
        .iter()
        .filter(|s| s.parent.as_deref() == Some(DESK) || s.id.as_deref() == Some(DESK))
        .map(|s| s.name.as_str())
        .collect();
    assert!(in_desk.is_empty(), "rows still at the desk: {in_desk:?}");
    for (name, under, id) in [
        (
            "my-watchlist",
            "/me",
            "4feca45a-de46-4649-8569-f5a7262b8017",
        ),
        (
            "q.platform-admin.task",
            "/me",
            "21bf19d3-94dc-4fcc-ac7c-4a19923c726f",
        ),
        (
            "design-decided",
            "/engineering/architecture",
            "ebbae18b-5bee-468e-8be7-53aa54a91e87",
        ),
    ] {
        assert_eq!(
            address_of(&rows, name),
            Some(format!("/{ROOT}{under}/{name}")),
            "`{name}` left the desk for its new parent"
        );
        assert_eq!(
            named(&rows, name).id.as_deref(),
            Some(id),
            "`{name}` kept its id"
        );
        assert_eq!(
            named(&rows, name).mode,
            Some(boss_jobs::stations::StationMode::Standing),
            "`{name}` is still a standing station"
        );
    }
    // Their new parent is the person's own station: one row for every
    // person, at the root, no department (no line of its own) and no
    // capability, so the second move gained no one a claim either.
    let me = named(&rows, "me");
    assert_eq!(address_of(&rows, "me"), Some(format!("/{ROOT}/me")));
    assert_eq!(
        me.id.as_deref(),
        Some("bbfea3e2-d865-42c1-858b-85d45d29f350")
    );
    assert!(me.line.is_none(), "`me` is no department: {me:?}");
    assert!(me.capability.is_none(), "`me` admits no one: {me:?}");
    // No capability gained in the move: the operator's task station still
    // admits exactly the one role, and the two views admit no one by role.
    let task = named(&rows, "q.platform-admin.task")
        .capability
        .as_ref()
        .expect("the operator's task station keeps its capability");
    assert_eq!(task.roles, vec!["platform-admin".to_string()]);
    assert!(task.models.is_empty(), "no model admitted: {task:?}");
    for view in ["my-watchlist", "design-decided"] {
        assert!(
            named(&rows, view).capability.is_none(),
            "`{view}` gained a capability"
        );
    }
    // The automation hosted at the desk is hosted at the company.
    let automations = boss_jobs::agents::automations::load_automations_dir(Path::new(
        boss_jobs::agents::automations::platform_automations_path(),
    ))
    .expect("the platform automation bundle parses");
    let usage = automations
        .iter()
        .find(|a| a.id == "automation:surface-usage")
        .expect("the surface-usage automation row");
    assert_eq!(usage.station, Some(id_of(&rows, ROOT)));
}

/// CLAUDE.md §9a: a node's vCPUs live in the estate declaration and in its
/// host pool's capacity, so the two are held equal, both ways, here.
#[test]
fn every_estate_node_has_its_host_pool_and_no_other() {
    let estate = boss_jobs::estate_seed::load_estate_toml(
        &boss_testing::repo_root().join("infra/estate/estate.toml"),
    )
    .expect("the estate declaration parses");
    let declared: BTreeMap<String, Option<i32>> =
        estate.iter().map(|n| (n.id.clone(), n.cpu)).collect();
    let hosts: BTreeMap<String, String> = pools()
        .into_iter()
        .filter_map(|p| {
            let node = host_of(&p.name)?.to_string();
            let amount = match &p.capacity {
                boss_jobs::pools::PoolCapacity::Configured { amount } => amount.to_string(),
                boss_jobs::pools::PoolCapacity::Unknown {} => "unknown".into(),
            };
            Some((node, amount))
        })
        .collect();
    assert_eq!(
        hosts.keys().collect::<Vec<_>>(),
        declared.keys().collect::<Vec<_>>(),
        "one host pool per estate node, and none for a box the estate does not declare"
    );
    for (node, cpu) in &declared {
        let cpu = cpu.unwrap_or_else(|| panic!("estate node `{node}` declares no cpu"));
        assert_eq!(
            hosts[node],
            cpu.to_string(),
            "host:{node} capacity is its cpu"
        );
    }
    for real in [
        "w-1", "w-2", "w-4", "cp-1", "cp-2", "cp-3", "forge", "boss-gcp",
    ] {
        assert!(hosts.contains_key(real), "the estate's `{real}` has a pool");
    }
}

/// A Kubernetes CPU quantity in millicores: `"4"`, `4`, `250m`, `"2.5"`.
fn cpu_millis(q: &str) -> u64 {
    let q = q.trim().trim_matches('"');
    match q.strip_suffix('m') {
        Some(m) => m
            .parse()
            .unwrap_or_else(|_| panic!("a millicore count: {q}")),
        None => {
            let cores: f64 = q.parse().unwrap_or_else(|_| panic!("a CPU count: {q}"));
            // A quantity in tenths or thousandths, never a fraction of a
            // millicore, so the round is exact.
            (cores * 1000.0).round() as u64
        }
    }
}

/// What engineering FLOATS of a host pool, in millicores: what it holds
/// less what EVERY child of it reserves, read from the books the claim
/// door keeps (`flow_resources::books`). The pins below subtracted the
/// gates' share by name, so when the check lane took 5 of host:w-4 they
/// still counted four worker claims there where the door admits two
/// (review 0079efe1 F4 of car f2fccdee).
fn engineering_floats(rows: &[StationSpec], pool: &str) -> u64 {
    let capacity = pools()
        .into_iter()
        .find(|p| p.name == pool)
        .and_then(|p| match p.capacity {
            boss_jobs::pools::PoolCapacity::Configured { amount } => Some(amount.amount()),
            boss_jobs::pools::PoolCapacity::Unknown {} => None,
        })
        .unwrap_or_else(|| panic!("{pool} has a configured capacity"))
        .expect("a capacity reads as an amount");
    let books = boss_jobs::flow_resources::books(rows, pool, &capacity, &[])
        .unwrap_or_else(|e| panic!("the books of {pool}: {e}"));
    let level = books
        .iter()
        .find(|l| l.station == "engineering")
        .expect("engineering keeps a book");
    cpu_millis(
        &level
            .floating()
            .unwrap_or_else(|e| panic!("{pool}: {e}"))
            .to_string(),
    )
}

/// Every `<kind>: {cpu: <q>, …}` line in `path` that `marker` picks out,
/// in millicores. `expect` is how many the caller knows are there, so a
/// container growing the same shape is a red here rather than a silent
/// wrong read.
fn manifest_cpus(path: &str, kind: &str, marker: &str, expect: usize) -> Vec<u64> {
    let text = std::fs::read_to_string(boss_testing::repo_root().join(path)).expect("read");
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(&format!("{kind}: {{cpu: ")) && l.contains(marker))
        .collect();
    assert_eq!(
        lines.len(),
        expect,
        "{path}: {expect} `{kind}` line(s) with `{marker}`: {lines:?}"
    );
    lines
        .iter()
        .map(|l| {
            let q = l
                .split("cpu: ")
                .nth(1)
                .and_then(|rest| rest.split([',', '}']).next())
                .unwrap_or_else(|| panic!("{path}: a CPU quantity in {l}"));
            cpu_millis(q)
        })
        .collect()
}
/// The vCPU a host's float holds past its whole worker claims, by name.
/// The one-day trial of a fifth place on w-1 (backlog 9dda3cad) makes a
/// claim 2 vCPU where w-4's one place floats 2.5. Lowering w-4's share to
/// match would close that place until David's publish makes claims 2, and
/// again on the way back, so the half stands idle for the trial. The entry
/// goes when the trial ends: a float it no longer describes fails.
const FLOAT_PAST_WHOLE_CLAIMS: [(&str, u64); 1] = [("w-4", 500)];

/// Whether `float` on `node` is a positive whole number of worker claims,
/// with exactly the remainder named above and no other.
fn whole_worker_claims(node: &str, float: u64, worker: u64) -> Result<(), String> {
    let named = FLOAT_PAST_WHOLE_CLAIMS
        .iter()
        .find(|(host, _)| *host == node)
        .map_or(0, |(_, past)| *past);
    if float >= worker && float % worker == named {
        return Ok(());
    }
    Err(format!(
        "engineering floats {float}m of host:{node}: not a positive whole number of {worker}m \
         worker claims and {named}m named in FLOAT_PAST_WHOLE_CLAIMS"
    ))
}

#[test]
fn a_float_past_its_whole_claims_is_named() {
    let ok = |node, float, worker| whole_worker_claims(node, float, worker).is_ok();
    assert!(ok("w-1", 10_000, 2_000), "five claims");
    assert!(ok("w-4", 2_500, 2_000), "one claim and the trial's 500m");
    assert!(!ok("w-1", 10_500, 2_000), "a remainder nobody named");
    assert!(!ok("w-4", 3_000, 2_000), "not the remainder named");
    assert!(!ok("w-4", 500, 2_000), "a remainder and no claim");
    assert!(!ok("w-4", 2_500, 2_500), "the entry outlived the trial");
    assert!(!ok("w-1", 0, 2_000), "no float");
}

/// CLAUDE.md §9a again: the allocations the bundle declares are read off
/// the manifests that decide them, so they are held to those manifests.
///
/// REWRITTEN for backlog 2b7c78f8 (2026-11-21, David: tune resource
/// allocations for throughput). Its first form held the gates to the gate
/// CONTAINER's 4 CPU and Engineering to that plus the dev pod's 16-CPU
/// LIMIT, and both were wrong in the direction that over-admits. The
/// scheduler places a gate POD, whose effective request is the gate's 4
/// plus the postgres native sidecar's 250m beside it (4.25, measured on
/// the live pods 16:52Z); and the dev pod's limit is not what it takes of
/// w-1 — its REQUEST is (4 + 250m + 50m = 4.3), and since isolation the
/// builders run in dev-build workers that are pods of their own, billed
/// 2.5 each at the claim. So the record charged 28 + the dev pod's 4.3
/// against a 32-vCPU box before Longhorn's guaranteed CPU or a DaemonSet,
/// and admitted 3 gates + 6 workers when w-1 places 3 gates + 3.
///
/// Held here, each from the file that decides it:
///   * gates, on each gate host = ceil(that host's bays x the gate pod's
///     effective CPU request) (per host since design f0a10a23 car 5);
///   * Engineering's float (its allocation less what every station under it
///     reserves, `engineering_floats`) is a whole number of worker claims
///     at agent-run's billed vCPU — the number of builders the host's line
///     admits, so a builder the host cannot place waits in that line
///     instead of in the scheduler;
///   * Engineering plus the dev pod's request fits host:w-1's capacity.
///     The rest of the box — Longhorn's guaranteed instance-manager CPU,
///     the DaemonSets, and the playground stack while it stands on w-1 —
///     is named in engineering.toml as read by node-pods, not pinned: no
///     manifest in this tree decides it.
#[test]
fn the_engineering_allocations_are_the_manifests_numbers() {
    let rows = stations();
    let held = |name: &str| -> u64 {
        let n: u64 = named(&rows, name).allocation["host:w-1"]
            .to_string()
            .parse()
            .expect("a whole vCPU count");
        n * 1000
    };
    let gate_pod: u64 = [
        manifest_cpus(
            "infra/gate-runner/gate-runner.yaml",
            "requests",
            "ephemeral-storage",
            1,
        ),
        manifest_cpus(
            "infra/gate-runner/gate-runner.yaml",
            "requests",
            "memory: 3Gi",
            1,
        ),
    ]
    .concat()
    .iter()
    .sum();
    assert_eq!(
        gate_pod, 4250,
        "the gate pod: the gate 4 + the sidecar 250m"
    );
    let dev_pod: u64 = manifest_cpus("infra/cluster/manifests/boss-dev.yaml", "requests", "", 3)
        .iter()
        .sum();
    // A gate bay is a node's (design f0a10a23 D1): each host's share of
    // its node is its OWN bays' gate pods, read off gates.toml's
    // `gate_hosts`, never the station's total — w-4's bay (car 5) draws
    // nothing of w-1. And on every gate host, Engineering's float beside
    // the gates is a whole number of worker claims.
    let held_on = |name: &str, node: &str| -> u64 {
        let n: u64 = named(&rows, name).allocation[format!("host:{node}").as_str()]
            .to_string()
            .parse()
            .expect("a whole vCPU count");
        n * 1000
    };
    let gates_toml: toml::Table = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../infra/platform/stations/gates.toml"),
    )
    .expect("gates.toml reads")
    .parse()
    .expect("gates.toml is TOML");
    let hosts: Vec<(String, u64)> = gates_toml["station"][0]["gate_hosts"]
        .as_array()
        .expect("the gates row declares gate_hosts")
        .iter()
        .map(|h| {
            (
                h["node"].as_str().expect("a node").to_string(),
                u64::try_from(h["bays"].as_integer().expect("bays")).expect("positive"),
            )
        })
        .collect();
    let seats: u64 = hosts.iter().map(|(_, b)| b).sum();
    assert_eq!(
        Some(seats),
        named(&rows, "gates")
            .capacity
            .and_then(|c| u64::try_from(c).ok()),
        "the gates' seats are their hosts' bays"
    );
    let bundle =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform bundle parses");
    let worker = bundle
        .iter()
        .find(|w| w.kind == "agent-run")
        .and_then(|w| w.steps.iter().find(|s| s.title == "building"))
        .and_then(|s| s.resources.as_ref())
        .and_then(|r| r.vcpu.as_ref())
        .map(|q| cpu_millis(&q.to_string()))
        .expect("agent-run's building bills a worker's vCPU");
    for (node, bays) in &hosts {
        assert_eq!(
            held_on("gates", node),
            (bays * gate_pod).div_ceil(1000) * 1000,
            "the gates' share of {node}: {bays} gate pods of {gate_pod}m"
        );
        let float = engineering_floats(&rows, &format!("host:{node}"));
        whole_worker_claims(node, float, worker).unwrap_or_else(|why| panic!("{why}"));
    }
    let box_cpu = pools()
        .into_iter()
        .find(|p| p.name == "host:w-1")
        .and_then(|p| match p.capacity {
            boss_jobs::pools::PoolCapacity::Configured { amount } => {
                Some(cpu_millis(&amount.to_string()))
            }
            boss_jobs::pools::PoolCapacity::Unknown {} => None,
        })
        .expect("host:w-1 has a configured capacity");
    assert!(
        held("engineering") + dev_pod <= box_cpu,
        "engineering's {}m plus the dev pod's {dev_pod}m request is more than w-1's {box_cpu}m: \
         the record admits work the scheduler cannot place",
        held("engineering")
    );
}

/// The one purpose label an estate row's notes name, as the cluster's
/// node label spells it (`boss.dev/purpose=<value>`): the token, never a
/// phrase, so `build` is not read out of a longer word.
fn purpose_in(notes: &str) -> Vec<String> {
    notes
        .split("boss.dev/purpose=")
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                .collect()
        })
        .collect()
}

/// Build nodes engineering does not reserve YET, each with the sequence it
/// waits on. A builder's claim books only a host pool a station of its
/// line reserves, so reserving a build node sends builders there at the
/// next converge, whatever that node's disks hold. w-4 holds a synchronous
/// replica of the system-of-record database on the same client NVMe a
/// builder's test database would write to (review 974824e5 of car
/// ebb82025, 2026-12-04), and David decided at 14:52Z that durable data
/// stays off the build node. So its reservation is the car AFTER
/// infra/cluster/talos/README.md "w-4's default disk becomes a scratch
/// disk" steps 1-5 read clean (the join finished, no durable replica on
/// w-4, its default disk tagged [scratch]). That car removes the entry
/// here; the pin below refuses a reserved node still listed, so the two
/// cannot both stand.
///
/// EMPTY SINCE step 6 (David approved 2026-12-05T21:38Z, cockpit proposal
/// "Double the build and review workers: finish w-4"): engineering
/// reserves host:w-4. The car that does it is HELD at the dock until steps
/// 2-5 read clean, so this list is empty only once it may be.
const BUILD_NODES_AWAITING_SCRATCH: &[(&str, &str)] = &[];

/// The nodes engineering holds a share of for its BUILDERS: every host it
/// reserves, less one it holds only to hand whole to the check lane
/// (design 1d289a57, backlog 58ee2187). Such a host is no build node, and
/// it is admitted on one condition, that no worker can be placed on it:
/// `checks` reserves engineering's whole share, so none of it floats, and
/// neither station borrows more of it. Any other share of a node outside
/// `build` is refused by name.
fn builder_hosts(
    rows: &[StationSpec],
    build: &BTreeSet<String>,
) -> Result<BTreeSet<String>, String> {
    let (engineering, checks) = (named(rows, "engineering"), named(rows, "checks"));
    let millis = |shares: &BTreeMap<String, boss_jobs::resources::Quantity>, pool: &str| {
        shares.get(pool).map(|q| cpu_millis(&q.to_string()))
    };
    let mut out = BTreeSet::new();
    for pool in engineering.allocation.keys() {
        let Some(node) = host_of(pool) else { continue };
        if build.contains(node) {
            out.insert(node.to_string());
            continue;
        }
        let held = millis(&engineering.allocation, pool);
        if checks.parent != engineering.id || millis(&checks.allocation, pool) != held {
            return Err(format!(
                "engineering reserves {held:?}m of {pool}, no build node, and `checks` does not \
                 hold all of it: a worker would be placed there"
            ));
        }
        if [engineering, checks]
            .iter()
            .any(|s| millis(&s.borrow_limit, pool) != Some(0))
        {
            return Err(format!(
                "{pool} is the check lane's alone and may be borrowed"
            ));
        }
    }
    Ok(out)
}

/// The approved move of the check lane to w-2 (b1559f5f: 3 vCPU) passes the
/// pin below with the builders' hosts and floats unchanged, and any share
/// of w-2 a worker could be placed on does not.
#[test]
fn a_utility_node_is_engineerings_only_when_the_check_lane_holds_all_of_it() {
    let build = BTreeSet::from(["w-1".to_string(), "w-4".to_string()]);
    // w-2 with `engineering` holding `held` and `lane` holding `drawn`.
    let placed = |held: i32, lane: &str, drawn: i32, borrow: i32| -> Vec<StationSpec> {
        let mut rows = stations();
        for s in &mut rows {
            // Whatever the shipped rows hold of it, before or after the move.
            s.allocation.remove("host:w-2");
            s.borrow_limit.remove("host:w-2");
            let share = match s.name.as_str() {
                "engineering" => held,
                n if n == lane => drawn,
                _ => continue,
            };
            s.allocation.insert(
                "host:w-2".into(),
                boss_jobs::resources::Quantity::from(share),
            );
            s.borrow_limit.insert(
                "host:w-2".into(),
                boss_jobs::resources::Quantity::from(borrow),
            );
        }
        rows
    };
    let moved = placed(3, "checks", 3, 0);
    assert_eq!(
        validate_station_tree(&moved, &pools()),
        Vec::<String>::new()
    );
    assert_eq!(builder_hosts(&moved, &build), Ok(build.clone()));
    assert_eq!(engineering_floats(&moved, "host:w-2"), 0);
    for refused in [
        placed(3, "checks", 2, 0),
        placed(3, "gates", 3, 0),
        placed(3, "nobody", 0, 0),
        placed(3, "checks", 3, 1),
    ] {
        let why = builder_hosts(&refused, &build).expect_err("a worker could stand on w-2");
        assert!(why.contains("host:w-2"), "{why}");
    }
}

/// EVERY BUILD NODE IS A HOST ENGINEERING RESERVES FOR BUILDERS, AND NO
/// OTHER (backlog a4f981e4), save one that waits, by name, on its scratch
/// sequence (`BUILD_NODES_AWAITING_SCRATCH`). w-4 joined on 2026-12-04 as
/// a second build node beside w-1 (join-a-node 780e99f4; David chose its
/// purpose, boss.dev/purpose=build), and by 14:46Z it had stood Ready for
/// ten hours with no builder on it: a builder's claim places its vCPU only
/// on a host pool a station of its line reserves (`host_candidates` in
/// flow_resources.rs), and its worker is then required onto that node
/// (infra/dev/dev-build.py `run_claimed_node`), so a box engineering does
/// not reserve is a box no builder can book. The estate row is where a
/// worker's purpose is declared, so the two are held equal both ways
/// (CLAUDE.md §9a): every build node is reserved or waits by name, and
/// nothing else is reserved — a host that is not a build node would send
/// builders where no scratch disk was provisioned for them — save one
/// handed whole to the check lane ([`builder_hosts`]). Each share
/// floats a positive whole number of worker claims beyond what the gates
/// hold of it, borrows nothing up the line, and fits its box.
#[test]
fn every_build_node_is_a_host_engineering_reserves_for_builders() {
    let estate = boss_jobs::estate_seed::load_estate_toml(
        &boss_testing::repo_root().join("infra/estate/estate.toml"),
    )
    .expect("the estate declaration parses");
    let build: BTreeSet<String> = estate
        .iter()
        .filter(|n| n.role == "talos-worker")
        .filter(|n| purpose_in(n.notes.as_deref().unwrap_or("")) == ["build"])
        .map(|n| n.id.clone())
        .collect();
    // Control: the reader finds the first build node, and the second the
    // join declared, so an empty read cannot pass the equality below.
    assert!(
        build.contains("w-1") && build.contains("w-4"),
        "the estate declares w-1 and w-4 boss.dev/purpose=build: {build:?}"
    );
    let rows = stations();
    let engineering = named(&rows, "engineering");
    let reserved: BTreeSet<String> = engineering
        .allocation
        .keys()
        .filter_map(|pool| host_of(pool).map(str::to_string))
        .collect();
    let waiting: BTreeSet<String> = BUILD_NODES_AWAITING_SCRATCH
        .iter()
        .map(|(node, _)| node.to_string())
        .collect();
    assert!(
        waiting.is_subset(&build),
        "a node waiting on its scratch sequence is a build node: {waiting:?} of {build:?}"
    );
    assert!(
        reserved.is_disjoint(&waiting),
        "a reserved build node no longer waits: remove it from BUILD_NODES_AWAITING_SCRATCH ({:?})",
        reserved.intersection(&waiting).collect::<Vec<_>>()
    );
    let reserved = builder_hosts(&rows, &build).unwrap_or_else(|why| panic!("{why}"));
    assert_eq!(
        reserved,
        build.difference(&waiting).cloned().collect::<BTreeSet<_>>(),
        "engineering reserves exactly the build nodes' host pools, save those waiting by name"
    );
    // Control: w-1 is reserved, so an empty allocation cannot pass.
    assert!(
        reserved.contains("w-1"),
        "engineering reserves host:w-1: {reserved:?}"
    );
    let bundle =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform bundle parses");
    let worker = bundle
        .iter()
        .find(|w| w.kind == "agent-run")
        .and_then(|w| w.steps.iter().find(|s| s.title == "building"))
        .and_then(|s| s.resources.as_ref())
        .and_then(|r| r.vcpu.as_ref())
        .map(|q| cpu_millis(&q.to_string()))
        .expect("agent-run's building bills a worker's vCPU");
    for node in &reserved {
        let pool = format!("host:{node}");
        let held = cpu_millis(&engineering.allocation[&pool].to_string());
        let float = engineering_floats(&rows, &pool);
        whole_worker_claims(node, float, worker).unwrap_or_else(|why| panic!("{why}"));
        assert_eq!(
            engineering
                .borrow_limit
                .get(&pool)
                .map(|q| cpu_millis(&q.to_string())),
            Some(0),
            "engineering borrows none of the root's remainder of {pool}"
        );
        let box_cpu = pools()
            .into_iter()
            .find(|p| p.name == pool)
            .and_then(|p| match p.capacity {
                boss_jobs::pools::PoolCapacity::Configured { amount } => {
                    Some(cpu_millis(&amount.to_string()))
                }
                boss_jobs::pools::PoolCapacity::Unknown {} => None,
            })
            .unwrap_or_else(|| panic!("{pool} has a configured capacity"));
        assert!(
            held <= box_cpu,
            "engineering's {held}m of {pool} fits the box's {box_cpu}m"
        );
    }
}

/// EVERY WORKER CLAIM ENGINEERING FLOATS HAS A WORKER VOLUME (review
/// 974824e5 of car ebb82025, finding 3). A building claim books a worker's
/// vCPU on a build node, and only then does the worker door count worker
/// volumes against dev-build's WORKER_VOLUME_LIMIT. With two build nodes
/// floating four claims each, a limit of 6 would admit the seventh and
/// eighth builders' claims and then refuse their workers at the door,
/// instead of leaving them in the host pool's line where rank decides.
/// So the limit is at least the claims the floats admit.
#[test]
fn the_worker_volume_limit_admits_every_worker_claim_engineering_floats() {
    let rows = stations();
    let engineering = named(&rows, "engineering");
    let bundle =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform bundle parses");
    let worker = bundle
        .iter()
        .find(|w| w.kind == "agent-run")
        .and_then(|w| w.steps.iter().find(|s| s.title == "building"))
        .and_then(|s| s.resources.as_ref())
        .and_then(|r| r.vcpu.as_ref())
        .map(|q| cpu_millis(&q.to_string()))
        .expect("agent-run's building bills a worker's vCPU");
    let claims: u64 = engineering
        .allocation
        .iter()
        .filter(|(pool, _)| host_of(pool).is_some())
        .map(|(pool, _)| engineering_floats(&rows, pool) / worker)
        .sum();
    // Control: w-1's float alone is four claims, so an empty read fails.
    assert!(claims >= 4, "engineering floats {claims} worker claims");
    let source = std::fs::read_to_string(boss_testing::repo_root().join("infra/dev/dev-build.py"))
        .expect("dev-build.py reads");
    let limit: u64 = source
        .lines()
        .find_map(|l| l.strip_prefix("WORKER_VOLUME_LIMIT = "))
        .and_then(|v| v.trim().parse().ok())
        .expect("dev-build.py declares WORKER_VOLUME_LIMIT as one integer");
    assert!(
        limit >= claims,
        "WORKER_VOLUME_LIMIT {limit} refuses workers for claims the floats admit ({claims})"
    );
}

/// THE BUILD STATION (backlog b5c815e4, design 52613d21 row 1): where a
/// change is built. Measured 2026-11-09 19:22Z, every robots:opus and
/// robots:sol builder claim stood at `a.platform-admin.opus-5-5`, a
/// per-executor address outside the tree, and no station row allocated
/// the robot slots — so nothing could read how many builders the factory
/// seats, or whether they starve. The row stands under engineering and
/// names every robot pool the bundle declares (by NAME). Its queue is the
/// default admission queue, priority then age, over the backlog items
/// waiting at their `build` step.
///
/// SINCE BACKLOG 30c1efe8 a station RESERVES what its allocation names
/// and BORROWS the rest up its line, and a builder's claim is judged
/// here. Build reserves NONE of each robot pool (David sets the numbers
/// later): every robot claim, wherever it stands, borrows its slot from
/// the root, first come first served as before — a reservation here
/// would leave a reviewer's or an analyst's claim the root's unreserved
/// remainder. So build seats the slots it can borrow, the robot pools'
/// own capacities, and the slot counts stay the pool rows' tunables.
///
/// It reserves NONE of a host pool either: its builders' vCPU borrows
/// engineering's floating share of the build node, all of which is the
/// dev pod's (`a_run_floats_in_its_owners_share_of_the_build_node`).
#[test]
fn the_build_station_stands_under_engineering_and_seats_the_robot_slots_it_holds() {
    use boss_jobs::resources::ROBOTS_PREFIX;
    let rows = stations();
    let build = named(&rows, "build");
    // In Engineering's Development since design d3870570 (backlog b6c74d34).
    assert_eq!(
        address_of(&rows, "build"),
        Some(format!("/{ROOT}/engineering/development/build"))
    );
    assert_eq!(build.mode, Some(boss_jobs::stations::StationMode::Standing));
    assert_eq!(build.status, WorkflowStatus::Active);
    let robot_pools: Vec<PoolSpec> = pools()
        .into_iter()
        .filter(|p| p.name.starts_with(ROBOTS_PREFIX))
        .collect();
    let robots: BTreeSet<String> = robot_pools.iter().map(|p| p.name.clone()).collect();
    let held: BTreeSet<String> = build
        .allocation
        .keys()
        .filter(|k| k.starts_with(ROBOTS_PREFIX))
        .cloned()
        .collect();
    assert_eq!(held, robots, "build names every robot pool");
    for pool in &robots {
        assert_eq!(
            build.allocation[pool].to_string(),
            "0",
            "build reserves none of {pool}: its robots borrow from the root, first come \
             first served"
        );
    }
    let slots: u64 = robot_pools
        .iter()
        .map(|p| match &p.capacity {
            boss_jobs::pools::PoolCapacity::Configured { amount } => amount
                .to_string()
                .parse::<u64>()
                .expect("a whole slot count"),
            boss_jobs::pools::PoolCapacity::Unknown {} => panic!("{} declares its slots", p.name),
        })
        .sum();
    let seats = u64::try_from(build.capacity.expect("build declares its seats")).expect("positive");
    assert_eq!(seats, slots, "build seats the robot slots it can borrow");
    let hosts: Vec<&String> = build
        .allocation
        .keys()
        .filter(|pool| host_of(pool).is_some())
        .collect();
    assert!(
        hosts.is_empty(),
        "build reserves {hosts:?}, which engineering floats for every builder's claim"
    );
    assert_eq!(
        build.discipline,
        vec![
            boss_jobs::DisciplineKey::Priority,
            boss_jobs::DisciplineKey::Age
        ],
        "the default admission queue"
    );
    assert_eq!(build.predicate.kind.as_deref(), Some("backlog-item"));
    let step = build.predicate.step.as_ref().expect("a step clause");
    assert_eq!(step.slug.as_deref(), Some("build"));
    let workflows =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform workflow bundle parses");
    let item = workflows
        .iter()
        .find(|w| w.kind == "backlog-item")
        .expect("the bundle declares backlog-item");
    assert!(
        item.steps.iter().any(|s| s.title == "build"),
        "the queue names a step backlog-item declares"
    );
}

/// The rows design d3870570 moves into Development, each by its `parent`
/// alone: its name and its `id` stay, so every step addressed to it by id
/// (`at`), every seat naming it, and every read by name
/// (`/api/stations/<name>/queue`, the load, orient's FEED lines, the
/// `dispatch --station` door) still finds it.
const IN_DEVELOPMENT: [&str; 3] = ["build", "repair", "review"];

/// DESIGN d3870570 E2 (David, 2026-12-03; backlog b6c74d34, finished
/// first by his decision of 2026-12-09 18:49Z). Engineering's stations
/// are drawn by where work happens, and Development is where code changes
/// in a workspace: build and repair alike, its capacity the builder slots,
/// with review a ZONE inside it ("let's start with Review as a Zone in
/// Development"). Review's own protocol, its verdict-and-findings
/// contract, is 9555b9cf's; this pin holds only where the rows stand.
#[test]
fn development_is_where_code_changes_and_holds_build_repair_and_its_review_zone() {
    let rows = stations();
    let development = named(&rows, "development");
    assert_eq!(
        address_of(&rows, "development"),
        Some(format!("/{ROOT}/engineering/development"))
    );
    assert_eq!(
        development.mode,
        Some(boss_jobs::stations::StationMode::Standing)
    );
    assert_eq!(development.status, WorkflowStatus::Active);
    for name in IN_DEVELOPMENT {
        assert_eq!(
            address_of(&rows, name),
            Some(format!("/{ROOT}/engineering/development/{name}")),
            "design d3870570 places `{name}` in Development"
        );
    }
    assert_eq!(
        address_of(&rows, "landed-review"),
        Some(format!(
            "/{ROOT}/engineering/development/review/landed-review"
        )),
        "the landed-review queue stays in the review zone"
    );
    // Its capacity is the builder slots: build's seats, which
    // `the_build_station_stands_under_engineering_and_seats_the_robot_slots_it_holds`
    // holds to the robot pools' own capacities. Read from rows, never a
    // number of this pin's own.
    assert_eq!(
        development.capacity,
        named(&rows, "build").capacity,
        "Development's capacity is the builder slots build seats"
    );
    // It holds what build holds from it, the robot pools at zero, and no
    // host: a builder's vCPU still floats in Engineering
    // (`a_run_floats_in_its_owners_share_of_the_build_node`).
    assert_eq!(
        development.allocation.keys().collect::<Vec<_>>(),
        named(&rows, "build").allocation.keys().collect::<Vec<_>>(),
        "Development holds every pool build holds from it"
    );
    assert!(
        development.borrow_limit.is_empty(),
        "Development limits no borrowing: build's claims rise through it to Engineering"
    );
    // A builder's claim stands at build by the id agent-run's building
    // step names, and its line now rises through Development.
    let workflows =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform workflow bundle parses");
    let building = workflows
        .iter()
        .find(|w| w.kind == "agent-run")
        .and_then(|w| w.steps.iter().find(|s| s.title == "building"))
        .expect("agent-run has its building step");
    let at = building
        .metadata_defaults
        .get(boss_jobs::station_tree::AT_KEY)
        .and_then(|v| v.as_str())
        .expect("the building step names its station");
    let line: Vec<&str> = boss_jobs::station_tree::line_of(&rows, Some(at))
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(line, ["build", "development", "engineering", ROOT]);
    // Development's own floor places every station in it.
    let id = id_of(&rows, "development");
    let unplaced: Vec<&str> = rows
        .iter()
        .filter(|s| s.parent.as_deref() == Some(id.as_str()))
        .filter(|s| s.placement.is_none())
        .map(|s| s.name.as_str())
        .collect();
    assert!(
        unplaced.is_empty(),
        "development's floor leaves {unplaced:?} unplaced"
    );
}

/// THE LIVE UPGRADE THIS CAR SHIPS (backlog b6c74d34): the live tree has
/// build and review under Engineering at their recorded placements and
/// repair under Operations, and no Development. The seed writes
/// Development first and then each move, and no write between leaves the
/// tree broken or a box overlapping a sibling's, so no packet addressed
/// to build or review is left at a row the tree does not hold.
#[tokio::test]
async fn development_publishes_over_the_live_tree_before_the_rows_that_move_into_it() {
    let shipped = stations();
    let pools = pools();
    let engineering = id_of(&shipped, "engineering");
    let operations = id_of(&shipped, "operations");
    // The rows as they stand live before this car: build v7 and review v3
    // on Engineering's floor, where David's Plan artboard drew them
    // (backlog e3a927c3), and repair v7 under Operations, unplaced.
    let was = |name: &str| -> (String, Option<boss_jobs::stations::StationPlacement>) {
        match name {
            "build" => (
                engineering.clone(),
                Some(boss_jobs::stations::StationPlacement {
                    x: 300,
                    y: 270,
                    w: 230,
                    h: 300,
                }),
            ),
            "review" => (
                engineering.clone(),
                Some(boss_jobs::stations::StationPlacement {
                    x: 590,
                    y: 590,
                    w: 230,
                    h: 190,
                }),
            ),
            _ => (operations.clone(), None),
        }
    };
    let before: Vec<StationSpec> = shipped
        .iter()
        .filter(|s| s.name != "development")
        .cloned()
        .map(|mut s| {
            if IN_DEVELOPMENT.contains(&s.name.as_str()) {
                let (parent, placement) = was(&s.name);
                s.version -= 1;
                s.parent = Some(parent);
                s.placement = placement;
            }
            s
        })
        .collect();
    assert_eq!(validate_station_tree(&before, &pools), Vec::<String>::new());
    assert_eq!(
        boss_jobs::stations::validate_station_placements(&before, &before),
        Vec::new()
    );

    let snapshots = snapshots_seeding(&before, &shipped).await;
    let order: Vec<&str> = snapshots.iter().map(|(w, _)| w.as_str()).collect();
    assert_eq!(
        order.first().and_then(|w| w.split(' ').next()),
        Some("development"),
        "Development is written before anything moves into it: {order:?}"
    );
    assert_eq!(order.len(), 1 + IN_DEVELOPMENT.len(), "{order:?}");
    assert_every_snapshot_is_a_tree(&snapshots, &pools);
    for (written, live) in &snapshots {
        assert_eq!(
            boss_jobs::stations::validate_station_placements(live, live),
            Vec::new(),
            "the floors just after the seed wrote {written}"
        );
    }
}

/// DESIGN c0ae096f, car 1 (backlog 599fec3e; David, 2026-11-10). Finance
/// returns as a department — a direct child of the root — because the
/// company now holds real sponsorship money and BOSS tracks its budget.
/// Engineering gains its design and review stages, and Operations its
/// maintenance stage, as stations INSIDE them rather than sibling
/// departments, and the two queues of those stages leave executive for
/// them: design-review for engineering/architecture, landed-review (which agents
/// now pay) for engineering/review.
///
/// Read by ADDRESS, the chain of names derived from the rows' `parent`
/// ids, so no id is spelled here. That every row's parent names a station
/// row of the bundle is the tree's own rule, judged on the whole bundle by
/// `the_platform_stations_make_one_tree_with_every_row_in_it` above
/// (validate_station_tree: "names parent …, which no active tree row
/// declares as its id") and by the platform seed before it publishes.
#[test]
fn finance_is_a_department_and_the_stage_stations_stand_in_their_departments() {
    let rows = stations();
    for (name, under) in [
        ("finance", ""),
        ("architecture", "/engineering"),
        // Review became Development's zone (design d3870570, backlog
        // b6c74d34), landed-review's queue with it.
        ("review", "/engineering/development"),
        ("maintenance", "/operations"),
        ("design-review", "/engineering/architecture"),
        ("landed-review", "/engineering/development/review"),
    ] {
        assert_eq!(
            address_of(&rows, name),
            Some(format!("/{ROOT}{under}/{name}")),
            "design c0ae096f places `{name}`"
        );
        assert_eq!(
            named(&rows, name).mode,
            Some(boss_jobs::stations::StationMode::Standing),
            "`{name}` is a standing station"
        );
    }
}

#[test]
fn the_tree_pools_carry_their_shape_and_the_roster_its_class() {
    let pools = pools();
    let shape = |name: &str| {
        pools
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("the bundle declares `{name}`"))
            .shape
    };
    use boss_jobs::pools::PoolShape;
    assert_eq!(shape("host:w-1"), Some(PoolShape::Capacity));
    assert_eq!(shape("budget:robots"), Some(PoolShape::Rate));
    let people = pools
        .iter()
        .find(|p| p.name == "people:platform-admin")
        .expect("the roster pool");
    let roster = people
        .roster
        .as_ref()
        .expect("its capacity is a roster read");
    assert_eq!(
        roster.eligibility[0].codes,
        vec!["platform-admin".to_string()]
    );
    assert_eq!(people.capacity, boss_jobs::pools::PoolCapacity::Unknown {});
}

/// The robot pools follow the tree (backlog 84f570a1; station-tree.md §3,
/// "`model-slot:<class>` until T5 renames it"): one `robots:<model>` row
/// per model family the agents registry's robots declare — `opus` for
/// agent-claude and agent-claude-b, `sol` for agent-codex, read live on
/// 2026-11-07 — and no `model-slot:` row is declared any longer. The
/// <model> is the family a run's model id belongs to, the token an agent
/// row's `model_class` already holds, so the rename keys nothing new.
#[test]
fn the_robot_pools_are_robots_by_model_and_no_model_slot_row_is_declared() {
    use boss_jobs::pools::{PoolKind, PoolShape};
    let pools = pools();
    let robots: BTreeSet<&str> = pools
        .iter()
        .filter_map(|p| p.name.strip_prefix(boss_jobs::resources::ROBOTS_PREFIX))
        .collect();
    assert_eq!(robots, BTreeSet::from(["opus", "sol"]));
    for model in robots {
        let pool = pools
            .iter()
            .find(|p| p.name == boss_jobs::resources::robot_pool(model))
            .expect("the robot pool");
        // A claim reserves concurrency 1 of it (resources.rs `pools`).
        assert_eq!(
            (pool.kind, pool.shape, pool.unit.as_str()),
            (PoolKind::Flow, Some(PoolShape::Capacity), "slot"),
            "{}",
            pool.name
        );
    }
    let left: Vec<&str> = pools
        .iter()
        .map(|p| p.name.as_str())
        .filter(|n| n.starts_with("model-slot:"))
        .collect();
    assert!(left.is_empty(), "model-slot rows still declared: {left:?}");
}

/// Every pool row says where its capacity number comes from (T5; the
/// station-tree.md §3 table's last column), so the console can show the
/// source beside the number — and beside an `unknown`, the state most
/// rows are in and the one that most needs its reason said.
#[test]
fn every_pool_row_says_where_its_capacity_comes_from() {
    let silent: Vec<String> = pools()
        .into_iter()
        .filter(|p| {
            p.capacity_from
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        })
        .map(|p| p.name)
        .collect();
    assert!(
        silent.is_empty(),
        "pool rows with no capacity_from: {silent:?}"
    );
}

// -- acceptance 1: reorganizing is row edits alone ---------------------------

/// The bundle's files, copied into a scratch directory of this test's own,
/// so a test can edit rows as an operator would.
fn bundle_copy(label: &str) -> PathBuf {
    let dir = boss_testing::scratch_dir(label);
    for entry in std::fs::read_dir(platform_stations_path()).expect("read the bundle") {
        let path = entry.expect("an entry").path();
        if path.extension().is_some_and(|e| e == "toml") {
            std::fs::copy(&path, dir.join(path.file_name().expect("a name"))).expect("copy");
        }
    }
    dir
}

/// One row edit: the file's `parent = ...` line set to `parent`, and its
/// `version = N` line to `version`.
fn edit_row(dir: &Path, name: &str, parent: &str, version: i32) {
    let file = dir.join(format!("{name}.toml"));
    let text = std::fs::read_to_string(&file).expect("read the row");
    let edited: Vec<String> = text
        .lines()
        .map(|line| {
            if line.starts_with("parent = ") {
                format!("parent = \"{parent}\"")
            } else if line.starts_with("version = ") {
                format!("version = {version}")
            } else {
                line.to_string()
            }
        })
        .collect();
    std::fs::write(&file, edited.join("\n") + "\n").expect("write the row");
}

fn version_of(rows: &[StationSpec], name: &str) -> i32 {
    named(rows, name).version
}

/// A Documentation department, as the prototype's first seed had it.
fn documentation_row(root_id: &str) -> String {
    format!(
        "[[station]]\nname = \"documentation\"\nversion = 1\nstatus = \"active\"\n\
         title = \"Documentation\"\nkind = \"group\"\n\
         id = \"0d0c0d0c-0000-4000-8000-00000000d0c5\"\nparent = \"{root_id}\"\n\
         mode = \"standing\"\n\n[station.predicate]\ntags_any = [\"station:documentation\"]\n"
    )
}

const OPERATIONS_ROWS: [&str; 4] = ["operations", "estate", "vault", "edge"];
/// The paper's back half of pr-train as it still stands in Operations.
/// Its third row, repair, left Operations for Engineering's Development
/// (design d3870570, backlog b6c74d34), so it is no longer the paper's to
/// move and stays where the shipped tree has it on both sides.
const BACK_HALF: [&str; 2] = ["converge", "deploy"];

fn addresses(rows: &[StationSpec]) -> BTreeMap<String, String> {
    rows.iter()
        .filter_map(|s| Some((s.name.clone(), address_of(rows, &s.name)?)))
        .collect()
}

/// Handoff §10, the test it sets itself: "the reorganization done on paper
/// today (drop Documentation, add Operations, move the back half of
/// pr-train) is one station row deleted, four added, three `parent` edits
/// ... If any of that needs a code change, that is the defect to hunt."
/// The station half of it, as edits to the bundle's rows and nothing else,
/// published through the seed and judged by the tree's rules on both
/// sides. (The protocol half is T6's, baac0b65: each workflow names its
/// owner station by id, pinned by
/// `every_platform_protocol_names_a_standing_owner_station`; the
/// `fulfilled_by` hand-off lands with step station specs.)
#[tokio::test]
async fn the_paper_reorganization_is_row_edits_alone() {
    let shipped = stations();
    let pools = pools();
    let root = id_of(&shipped, ROOT);
    let engineering = id_of(&shipped, "engineering");
    let operations = id_of(&shipped, "operations");

    // BEFORE: Documentation stands under the company, there is no
    // Operations, and the back half of pr-train is Engineering's.
    let dir = bundle_copy("paper-reorganization");
    // Operations and every row standing in it but the back half, READ OFF
    // the shipped tree: the paper's four (OPERATIONS_ROWS) plus any station
    // added under operations since, which the paper adds with them. A
    // listed copy broke the day `maintenance` joined operations (design
    // c0ae096f, backlog 599fec3e).
    let under = format!("/{ROOT}/operations");
    let operations_rows: Vec<String> = shipped
        .iter()
        .filter(|s| !BACK_HALF.contains(&s.name.as_str()))
        .filter(|s| {
            address_of(&shipped, &s.name)
                .is_some_and(|a| a == under || a.starts_with(&format!("{under}/")))
        })
        .map(|s| s.name.clone())
        .collect();
    for name in OPERATIONS_ROWS {
        assert!(
            operations_rows.iter().any(|r| r == name),
            "the paper adds `{name}`: {operations_rows:?}"
        );
    }
    let kept: BTreeMap<String, String> = operations_rows
        .iter()
        .map(|name| {
            let file = dir.join(format!("{name}.toml"));
            let text = std::fs::read_to_string(&file).expect("read");
            std::fs::remove_file(&file).expect("remove");
            (name.to_string(), text)
        })
        .collect();
    std::fs::write(dir.join("documentation.toml"), documentation_row(&root)).expect("write");
    for name in BACK_HALF {
        edit_row(&dir, name, &engineering, version_of(&shipped, name));
    }
    let before = load_stations(&dir).expect("the paper's before parses");
    assert_eq!(validate_station_tree(&before, &pools), Vec::<String>::new());
    assert_eq!(
        address_of(&before, "deploy"),
        Some(format!("/{ROOT}/engineering/deploy"))
    );
    assert_eq!(
        address_of(&before, "documentation"),
        Some(format!("/{ROOT}/documentation"))
    );

    let registry = stations_with_the_workflow_bundle().await;
    seed_stations(&registry, &before, &pools, &actor(), at(0), false)
        .await
        .expect("the before tree publishes");

    // THE REORGANIZATION, as row edits: one deleted, four added, three
    // parents (each its version bump, the bundle's edit path).
    std::fs::remove_file(dir.join("documentation.toml")).expect("delete one row");
    for (name, text) in &kept {
        std::fs::write(dir.join(format!("{name}.toml")), text).expect("add a row");
    }
    for name in BACK_HALF {
        edit_row(&dir, name, &operations, version_of(&shipped, name) + 1);
    }
    let after = load_stations(&dir).expect("the paper's after parses");
    assert_eq!(validate_station_tree(&after, &pools), Vec::<String>::new());
    // The edited bundle is the shipped tree, address for address.
    assert_eq!(addresses(&after), addresses(&shipped));

    // Published through the seed; the deleted row is retired by the live
    // verb, as a removed bundle row is. The live tree is the after tree.
    let report = seed_stations(&registry, &after, &pools, &actor(), at(60), false)
        .await
        .expect("the reorganization publishes");
    assert!(!report.to_string().is_empty());
    registry
        .retire("documentation", &actor(), at(61))
        .await
        .expect("retire the deleted row");
    let live = registry.list_active().await.expect("the live registry");
    assert_eq!(validate_station_tree(&live, &pools), Vec::<String>::new());
    assert_eq!(addresses(&live), addresses(&shipped));
    for name in BACK_HALF {
        assert_eq!(
            address_of(&live, name),
            Some(format!("/{ROOT}/operations/{name}")),
            "the back half of pr-train moved by its parent alone"
        );
    }
    assert!(live.iter().all(|s| s.name != "documentation"));
}

/// Re-parenting one station is ONE field (and the version bump every
/// bundle edit carries); the address beneath follows, nothing else moves.
/// Moving a station that holds an allocation without moving what its new
/// parent holds is refused, naming the constraint.
#[tokio::test]
async fn re_parenting_a_station_is_one_field() {
    let shipped = stations();
    let pools = pools();
    let operations = id_of(&shipped, "operations");
    let registry = stations_with_the_workflow_bundle().await;
    seed_stations(&registry, &shipped, &pools, &actor(), at(0), false)
        .await
        .expect("the shipped tree publishes");

    let dir = bundle_copy("re-parent-one-station");
    let file = dir.join("probe-shed.toml");
    let text_before = std::fs::read_to_string(&file).expect("read");
    edit_row(
        &dir,
        "probe-shed",
        &operations,
        version_of(&shipped, "probe-shed") + 1,
    );
    let text_after = std::fs::read_to_string(&file).expect("read");
    let changed: Vec<(&str, &str)> = text_before
        .lines()
        .zip(text_after.lines())
        .filter(|(a, b)| a != b)
        .collect();
    assert_eq!(
        changed.len(),
        2,
        "the parent and the version, nothing else: {changed:?}"
    );

    let edited = load_stations(&dir).expect("parses");
    assert_eq!(validate_station_tree(&edited, &pools), Vec::<String>::new());
    seed_stations(&registry, &edited, &pools, &actor(), at(60), false)
        .await
        .expect("the re-parent publishes");
    let live = registry.list_active().await.expect("live");
    assert_eq!(
        address_of(&live, "probe-shed"),
        Some(format!("/{ROOT}/operations/probe-shed"))
    );
    let moved: Vec<&str> = live
        .iter()
        .filter(|s| s.version != version_of(&shipped, &s.name))
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(moved, vec!["probe-shed"], "one row changed");
    assert_eq!(
        named(&live, "probe-shed").id,
        named(&shipped, "probe-shed").id,
        "the id is stable"
    );

    // The gates hold 12 vCPU of host:w-1 from Engineering; Operations holds
    // none, so moving them there alone is refused by the allocation rule.
    edit_row(
        &dir,
        "gates",
        &operations,
        version_of(&shipped, "gates") + 1,
    );
    let refused = validate_station_tree(&load_stations(&dir).expect("parses"), &pools);
    assert!(
        refused
            .iter()
            .any(|r| r.contains("`operations`") && r.contains("`host:w-1`")),
        "{refused:?}"
    );
}

// -- every snapshot between two bundles is a tree (backlog 713cf842) ---------

/// The live registry after each row the seed wrote while publishing `after`
/// over a registry holding `before`, in write order, labelled by the row.
/// The seed publishes one row per transaction and a claim reads whatever
/// is active between them, so each of these is a tree some reader saw
/// (review 6030e188 B1: Estate v3 written before Operations v4 left Estate
/// holding 9 of host:w-1 under a parent holding none, and the books refuse
/// every host:w-1 claim while that stands).
async fn snapshots_seeding(
    before: &[StationSpec],
    after: &[StationSpec],
) -> Vec<(String, Vec<StationSpec>)> {
    let registry = stations_with_the_workflow_bundle().await;
    seed_stations(&registry, before, &pools(), &actor(), at(0), false)
        .await
        .expect("the before bundle publishes");
    let mut live = registry.list_active().await.expect("the live registry");
    let written = registry.recorded_events().len();
    seed_stations(&registry, after, &pools(), &actor(), at(60), false)
        .await
        .expect("the after bundle publishes");
    registry.recorded_events()[written..]
        .iter()
        .filter(|e| e.kind == boss_jobs::events::STATION_PUBLISHED)
        .map(|e| {
            let name = e.payload["name"].as_str().expect("a published row's name");
            let version = e.payload["version"].as_i64().expect("its version");
            let row = after
                .iter()
                .find(|s| s.name == name && i64::from(s.version) == version)
                .expect("the seed writes only declared rows")
                .clone();
            live.retain(|s| s.name != name);
            live.push(row);
            (format!("{name} v{version}"), live.clone())
        })
        .collect()
}

/// `rows` with `name` one version back and holding nothing — the row as
/// it stood before it took an allocation.
fn holding_nothing(rows: &[StationSpec], name: &str, version: i32) -> Vec<StationSpec> {
    rows.iter()
        .cloned()
        .map(|mut s| {
            if s.name == name {
                s.version = version;
                s.allocation.clear();
            }
            s
        })
        .collect()
}

fn assert_every_snapshot_is_a_tree(snapshots: &[(String, Vec<StationSpec>)], pools: &[PoolSpec]) {
    assert!(!snapshots.is_empty(), "the seed wrote no row");
    for (written, live) in snapshots {
        assert_eq!(
            validate_station_tree(live, pools),
            Vec::<String>::new(),
            "the live tree just after the seed wrote {written}"
        );
    }
}

/// THE LIVE UPGRADE THIS CAR SHIPS: Operations and Estate hold nothing (as
/// served, v3 and v2) and the bundle gives both host:w-1 together. The
/// parent takes the allocation before the child that draws on it, so no
/// reader ever sees Estate holding from an Operations that holds none —
/// and a seed stopped between the two leaves a tree, not a refusal.
#[tokio::test]
async fn a_new_reservation_publishes_the_parent_before_the_child_that_holds_from_it() {
    let shipped = stations();
    let pools = pools();
    assert!(
        !named(&shipped, "estate").allocation.is_empty(),
        "the shipped Estate row holds what it reserves"
    );
    let before = holding_nothing(&shipped, "estate", version_of(&shipped, "estate") - 1);
    let before = holding_nothing(
        &before,
        "operations",
        version_of(&shipped, "operations") - 1,
    );
    assert_eq!(validate_station_tree(&before, &pools), Vec::<String>::new());

    let snapshots = snapshots_seeding(&before, &shipped).await;
    let order: Vec<&str> = snapshots.iter().map(|(w, _)| w.as_str()).collect();
    assert_eq!(
        order,
        vec![
            format!("operations v{}", version_of(&shipped, "operations")),
            format!("estate v{}", version_of(&shipped, "estate")),
        ],
        "only the two rows move, the parent first"
    );
    assert_every_snapshot_is_a_tree(&snapshots, &pools);
}

/// And the way back: a reservation given up by both rows at once is
/// published child first, so the parent never holds less than its child.
#[tokio::test]
async fn a_reservation_given_up_publishes_the_child_before_its_parent() {
    let shipped = stations();
    let pools = pools();
    let after = holding_nothing(&shipped, "estate", version_of(&shipped, "estate") + 1);
    let after = holding_nothing(&after, "operations", version_of(&shipped, "operations") + 1);
    assert_eq!(validate_station_tree(&after, &pools), Vec::<String>::new());

    let snapshots = snapshots_seeding(&shipped, &after).await;
    assert_eq!(
        snapshots.first().map(|(w, _)| w.as_str()),
        Some(format!("estate v{}", version_of(&after, "estate")).as_str()),
        "the child gives its allocation up first"
    );
    assert_every_snapshot_is_a_tree(&snapshots, &pools);
}

/// A MOVE IS A RELEASE AND A DRAW IN ONE ROW (review 315c3aba B1). Estate
/// keeps the same 9 of host:w-1 and moves from Operations to Engineering,
/// which has 10 it reserves to no child, while Operations gives its 9 up.
/// Ordered by amounts alone, Operations "gives up" and went first, and the
/// tree between the two rows had Estate holding 9 from an Operations that
/// held none: every host:w-1 claim read that as line-unreadable. The child
/// must leave before the parent it leaves lets go.
#[tokio::test]
async fn a_station_moving_with_its_allocation_leaves_before_its_old_parent_lets_go() {
    // Engineering must have Estate's 9 of host:w-1 reserved to no child.
    // While the check lane holds 5 of its 10 there (checks v5, design
    // 7940f128) it has 5, so the lane's share is left out of this fixture:
    // the order under test is Estate's and Operations', not the lane's.
    let shipped: Vec<StationSpec> = stations()
        .into_iter()
        .map(|mut s| {
            if s.name == "checks" {
                s.allocation.clear();
                s.borrow_limit.clear();
                s.host_budgets.clear();
            }
            s
        })
        .collect();
    let pools = pools();
    let engineering = id_of(&shipped, "engineering");
    let after: Vec<StationSpec> = shipped
        .iter()
        .cloned()
        .map(|mut s| {
            if s.name == "estate" {
                s.version += 1;
                s.parent = Some(engineering.clone());
            }
            if s.name == "operations" {
                s.version += 1;
                s.allocation.clear();
            }
            s
        })
        .collect();
    assert_eq!(
        named(&after, "estate").allocation,
        named(&shipped, "estate").allocation,
        "Estate moves with the same allocation"
    );
    assert_eq!(
        validate_station_tree(&shipped, &pools),
        Vec::<String>::new()
    );
    assert_eq!(validate_station_tree(&after, &pools), Vec::<String>::new());

    let snapshots = snapshots_seeding(&shipped, &after).await;
    assert_eq!(
        snapshots.first().map(|(w, _)| w.as_str()),
        Some(format!("estate v{}", version_of(&after, "estate")).as_str()),
        "the moving child leaves first"
    );
    assert_every_snapshot_is_a_tree(&snapshots, &pools);
}

/// A registry where ANOTHER writer publishes `independent` the moment the
/// seed comes to write the row named `before`: after the seed read the
/// tree and ordered its writes, before that write (review a6433bff B1).
/// Every read and write is the in-memory registry's own.
struct AnotherWriterFirst {
    inner: InMemoryStations,
    before: String,
    independent: std::sync::Mutex<Option<StationSpec>>,
}

impl AnotherWriterFirst {
    async fn interleave(&self, name: &str) {
        if name != self.before {
            return;
        }
        let row = self.independent.lock().expect("the other writer").take();
        if let Some(row) = row {
            self.inner
                .publish_declared(row, &actor(), at(30))
                .await
                .expect("the other writer's publication is valid when it lands");
        }
    }
}

#[async_trait::async_trait]
impl StationRegistry for AnotherWriterFirst {
    async fn get_active(&self, name: &str) -> Result<StationSpec, StationError> {
        self.inner.get_active(name).await
    }
    async fn get_version(&self, name: &str, version: i32) -> Result<StationSpec, StationError> {
        self.inner.get_version(name, version).await
    }
    async fn list_active(&self) -> Result<Vec<StationSpec>, StationError> {
        self.inner.list_active().await
    }
    async fn list_versions(&self, name: &str) -> Result<Vec<StationSpec>, StationError> {
        self.inner.list_versions(name).await
    }
    async fn create_draft(
        &self,
        spec: StationSpec,
        actor: &ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        self.inner.create_draft(spec, actor, now).await
    }
    async fn publish(
        &self,
        name: &str,
        actor: &ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        self.inner.publish(name, actor, now).await
    }
    async fn retire(
        &self,
        name: &str,
        actor: &ActorId,
        now: DateTime<Utc>,
    ) -> Result<(), StationError> {
        self.inner.retire(name, actor, now).await
    }
    async fn publish_declared(
        &self,
        spec: StationSpec,
        actor: &ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        self.interleave(&spec.name).await;
        self.inner.publish_declared(spec, actor, now).await
    }
    async fn publish_declared_judged(
        &self,
        spec: StationSpec,
        actor: &ActorId,
        now: DateTime<Utc>,
        judge: &TreeJudge<'_>,
    ) -> Result<StationSpec, StationError> {
        self.interleave(&spec.name).await;
        self.inner
            .publish_declared_judged(spec, actor, now, judge)
            .await
    }
    async fn publish_linked_pair_judged(
        &self,
        changes: [LinkedStationVersion; 2],
        actor: &ActorId,
        now: DateTime<Utc>,
        judge: &TreeJudge<'_>,
    ) -> Result<[StationSpec; 2], StationError> {
        for change in &changes {
            self.interleave(&change.declaration.name).await;
        }
        self.inner
            .publish_linked_pair_judged(changes, actor, now, judge)
            .await
    }
}

/// A WRITE IS JUDGED AGAINST THE TREE AS IT STANDS WHEN IT IS WRITTEN
/// (review a6433bff B1). Operations holds 9 of host:w-1 and its Estate
/// draws 5; the bundle has Estate give its 5 up and Operations shrink to
/// nothing, one write since the two shares move together (backlog
/// 58ee2187). After the seed read the tree and before that write, another
/// writer publishes a station under Operations drawing the 4 it still
/// holds free — valid when it lands. Operations' shrink would now leave
/// Operations' children holding 4 from a parent holding none: the write
/// is refused, naming the books it would break, the tree every reader
/// sees stays whole, and Estate, refused with it, keeps its 5.
#[tokio::test]
async fn a_publication_between_the_plan_and_a_write_is_judged_at_the_write() {
    let shipped = stations();
    let pools = pools();
    let before: Vec<StationSpec> = shipped
        .iter()
        .cloned()
        .map(|mut s| {
            if s.name == "estate" {
                s.allocation
                    .insert("host:w-1".into(), boss_jobs::resources::Quantity::from(5));
            }
            s
        })
        .collect();
    let after = holding_nothing(&before, "estate", version_of(&before, "estate") + 1);
    let after = holding_nothing(&after, "operations", version_of(&before, "operations") + 1);
    assert_eq!(validate_station_tree(&before, &pools), Vec::<String>::new());
    assert_eq!(validate_station_tree(&after, &pools), Vec::<String>::new());

    let mut sidecar = named(&before, "estate").clone();
    sidecar.name = "sidecar".into();
    sidecar.version = 1;
    sidecar.id = Some("5ddeca45-0000-4000-8000-00000000a643".into());
    sidecar.placement = None;
    sidecar.allocation.clear();
    sidecar
        .allocation
        .insert("host:w-1".into(), boss_jobs::resources::Quantity::from(4));
    let with_sidecar: Vec<StationSpec> = before
        .iter()
        .cloned()
        .chain(std::iter::once(sidecar.clone()))
        .collect();
    assert_eq!(
        validate_station_tree(&with_sidecar, &pools),
        Vec::<String>::new(),
        "the other writer's publication is valid against the tree before the seed"
    );

    let registry = AnotherWriterFirst {
        inner: stations_with_the_workflow_bundle().await,
        before: "operations".into(),
        independent: std::sync::Mutex::new(Some(sidecar)),
    };
    seed_stations(&registry.inner, &before, &pools, &actor(), at(0), false)
        .await
        .expect("the before tree publishes");
    let result = seed_stations(&registry, &after, &pools, &actor(), at(60), false).await;
    let live = registry.list_active().await.expect("the live registry");
    assert!(
        live.iter().any(|s| s.name == "sidecar"),
        "the other writer published between the seed's read and its write: {result:?}"
    );
    assert_eq!(
        validate_station_tree(&live, &pools),
        Vec::<String>::new(),
        "the tree after the seed and the other writer ({result:?})"
    );
    let err = result.expect_err("Operations' shrink is refused at its write");
    let text = err.to_string();
    assert!(
        text.contains("operations") && text.contains("host:w-1"),
        "the refusal names the row and the books it would break: {text}"
    );
    assert!(
        text.contains(&format!("estate@v{}", version_of(&after, "estate"))),
        "the refusal names the row refused with it: {text}"
    );
    assert_eq!(
        version_of(&live, "operations"),
        version_of(&before, "operations")
    );
    assert_eq!(version_of(&live, "estate"), version_of(&before, "estate"));
}

/// A new station under the root at `id`, cloned from Estate with its
/// placement and allocation dropped — a row the tree admits alone.
fn newcomer(shipped: &[StationSpec], name: &str, id: &str) -> StationSpec {
    let mut s = named(shipped, "estate").clone();
    s.name = name.into();
    s.version = 1;
    s.id = Some(id.into());
    s.parent = Some(id_of(shipped, ROOT));
    s.placement = None;
    s.allocation.clear();
    s
}

/// AN ID ANOTHER WRITER TOOK IS JUDGED AT THE WRITE (review 97b55cfe B1).
/// The seed plans to add Alpha under the root at a new id. Before Alpha's
/// write, another writer publishes Beta under the same root at that id —
/// valid when it lands, since no row held the id then. Alpha's write
/// would leave two active stations holding one id, a tree the validator
/// refuses and an id `lock_active_by_id` can no longer resolve; it is
/// refused at its write, naming the id, and every reader's tree stays
/// whole.
#[tokio::test]
async fn an_id_another_writer_took_before_a_write_is_refused_at_the_write() {
    let shipped = stations();
    let pools = pools();
    let id = "5ddeca45-0000-4000-8000-0000000097b5";
    let alpha = newcomer(&shipped, "alpha", id);
    let beta = newcomer(&shipped, "beta", id);
    let after: Vec<StationSpec> = shipped.iter().cloned().chain([alpha]).collect();
    let with_beta: Vec<StationSpec> = shipped.iter().cloned().chain([beta.clone()]).collect();
    assert_eq!(validate_station_tree(&after, &pools), Vec::<String>::new());
    assert_eq!(
        validate_station_tree(&with_beta, &pools),
        Vec::<String>::new(),
        "the other writer's publication is valid against the tree before the seed"
    );

    let registry = AnotherWriterFirst {
        inner: stations_with_the_workflow_bundle().await,
        before: "alpha".into(),
        independent: std::sync::Mutex::new(Some(beta)),
    };
    seed_stations(&registry.inner, &shipped, &pools, &actor(), at(0), false)
        .await
        .expect("the shipped tree publishes");
    let result = seed_stations(&registry, &after, &pools, &actor(), at(60), false).await;
    let live = registry.list_active().await.expect("the live registry");
    assert!(
        live.iter().any(|s| s.name == "beta"),
        "the other writer published before the seed's write: {result:?}"
    );
    assert_eq!(
        validate_station_tree(&live, &pools),
        Vec::<String>::new(),
        "the tree after the seed and the other writer ({result:?})"
    );
    let err = result.expect_err("Alpha's write is refused: Beta holds its id");
    let text = err.to_string();
    assert!(
        text.contains("alpha") && text.contains(id),
        "the refusal names the row and the id it would share: {text}"
    );
    assert!(!live.iter().any(|s| s.name == "alpha"), "{text}");
}

/// When NO order keeps the books — Finance trades a slot of robots:opus
/// for one of robots:sol while Operations, beside it under the company,
/// trades the other way, so whichever goes first holds both of one pool
/// with the other — the seed refuses before its first write, naming the
/// rows, and the live tree is the one it started from. (A parent and its
/// child trading together is one write, backlog 58ee2187:
/// `a_parent_and_child_trading_a_share_publish_in_one_write`.)
#[tokio::test]
async fn a_bundle_no_order_can_publish_whole_is_refused_before_any_write() {
    let pools = pools();
    let holding = |opus: &'static str, sol: &'static str, bump: i32| -> Vec<StationSpec> {
        stations()
            .into_iter()
            .map(|mut s| {
                let pool = match s.name.as_str() {
                    "finance" => opus,
                    "operations" => sol,
                    _ => return s,
                };
                s.version += bump;
                s.allocation
                    .insert(pool.into(), boss_jobs::resources::Quantity::from(1));
                s
            })
            .collect()
    };
    let shipped = holding("robots:opus", "robots:sol", 0);
    let after = holding("robots:sol", "robots:opus", 1);
    assert_eq!(
        validate_station_tree(&shipped, &pools),
        Vec::<String>::new()
    );
    assert_eq!(validate_station_tree(&after, &pools), Vec::<String>::new());

    let registry = stations_with_the_workflow_bundle().await;
    seed_stations(&registry, &shipped, &pools, &actor(), at(0), false)
        .await
        .expect("the shipped tree publishes");
    let written = registry.recorded_events().len();
    let err = seed_stations(&registry, &after, &pools, &actor(), at(60), false)
        .await
        .expect_err("no publish order keeps every snapshot whole");
    let text = err.to_string();
    for row in ["finance", "operations"] {
        assert!(text.contains(row), "the refusal names {row}: {text}");
    }
    assert_eq!(
        registry.recorded_events().len(),
        written,
        "nothing was written: {text}"
    );
    let live = registry.list_active().await.expect("the live registry");
    for name in ["finance", "operations"] {
        assert_eq!(version_of(&live, name), version_of(&shipped, name));
    }
}

/// A parent and its child trading one pool for another: Estate cannot draw
/// the new pool before Operations holds it, and Operations cannot give the
/// old one up while Estate holds it, so no order of two writes exists. The
/// two shares move together, so it is one write (backlog 58ee2187).
#[tokio::test]
async fn a_parent_and_child_trading_a_share_publish_in_one_write() {
    let shipped = stations();
    let pools = pools();
    let after: Vec<StationSpec> = shipped
        .iter()
        .cloned()
        .map(|mut s| {
            if s.name == "operations" || s.name == "estate" {
                s.version += 1;
                s.allocation.clear();
                s.allocation.insert(
                    "robots:opus".into(),
                    boss_jobs::resources::Quantity::from(1),
                );
            }
            s
        })
        .collect();
    assert_eq!(validate_station_tree(&after, &pools), Vec::<String>::new());
    let registry = stations_with_the_workflow_bundle().await;
    seed_stations(&registry, &shipped, &pools, &actor(), at(0), false)
        .await
        .expect("the shipped tree publishes");
    seed_stations(&registry, &after, &pools, &actor(), at(60), false)
        .await
        .expect("the trade publishes");
    let live = registry.list_active().await.expect("the live registry");
    assert_eq!(validate_station_tree(&live, &pools), Vec::<String>::new());
    for name in ["estate", "operations"] {
        assert_eq!(version_of(&live, name), version_of(&after, name));
    }
}

// -- acceptance 2: an old build reads the new rows ---------------------------

/// The station row as the build before this car reads it, field for field
/// and attribute for attribute (crates/core/boss-jobs/src/stations.rs at
/// origin/main 18d8525c5): FROZEN, because it stands for the named
/// last-converged build a watchdog rollback lands on. Like that build's
/// StationSpec it denies no unknown field. Never edit it to match a later
/// StationSpec — that is the point. One field is left out: v1's capacity
/// count, an `Option<i32>` under `serde(default)`, whose name the factory
/// vocabulary lint retires in new code. This car changes no row's value
/// for it, and the mirror denies no unknown key, so leaving it out changes
/// no answer this test gives.
#[allow(dead_code)]
#[derive(serde::Deserialize)]
struct PreTreeStation {
    name: String,
    version: i32,
    status: WorkflowStatus,
    title: String,
    kind: boss_jobs::StationKind,
    #[serde(default)]
    automaton: Option<String>,
    predicate: boss_jobs::StationPredicate,
    #[serde(default = "boss_jobs::station_queue::default_discipline")]
    discipline: Vec<boss_jobs::DisciplineKey>,
    #[serde(default)]
    terminal_window_days: Option<u32>,
    #[serde(default)]
    capability: Option<boss_jobs::StationCapability>,
    #[serde(default)]
    rollup_parent: Option<String>,
    #[serde(default)]
    department: Option<String>,
    #[serde(default)]
    floor: Option<boss_jobs::stations::FloorPlacement>,
    #[serde(default)]
    edges: Vec<String>,
    #[serde(default)]
    lens: Option<boss_jobs::StationLens>,
    created_at: DateTime<Utc>,
}

/// The pool row as the build before this car reads it: PoolSpec at
/// origin/main a113f3b6e, open to unknown keys (backlog fb893bba). FROZEN.
#[allow(dead_code)]
#[derive(serde::Deserialize)]
struct PreShapePool {
    name: String,
    version: i32,
    status: WorkflowStatus,
    unit: String,
    kind: boss_jobs::pools::PoolKind,
    capacity: boss_jobs::pools::PoolCapacity,
    #[serde(default)]
    roster: Option<boss_jobs::pools::RosterDeclaration>,
    #[serde(default)]
    reclaimer: Option<String>,
    #[serde(default)]
    reclaimer_kind: Option<String>,
    #[serde(default)]
    program: Option<String>,
    #[serde(default)]
    return_verifier: Option<String>,
    #[serde(default)]
    identity_pin_unenforced: Option<String>,
    #[serde(default)]
    department: Option<String>,
    #[serde(default)]
    station: Option<String>,
    #[serde(default)]
    created_at: DateTime<Utc>,
}

/// THE ROLLBACK PIN. Every station and pool row this car ships, in the
/// wire shape a stored row has (the published fact's payload, the claim
/// path's `to_jsonb`, the API body), is read by the build before it: the
/// tree keys and `shape` are skipped, and the kind, predicate and capacity
/// are values that build already knows. A row it could not read would
/// take every station or pool read down with it on a rollback.
#[test]
fn an_old_build_reads_every_new_station_and_pool_row() {
    let mut tree_keys = 0;
    for row in stations() {
        let wire = serde_json::to_value(&row).expect("a station serializes");
        tree_keys += ["id", "parent", "mode", "capacity", "allocation"]
            .iter()
            .filter(|k| wire.get(**k).is_some())
            .count();
        let old: PreTreeStation = serde_json::from_value(wire.clone())
            .unwrap_or_else(|e| panic!("the old build refuses `{}`: {e}\n{wire}", row.name));
        assert_eq!(
            (old.name.as_str(), old.version),
            (row.name.as_str(), row.version)
        );
        assert_eq!(old.predicate, row.predicate, "the predicate reads the same");
    }
    assert!(tree_keys > 0, "the pin reads rows that carry tree keys");

    let mut shaped = 0;
    for pool in pools() {
        let wire = serde_json::to_value(&pool).expect("a pool serializes");
        shaped += usize::from(wire.get("shape").is_some());
        let old: PreShapePool = serde_json::from_value(wire.clone())
            .unwrap_or_else(|e| panic!("the old build refuses `{}`: {e}\n{wire}", pool.name));
        // (The stored-row reader of that build names `shape` as a key it
        // read past and reads on: pools.rs's
        // a_stored_pool_row_carrying_a_key_this_build_does_not_know_still_reads.)
        assert_eq!(old.capacity, pool.capacity, "the capacity reads the same");
    }
    assert!(shaped > 0, "the pin reads pools that carry a shape");
}

// -- acceptance 3: the tree read serves the real hosts -----------------------

fn user_header() -> String {
    serde_json::to_string(&User {
        id: "emp-operator".to_string(),
        role: "operator".to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("it".to_string()),
    })
    .expect("a User serialises")
}

/// The tree read's app, with the automation rows the bundle declares —
/// or, given `None`, with no agents registry at all.
async fn tree_app_with(agents: Option<Arc<dyn boss_jobs::agents::AgentsRegistry>>) -> axum::Router {
    tree_app_and_jobs(agents).await.0
}

async fn tree_app_and_jobs(
    agents: Option<Arc<dyn boss_jobs::agents::AgentsRegistry>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    tree_app_jobs_and_kinds(agents, None).await
}

/// The same app, with `kinds` as its workflow registry: what a station
/// reads to place a packet by its step's address.
async fn tree_app_jobs_and_kinds(
    agents: Option<Arc<dyn boss_jobs::agents::AgentsRegistry>>,
    kinds: Option<Arc<dyn boss_jobs::WorkflowRegistry>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    let registry = Arc::new(InMemoryStations::new());
    for row in stations() {
        registry.seed(row).expect("seed a station");
    }
    let pool_registry = Arc::new(InMemoryPools::default());
    seed_pools(pool_registry.as_ref(), &pools(), &actor(), at(0), false)
        .await
        .expect("seed the pools");
    let jobs = Arc::new(InMemoryJobs::for_selection_fixture().with_resource_pools(pool_registry));
    let estate = boss_jobs::estate_seed::load_estate_toml(
        &boss_testing::repo_root().join("infra/estate/estate.toml"),
    )
    .expect("the estate declaration parses");
    jobs.declare_estate_nodes(
        &estate,
        &EventStamp::new("jobs", ActorId::Automation("estate-seed".into())),
    )
    .await
    .expect("declare the estate");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .allow("operator", Action::Read, Resource::estate(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        stations: Some(registry as Arc<dyn StationRegistry>),
        agents,
        kind_registry: kinds,
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    (router(state), jobs)
}

async fn tree_app() -> axum::Router {
    let agents = Arc::new(boss_jobs::agents::InMemoryAgents::new());
    boss_jobs::agents::AgentsRegistry::declare_automations(
        agents.as_ref(),
        &automations(),
        &EventStamp::new("jobs", actor()),
    )
    .await
    .expect("declare the automation bundle");
    tree_app_with(Some(agents)).await
}

/// THE TREE READ SERVES EACH STATION'S MACHINES, read from the
/// automation rows (backlog 096a4354): beside the station, never on its
/// row, because the row no longer carries them. A registry that cannot
/// be read is a named gap, `machines_unavailable`, and every node's list
/// is empty rather than guessed.
#[tokio::test]
async fn the_tree_read_serves_each_stations_machines_from_the_automation_rows() {
    let (status, body) = get(&tree_app().await, &format!("/api/stations?under={ROOT}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["machines_unavailable"], serde_json::Value::Null);
    let rows = body["data"].as_array().expect("a subtree");
    let node = |name: &str| {
        rows.iter()
            .find(|r| r["station"]["name"] == name)
            .unwrap_or_else(|| panic!("`{name}` is served"))
    };
    assert_eq!(
        node("gates")["machines"],
        serde_json::json!(["automation:gate-runner"])
    );
    assert!(
        rows.iter().all(|r| r["station"].get("machines").is_none()),
        "no station row carries a machines list"
    );
    let served: usize = rows
        .iter()
        .map(|r| r["machines"].as_array().map_or(0, Vec::len))
        .sum();
    assert_eq!(served, automations().len(), "every automation row, once");

    let (status, body) = get(
        &tree_app_with(None).await,
        &format!("/api/stations?under={ROOT}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["machines_unavailable"]
            .as_str()
            .is_some_and(|s| s.contains("automation")),
        "{body}"
    );
    assert!(
        body["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["machines"] == serde_json::json!([])),
        "{body}"
    );
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .clone()
        .oneshot(
            Request::get(uri)
                .header("x-boss-user", user_header())
                .body(Body::empty())
                .expect("a request"),
        )
        .await
        .expect("the router answers");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn the_tree_read_serves_the_real_hosts_from_the_estate_registry() {
    let app = tree_app().await;
    let (status, body) = get(&app, &format!("/api/stations?under={ROOT}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["data"].as_array().expect("a subtree");
    assert_eq!(body["total"].as_u64(), Some(rows.len() as u64));
    let root_name = rows[0]["station"]["name"]
        .as_str()
        .expect("the root has a name");
    let root = format!("/{root_name}");
    assert_eq!(
        rows[0]["address"],
        root.as_str(),
        "the root's address is its own name"
    );
    let gates = rows
        .iter()
        .find(|r| r["station"]["name"] == "gates")
        .expect("the gates stand in the company");
    assert_eq!(
        gates["address"],
        format!("{root}/engineering/gates").as_str()
    );
    assert_eq!(gates["depth"], 2);
    assert_eq!(
        rows.len(),
        stations().len(),
        "the root's subtree is every tree row"
    );

    let pools = body["pools"].as_array().expect("pools beside the tree");
    let mut served: Vec<(String, i64)> = pools
        .iter()
        .filter(|p| p.get("host").is_some())
        .map(|p| {
            assert_eq!(
                p["pool"]["name"],
                format!("host:{}", p["host"]["id"].as_str().unwrap())
            );
            (
                p["host"]["id"].as_str().unwrap().to_string(),
                p["host"]["cpu"].as_i64().unwrap(),
            )
        })
        .collect();
    served.sort();
    let expected: Vec<(String, i64)> = [
        ("boss-gcp", 4),
        ("cp-1", 8),
        ("cp-2", 12),
        ("cp-3", 8),
        ("forge", 16),
        ("w-1", 32),
        ("w-2", 4),
        ("w-3", 8),
        ("w-4", 20),
    ]
    .into_iter()
    .map(|(n, c)| (n.to_string(), c))
    .collect();
    assert_eq!(
        served, expected,
        "every real host, read from the estate registry"
    );
    assert!(
        pools.iter().all(|p| p.get("host_unavailable").is_none()),
        "{pools:?}"
    );
    assert_eq!(body["hosts_without_pool"], serde_json::json!([]));
    assert!(
        body["pools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["pool"]["name"] == "budget:robots")
    );
    // The seed lands the robot pools under the tree's names, each with
    // where its capacity comes from on the wire (backlog 84f570a1): the
    // SET limit allocation item 5 landed (design 012822ea Q1), never one
    // derived from max_concurrent_runs. The SHAPE is asserted, never the
    // NUMBER: a slot count is a tunable that lives in its row
    // (infra/platform/pools/robots+<model>.toml) and nowhere else
    // (CLAUDE.md 9a). Until backlog f399458f this loop pinned 6 and 2, so
    // raising robots:opus (item 89b17d21, 4 -> 6) rode a code car, a gate
    // and a train to keep it green, and a publish through the live pools
    // door would have left main red for a change that carried no code.
    let declared = load_pools(platform_pools_path()).expect("the platform pool bundle parses");
    let robots: Vec<&PoolSpec> = declared
        .iter()
        .filter(|p| p.name.starts_with(boss_jobs::resources::ROBOTS_PREFIX))
        .collect();
    assert!(!robots.is_empty(), "the tree declares robot pools");
    for spec in robots {
        let name = spec.name.as_str();
        let row = pools
            .iter()
            .find(|p| p["pool"]["name"] == name)
            .unwrap_or_else(|| panic!("the seed lands {name}: {pools:?}"));
        // A robot pool is a root pool: it names no station of its own
        // (station-tree.md section 3), so it is served under the root.
        assert_eq!(spec.station, None, "{name} is held at the root");
        assert_eq!(row["pool"]["capacity"]["state"], "configured", "{row}");
        let amount = row["pool"]["capacity"]["amount"]
            .as_str()
            .and_then(|a| a.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("{name}: the amount on the wire is an integer: {row}"));
        assert!(amount > 0, "{name}: a configured limit is positive: {row}");
        let models: Vec<&str> = row["pool"]["models"]
            .as_array()
            .map(|m| m.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        assert!(
            !models.is_empty(),
            "{name} meters at least one model: {row}"
        );
        assert_eq!(models, spec.models, "{name}: the models the row declares");
        assert!(
            row["pool"]["capacity_from"]
                .as_str()
                .is_some_and(|s| s.contains("SET") && s.contains("012822ea")),
            "{row}"
        );
    }
    assert!(
        pools.iter().all(|p| !p["pool"]["name"]
            .as_str()
            .unwrap()
            .starts_with("model-slot:")),
        "{pools:?}"
    );

    // A subtree serves its own rows and the pools they hold from.
    let (status, body) = get(&app, "/api/stations?under=engineering").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: BTreeSet<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["station"]["name"].as_str().unwrap())
        .collect();
    assert!(names.contains("gates") && names.contains("forge-ci") && !names.contains("deploy"));
    let held: Vec<&str> = body["pools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["pool"]["name"].as_str().unwrap())
        .collect();
    // Engineering names the robot pools for its build station (backlog
    // b5c815e4; reserving none of them since 30c1efe8, so every robot
    // claim borrows from the root) beside its share of each build node it
    // reserves (w-4 since step 6 of its scratch sequence, backlog a4f981e4),
    // and the 3 of utility host w-2 it holds only to hand whole to the
    // check lane (checks v2, engineering v12; backlog 9161d217). The
    // account pools stay listed with zero reserved since v16 (dbc1c114).
    assert_eq!(
        held,
        vec![
            "account:anthropic:claude-a",
            "account:openai:codex",
            "host:w-1",
            "host:w-2",
            "host:w-4",
            "robots:opus",
            "robots:sol"
        ]
    );

    let (status, _) = get(&app, "/api/stations?under=no-such-station").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The flat list is unchanged without `under`.
    let (status, body) = get(&app, "/api/stations").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["data"][0].get("address").is_none(),
        "{}",
        body["data"][0]
    );
}

/// Backlog e3a927c3: the station view reads a station's placement off
/// GET /api/stations, the flat list and the tree read alike, and a row
/// with none carries no `placement` key, which is the view's cue to lay
/// it out on its fallback grid.
#[tokio::test]
async fn the_station_reads_carry_each_placement_and_omit_a_missing_one() {
    let app = tree_app().await;
    let gates = serde_json::json!({"x": 590, "y": 120, "w": 230, "h": 170});
    let (status, body) = get(&app, "/api/stations").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = |name: &str| {
        body["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("`{name}` in the list"))
            .clone()
    };
    assert_eq!(row("gates")["placement"], gates);
    assert!(
        row("converge").get("placement").is_none(),
        "{}",
        row("converge")
    );

    let (status, body) = get(&app, "/api/stations?under=engineering").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let placed = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["station"]["name"] == "gates")
        .expect("gates under engineering");
    assert_eq!(placed["station"]["placement"], gates);
}

/// Backlog 277df300: the feed limit and the feeds are served on the flat
/// list and on the tree read alike, as the rows declare them, and a row that
/// declares neither carries neither key. The limit is read off the row, never
/// repeated here: a publish moves it without a car (backlog 2e49ef93).
#[tokio::test]
async fn the_station_reads_carry_the_feed_limit_and_the_feeds() {
    let limit = named(&stations(), "gates").feed_limit;
    assert!(limit.is_some(), "the gates row declares a feed limit");
    let app = tree_app().await;
    let (status, list) = get(&app, "/api/stations").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let (status, tree) = get(&app, "/api/stations?under=engineering").await;
    assert_eq!(status, StatusCode::OK, "{tree}");
    let listed = |name: &str| {
        let rows = list["data"].as_array().unwrap();
        rows.iter().find(|r| r["name"] == name).unwrap().clone()
    };
    let placed = |name: &str| {
        let rows = tree["data"].as_array().unwrap();
        let row = rows.iter().find(|r| r["station"]["name"] == name).unwrap();
        row["station"].clone()
    };
    for (gates, build, dock) in [
        (listed("gates"), listed("build"), listed("loading-dock")),
        (placed("gates"), placed("build"), placed("loading-dock")),
    ] {
        assert_eq!(gates["feed_limit"], serde_json::json!(limit));
        assert_eq!(build["feeds"], serde_json::json!(["gates"]));
        for (row, key) in [
            (&gates, "feeds"),
            (&build, "feed_limit"),
            (&dock, "feed_limit"),
            (&dock, "feeds"),
        ] {
            assert!(row.get(key).is_none(), "{key}: {row}");
        }
    }
}

/// Backlog f8ae2894: on the platform's own rows the load serves the gates'
/// feed, one under the limit OPEN and at it FULL, its depth the row's own.
///
/// And review's (98a38ff6), which this app cannot count: it has no
/// workflow registry, so a gate-run its predicate refuses cannot be
/// placed by its step's address, and the feed says so rather than serve a
/// depth of 0 as room.
#[tokio::test]
async fn the_load_serves_the_gates_feed_and_no_other_rows() {
    let rows = stations();
    let limit = |name: &str| {
        let declared = named(&rows, name).feed_limit;
        u64::try_from(declared.expect("a feed limit")).unwrap()
    };
    let (gates, review) = (limit("gates"), limit("review"));
    let (app, jobs) = tree_app_and_jobs(None).await;
    for n in 0..=gates + 1 {
        if n > 0 {
            jobs.create_job(&open_job("gate-run"))
                .await
                .expect("a gate-run");
        }
        let (status, body) = get(&app, "/api/stations/load").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        for row in body["data"].as_array().unwrap() {
            let feed = &row["feed"];
            if row["station"] == "review" {
                assert_eq!(feed["limit"], review, "{feed}");
                let unread = (feed["count"].is_null(), feed["room"].is_null());
                assert_eq!(unread, (n > 0, n > 0), "{feed}");
                continue;
            }
            if row["station"] != "gates" {
                assert!(feed.is_null(), "{row}");
                continue;
            }
            assert_eq!((&row["depth"], &feed["depth"]), (&n.into(), &n.into()));
            assert_eq!(
                (&feed["limit"], &feed["count"], &feed["fed_by"]),
                (&gates.into(), &n.into(), &serde_json::json!(["build"])),
                "{feed}"
            );
            assert_eq!(feed["room"], gates.saturating_sub(n), "{feed}");
            assert_eq!(feed["may_start"], n < gates, "{feed}");
        }
    }
}

/// Backlog 98a38ff6 (David's decision of 2026-12-05 00:11Z): the review
/// station declares its seats and a WIP target, and the load judges its
/// depth against the target. A car stands at review by its step's ADDRESS
/// (ship-a-change's `board` step is `at` review), and the review row's own
/// tagged predicate holds no packet, so the load counts a row that declares
/// a feed limit as its queue does — measured 2026-12-05 11:45Z, the queue
/// held 20 cars and the load served a depth of 0, which a limit would have
/// read as room for six more.
#[tokio::test]
async fn the_load_judges_the_review_stations_depth_against_its_wip_target() {
    let rows = stations();
    let review = named(&rows, "review");
    assert_eq!(review.capacity, Some(3), "the review station's seats");
    let limit = review.feed_limit.expect("the review station's WIP target");
    let review_id = id_of(&rows, "review");
    let mut car = boss_jobs::registry::WorkflowSpec::platform_seed(
        "car-at-review",
        "A car waiting for its review",
        "test",
        vec!["custom".into()],
        vec![boss_jobs::registry::StepSpec {
            title: "board".into(),
            kind: "task".into(),
            ready_when: "true".into(),
            metadata_defaults: serde_json::json!({ "at": review_id }),
            ..Default::default()
        }],
    );
    car.metadata = serde_json::json!({ "owner": id_of(&rows, "engineering") });
    let kinds = Arc::new(boss_jobs::InMemoryWorkflows::for_fixture());
    kinds.seed(car).expect("seed the car kind");
    let (app, jobs) = tree_app_jobs_and_kinds(None, Some(kinds)).await;
    let limit = u64::try_from(limit).unwrap();
    for n in 0..=limit + 1 {
        if n > 0 {
            let job = open_job("car-at-review");
            jobs.create_job(&job).await.expect("a car");
            let mut board = boss_core::job::Step::new(job.id, "task", "board", 0);
            board.spec_slug = Some("board".into());
            board.status = boss_core::job::StepStatus::Ready;
            jobs.add_step(&board).await.expect("its board step");
        }
        let (status, body) = get(&app, "/api/stations/load").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let row = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["station"] == "review")
            .expect("the review row")
            .clone();
        let feed = &row["feed"];
        assert_eq!(
            (&row["depth"], &feed["depth"]),
            (&n.into(), &n.into()),
            "{row}"
        );
        assert_eq!(
            (&feed["limit"], &feed["count"], &feed["fed_by"]),
            (&limit.into(), &n.into(), &serde_json::json!([])),
            "{feed}"
        );
        assert_eq!(feed["room"], limit.saturating_sub(n), "{feed}");
        assert_eq!(feed["may_start"], n < limit, "{feed}");
    }
}

/// The runs are read BEFORE the packets, so a run handed to its gate
/// between the two reads is counted at both and never at neither. Here the
/// run's steps answer once: were the packets read first, this would be a
/// 200 whose feed was read last.
#[tokio::test]
async fn the_feeds_runs_are_read_before_the_packets() {
    let (app, jobs) = tree_app_and_jobs(None).await;
    let run = open_job("agent-run");
    jobs.create_job(&run).await.expect("a run");
    jobs.fail_steps_read_after(&run.id, 1);
    let (status, _) = get(&app, "/api/stations/load").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(jobs.steps_reads(&run.id), 2);
}

/// Backlog f70c4726 (David, 2026-12-05T00:11Z): a held car whose reviewer's
/// CHANGES read the head it is held at is named in the gates' feed, as
/// the yard draws it owed a repair, and holds no place in its count
/// (6e5570d0); a car whose CHANGES read another head is owed a re-review,
/// not named. Its repair re-gated is the same car, counted once, in the
/// depth.
///
/// The app holds the cars' protocol: a row that declares a feed limit is
/// counted as its queue counts it (backlog 98a38ff6), so a car the gates'
/// predicate refuses is placed by its pinned protocol's addresses, and an
/// app without one serves the feed unread rather than a short depth.
#[tokio::test]
async fn the_gates_feed_counts_a_held_car_owed_a_repair_once() {
    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";
    let kinds = Arc::new(boss_jobs::InMemoryWorkflows::for_fixture());
    kinds
        .seed(boss_jobs::registry::WorkflowSpec::platform_seed(
            "ship-a-change",
            "A car, addressed at no station",
            "test",
            vec!["custom".into()],
            vec![boss_jobs::registry::StepSpec {
                title: "review".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                ..Default::default()
            }],
        ))
        .expect("seed the car kind");
    let (app, jobs) = tree_app_jobs_and_kinds(None, Some(kinds)).await;
    let mut owed = Vec::new();
    // `masked`: a newer review run, the one the step names, closed with no
    // verdict of its own (backlog 44e257f0). The CHANGES before it stands.
    for (branch, reviewed, masked) in [
        ("fix/owed", H1, false),
        ("fix/re-review", H2, false),
        ("fix/masked", H1, true),
    ] {
        let mut car = open_job("ship-a-change");
        car.metadata = serde_json::json!({ "branch": branch });
        let mut run = open_job("agent-run");
        run.status = boss_core::job::JobStatus::Closed;
        run.metadata = serde_json::json!({
            "packet": car.id.to_string(), "step": "review", "review": {
            "car": car.id.to_string(), "reviewed_sha": reviewed, "verdict": "changes",
        } });
        let mut named = run.id;
        if masked {
            let mut newer = open_job("agent-run");
            newer.status = boss_core::job::JobStatus::Closed;
            newer.metadata = serde_json::json!({ "packet": car.id.to_string(), "step": "review" });
            named = newer.id;
            jobs.create_job(&newer).await.expect("a verdictless run");
        }
        let mut review = boss_core::job::Step::new(car.id, "task", "Open for review", 1);
        review.spec_slug = Some("review".into());
        review.status = boss_core::job::StepStatus::Active;
        review.metadata = serde_json::json!({
            "hold": "review required", "hold_sha": H1, "agent_run": named.to_string(),
        });
        jobs.create_job(&car).await.expect("a car");
        jobs.create_job(&run).await.expect("its reviewer's run");
        jobs.add_step(&review).await.expect("its held review");
        owed.push(car.id.to_string());
    }
    let gates = |body: &serde_json::Value| {
        body["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["station"] == "gates")
            .unwrap()["feed"]
            .clone()
    };
    let (status, body) = get(&app, "/api/stations/load").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let feed = gates(&body);
    // Named, not counted (6e5570d0, decision_20261207T1805Z): the owed
    // car holds no place in the feed.
    assert_eq!(
        (&feed["count"], &feed["depth"]),
        (&0.into(), &0.into()),
        "{feed}"
    );
    // The feed lists them in packet order, which here is the order of
    // random ids, so they are compared by branch.
    let named = |feed: &serde_json::Value| {
        let mut cars = feed["owed_repairs"].as_array().unwrap().clone();
        cars.sort_by_key(|car| car["branch"].as_str().unwrap().to_string());
        cars
    };
    let owed_car = serde_json::json!({ "car": owed[0], "item": null, "branch": "fix/owed" });
    let masked_car = serde_json::json!({ "car": owed[2], "item": null, "branch": "fix/masked" });
    assert_eq!(named(&feed), [masked_car.clone(), owed_car], "{feed}");

    let mut regate = open_job("gate-run");
    regate.metadata = serde_json::json!({ "branch": "fix/owed" });
    jobs.create_job(&regate)
        .await
        .expect("the repair's re-gate");
    let (_, body) = get(&app, "/api/stations/load").await;
    let feed = gates(&body);
    assert_eq!(
        (&feed["count"], &feed["depth"]),
        (&1.into(), &1.into()),
        "{feed}"
    );
    assert_eq!(named(&feed), [masked_car], "{feed}");
}

fn open_job(kind: &str) -> boss_core::job::Job {
    let mut job = boss_core::job::Job::new(
        kind,
        boss_core::job::Subject::new("custom", "bosspipeline"),
        kind,
        "emp-david",
        boss_core::job::Priority::Standard,
        at(0).date_naive(),
    );
    job.status = boss_core::job::JobStatus::Open;
    job
}

#[test]
fn a_subtree_read_is_bounded_by_the_rows_it_holds() {
    let rows = stations();
    let nodes = subtree(&rows, &[], ROOT).expect("the root");
    let unique: BTreeSet<&str> = nodes.iter().map(|n| n.station.name.as_str()).collect();
    assert_eq!(unique.len(), nodes.len(), "every station once");
}

/// Automations get a host station (docs/design/station-tree.md section 6:
/// "station = <its station id>"; backlog 6ecb5480): every automation row
/// names a STANDING station of the tree, resolved among the active rows,
/// and the dispatcher is three rows of one binary, one at the root, one
/// in engineering and one in operations.
#[test]
fn every_automation_names_a_standing_station_of_the_tree() {
    let rows = stations();
    let automations = boss_jobs::agents::automations::load_automations_dir(std::path::Path::new(
        boss_jobs::agents::automations::platform_automations_path(),
    ))
    .expect("the platform automation bundle parses");
    assert_eq!(
        validate_automation_stations(&automations, &rows),
        Vec::<String>::new()
    );
    let mut dispatchers: Vec<&str> = automations
        .iter()
        .filter(|a| a.id.starts_with("automation:dispatcher"))
        .filter_map(|a| a.station.as_deref())
        .filter_map(|id| rows.iter().find(|s| s.id.as_deref() == Some(id)))
        .map(|s| s.name.as_str())
        .collect();
    dispatchers.sort_unstable();
    assert_eq!(dispatchers, ["algedonic", "engineering", "operations"]);
}

/// The failures name the row and what it named: no station, an id no
/// ACTIVE row of the tree carries (a retired row is none), and a station
/// that is not standing.
#[test]
fn an_automation_that_stands_nowhere_is_named() {
    let rows = stations();
    let mut automations = boss_jobs::agents::automations::load_automations_dir(
        std::path::Path::new(boss_jobs::agents::automations::platform_automations_path()),
    )
    .expect("the platform automation bundle parses");
    automations.truncate(3);
    automations[0].station = None;
    automations[1].station = Some("00000000-0000-4000-8000-000000000000".into());
    let gates = id_of(&rows, "gates");
    automations[2].station = Some(gates.clone());
    let retired: Vec<StationSpec> = rows
        .iter()
        .cloned()
        .map(|mut s| {
            if s.name == "gates" {
                s.status = WorkflowStatus::Retired;
            }
            s
        })
        .collect();
    let failures = validate_automation_stations(&automations, &retired);
    assert_eq!(
        failures,
        vec![
            format!("{}: names no host station (station)", automations[0].id),
            format!(
                "{}: station 00000000-0000-4000-8000-000000000000 is no active station of the tree",
                automations[1].id
            ),
            format!(
                "{}: station {gates} is no active station of the tree",
                automations[2].id
            ),
        ],
    );
}
