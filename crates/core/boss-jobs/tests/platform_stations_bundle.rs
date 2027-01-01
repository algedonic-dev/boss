//! The platform station bundle — `infra/platform/stations/`, one
//! `<name>.toml` per station — is well-formed, viable and complete, read
//! with no database.
//!
//! WHY (backlog 393d3234, consolidation H4, car 1 of 4). Until
//! 2026-09-18 seven migrations were the only place a platform station
//! was declared. The bundle is now the home: the seed publishes it
//! insert-if-missing by (name, version) at every start, and
//! `infra/lint/migrations-declare-schema-only.sh` refuses `INSERT INTO
//! stations` in any migration newer than the cutover. The equality pin
//! against the migrations' own rows is
//! `the_stations_bundle_is_the_migrations_pg.rs`; this file holds the
//! rules that need no database and range over every file.
//!
//! The `[[station]]` shape is authored, not generated — `StationSpec`
//! does not serialize to TOML (TOML has no null) — and the loader
//! refuses a file named for a station it does not hold, a file holding
//! two, a status other than `active`, and a row the viability lint
//! rejects. The five names below are the ones the migrations seeded;
//! a station added later is a file dropped in and a line here.

use boss_jobs::seed_loader::{bundle_files, load_stations};
use boss_jobs::station_seed::platform_stations_path;
use boss_jobs::{StationRegistry, StationSpec};
use std::path::Path;

fn bundle() -> Vec<StationSpec> {
    load_stations(platform_stations_path()).expect("the platform station bundle parses")
}

#[test]
fn engineering_can_pull_the_mirror_review_without_offering_its_approval() {
    use boss_core::job::{Job, JobStatus, Priority, StepId, StepStatus, Subject};
    use boss_jobs::port::JobScope;
    use boss_jobs::registry::{materialize_steps, reevaluate, seedable_platform_workflows};
    use boss_jobs::station_claim::{PullExecutor, head};
    use boss_jobs::station_tree::{protocol_owner, subtree};
    use serde_json::json;

    let workflows = seedable_platform_workflows();
    let publish = workflows
        .iter()
        .find(|spec| spec.kind == "publish-to-github")
        .expect("the mirror protocol ships");
    let owner = protocol_owner(publish).expect("the mirror protocol names its owner");
    let stations = bundle();
    let station = subtree(&stations, &[], owner)
        .expect("the protocol owner's station exists")
        .into_iter()
        .find(|row| row.station.name == "mirror-publish-review")
        .expect("the owner's subtree offers the mirror review")
        .station;
    let now = chrono::DateTime::from_timestamp(1_795_961_600, 0).expect("fixed instant");
    let subject = Subject::new("custom", "github-mirror");
    let mut job = Job::new(
        &publish.kind,
        subject.clone(),
        "Mirror review",
        "emp-owner",
        Priority::Standard,
        now.date_naive(),
    );
    job.status = JobStatus::Open;
    let job_metadata = json!({});
    let mut steps = materialize_steps(publish, &subject, job.id, &job_metadata, StepId::new);
    let step_index = |slug| {
        publish
            .steps
            .iter()
            .position(|step| step.title == slug)
            .expect("the protocol declares this step")
    };
    steps[step_index("opened")].status = StepStatus::Completed;
    let measure = &mut steps[step_index("measure")];
    measure.status = StepStatus::Completed;
    measure.metadata["has_drift"] = json!("true");
    measure.metadata["source_gate_check"] = json!("no_known_failure");
    reevaluate(publish, &mut steps, &subject, &job_metadata);

    let active = [(publish.kind.clone(), publish.clone())].into();
    let select = |steps| {
        head(
            &station,
            &JobScope::All,
            &active,
            &[(job.clone(), steps)],
            now,
        )
        .expect("the station has an unambiguous head")
        .map(|(_, step)| step)
    };
    let review = select(steps.clone()).expect("the ready analyst review is offered");
    assert_eq!(review.spec_slug.as_deref(), Some("review"));
    assert_eq!(review.metadata["agent_profile"], "analyst");
    let caller = PullExecutor {
        ids: vec!["agent-analyst".into()],
        roles: vec!["platform-admin".into()],
        model: Some("opus-5-5".into()),
        model_class: Some("opus".into()),
        ..PullExecutor::default()
    };
    let demand = boss_jobs::step_executor::demanded_by(publish, review.spec_slug.as_deref());
    assert_eq!(
        caller.refusal(&review.metadata, None, "opus-5-5", &demand),
        None,
        "an eligible analyst can take the offered review"
    );
    let outside_authority = PullExecutor {
        roles: Vec::new(),
        ..caller
    };
    assert!(
        outside_authority
            .refusal(&review.metadata, None, "opus-5-5", &demand)
            .is_some(),
        "being routed to a station adds no platform-admin authority"
    );

    let mut human_review = steps.clone();
    human_review[step_index("review")].metadata["human_only"] = json!(true);
    assert!(
        select(human_review).is_none(),
        "a human marker fences the route"
    );

    steps[step_index("review")].status = StepStatus::Completed;
    reevaluate(publish, &mut steps, &subject, &job_metadata);
    let approval = &steps[step_index("approve")];
    assert_eq!(approval.status, StepStatus::Ready);
    assert_eq!(approval.kind, "sign-off");
    assert!(boss_jobs::human_only::declared(&approval.metadata));
    assert!(approval.assurance_required.is_some());
    assert!(
        select(steps).is_none(),
        "the ready passkey approval stays outside this route"
    );
}

#[test]
fn every_platform_station_uses_automatic_route_placement() {
    let rows = bundle();
    assert!(!rows.is_empty(), "the bundle holds stations");
    for station in rows {
        assert!(
            station.floor.is_none(),
            "automatic route placement remains the default"
        );
    }
}

/// One station per file, and the file is named for it, so `ls` answers
/// "which stations does a deployment seed".
#[test]
fn the_bundle_is_one_file_per_station() {
    let dir = Path::new(platform_stations_path());
    let files = bundle_files(dir).expect("the bundle directory lists its station files");
    assert!(!files.is_empty(), "an empty bundle would prove nothing");
    for file in &files {
        let stem = file
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("a station file has a UTF-8 stem");
        let rows = load_stations(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let names: Vec<&str> = rows.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [stem],
            "{} holds exactly its own station",
            file.display()
        );
    }
    let mut names: Vec<String> = bundle().into_iter().map(|s| s.name).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "admission",
            "algedonic",
            "architecture",
            "build",
            "checks",
            "converge",
            "deploy",
            "design-decided",
            "design-recorded",
            "design-review",
            "development",
            "drafting",
            "edge",
            "engineering",
            "estate",
            "finance",
            "folding",
            "forge",
            "forge-ci",
            "gates",
            "landed-review",
            "loading-dock",
            "maintenance",
            "me",
            "mirror-publish-review",
            "my-watchlist",
            "operations",
            "probe-shed",
            "q.platform-admin.task",
            "repair",
            "review",
            "vault",
        ],
        "the five platform stations the migrations seeded, plus `design-decided` \
         (declared here only, 2026-09-24, backlog 08372fdb), `landed-review` \
         (2026-10-09, backlog bd331d38), `gates` (2026-11-03, item 0a78f8f8) and \
         the converge's three, `deploy`, `converge` and `probe-shed` (2026-11-05, \
         backlog 364b27a3), `forge-ci` (2026-11-05, backlog c9b9bacc), the station \
         tree's root, departments and standing rooms (2026-11-06, backlog 3f58c823), \
         the `build` station under engineering (2026-11-09, backlog b5c815e4), \
         `finance` and the stage stations `design`, `review` and `maintenance` \
         (2026-11-10, design c0ae096f, backlog 599fec3e), less `executive`, \
         dissolved into the root (design 2910ec3d, backlog 878fd1e7), `me`, the \
         person's own station (design 01fa5bdf, backlog 5cb56bb3), `drafting`, \
         the backlog's draft-design queue under design (2026-11-27, backlog \
         c4ab4e11), `folding`, the designs waiting for their fold (2026-11-28, \
         backlog 84d94505), Engineering's `admission` (design 187ab077, \
         item 00fa31bf), the mirror's explicit analyst review queue \
         (2026-11-29, backlog 8132a435), Engineering's `development`, where \
         code changes (design d3870570, backlog b6c74d34), Engineering's `checks`, \
         the shared check lane's host and cores (design 71deb9bf, item 0ce148fc), \
         the `design-recorded` view (8e2d8f18), \
         and no other"
    );
}

// ---------------------------------------------------------------------------
// Equipment — the factory taxonomy's M2 (item 0a78f8f8, design 4348b857)
// ---------------------------------------------------------------------------

/// The equipment stations, as decided. The first two on the item
/// (`decided_2026_11_03`): the dock, operated by the train conductor
/// with ONE bay because one train boards at a time (Q1: the batch kind
/// became equipment), and the gates, operated by the gate runner with
/// the bays that are the gate capacity. Then the converge's three
/// (design ccfe87ff, question converge-stations, 2026-11-05; backlog
/// 364b27a3), each with one bay and its reason in its own file: the
/// deploy, the converge and the probe shed. Then the forge's CI runner
/// (backlog c9b9bacc), one bay because the forge has one runner slot,
/// the station whose stock disk:ci-workspaces is. Every other platform
/// station is generic and declares neither field.
#[test]
fn the_dock_the_gates_and_the_converges_three_are_equipment_and_every_other_station_is_generic() {
    let mut equipment: Vec<(String, Option<String>, Option<i32>)> = bundle()
        .into_iter()
        .filter(|s| s.kind == boss_jobs::StationKind::Equipment)
        .map(|s| (s.name, s.automaton, s.bays))
        .collect();
    equipment.sort();
    let row = |name: &str, automaton: &str, bays: i32| {
        (name.to_string(), Some(automaton.to_string()), Some(bays))
    };
    assert_eq!(
        equipment,
        vec![
            row("converge", "automation:train-conductor", 1),
            row("deploy", "automation:cluster-deploy-runner", 1),
            row("forge-ci", "automation:forge-actions-runner", 1),
            // w-1's three and w-4's two since gates v16 (backlog c5bb354b).
            row("gates", "automation:gate-runner", 5),
            row("loading-dock", "automation:train-conductor", 1),
            row("probe-shed", "automation:ops-runner", 1),
        ]
    );
    for s in bundle() {
        if s.kind != boss_jobs::StationKind::Equipment {
            assert_eq!((&s.automaton, s.bays), (&None, None), "{}", s.name);
        }
    }
}

/// An equipment station's automaton is a REGISTERED one: the id it
/// names is a row of `infra/platform/automations/`, the registry of
/// what may sign as an automation. A parse alone would admit a typo
/// that operates nothing. Asked through the one function the publish
/// door and the platform seed ask (backlog d0cf2cdc), not a copy of it.
#[test]
fn every_equipment_automaton_is_a_registered_automation() {
    let registered: Vec<String> = boss_jobs::agents::automations::load_automations_dir(Path::new(
        boss_jobs::agents::automations::platform_automations_path(),
    ))
    .expect("the platform automations bundle loads")
    .into_iter()
    .map(|a| a.id)
    .collect();
    let rows = bundle();
    assert!(
        rows.iter().any(|s| s.automaton.is_some()),
        "the bundle declares equipment, so the pin judges something"
    );
    let problems = boss_jobs::stations::validate_station_automatons(&rows, &registered);
    assert!(
        problems.is_empty(),
        "{}",
        problems
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// THE GATE CAPACITY HAS ONE HOME (CLAUDE.md §9a). It is the `gates`
/// row's `bays`, and the delivery policy that held it as
/// `gate_max_concurrent` until v11 declares no such key any more — the
/// loader refuses an unknown key, so a file that kept it would not load.
#[test]
fn the_gate_capacity_is_the_gates_rows_bays() {
    let gates = station(boss_jobs::stations::GATES_STATION);
    assert_eq!(gates.kind, boss_jobs::StationKind::Equipment);
    // Three since 2026-11-07 (backlog a082371d, design 121f44a1 D2):
    // the Micron gate volume took the I/O bound away. Four since gates
    // v11 (design f0a10a23 car 5): w-4's one bay beside w-1's three. Five
    // since gates v16 (backlog c5bb354b): w-4 runs two.
    assert_eq!(gates.bays, Some(5));
    assert_eq!(gates.predicate.kind.as_deref(), Some("gate-run"));
    assert_eq!(gates.predicate.status, Some(JobStatus::Open));
    let policy = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../infra/platform/delivery-policy/train-conductor.toml"),
    )
    .expect("the delivery policy bundle reads");
    assert!(
        !policy
            .lines()
            .any(|l| l.trim_start().starts_with("gate_max_concurrent")),
        "the delivery policy no longer declares the gate capacity — it is bays:gates"
    );
}

/// The one compiled fallback a reader uses when the gates row cannot be
/// read is the row's own number — a fallback, never a second policy.
#[test]
fn the_compiled_gate_bays_are_the_gates_rows() {
    assert_eq!(
        station(boss_jobs::stations::GATES_STATION).bays,
        Some(boss_jobs::stations::COMPILED_GATE_BAYS),
        "infra/platform/stations/gates.toml `bays` and \
         boss_jobs::stations::COMPILED_GATE_BAYS drifted: move them together"
    );
}

/// The gates row's text, as authored.
fn gates_toml() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../infra/platform/stations/gates.toml"),
    )
    .expect("gates.toml reads")
}

/// One more gate host, appended to the gates row's text. It carries no
/// share of its node: that is the row's `host:<node>` allocation, which
/// [`allocate`] adds. A shared-scratch host declares its floor (car 4);
/// the values here are a fixture's, not w-4's.
fn with_host(text: &str, node: &str, bays: i32) -> String {
    format!(
        "{text}\n[[station.gate_hosts]]\nnode = \"{node}\"\nclaim = \"gate-{node}\"\n\
         bays = {bays}\ndisk = \"shared-scratch\"\nmin_free_gb = 1\nkeep_free_pct = 1\n"
    )
}

/// A SHARED-SCRATCH HOST DECLARES ITS FLOOR (design f0a10a23 D4, car 4;
/// backlog 739d417d). A gate on a disk it shares with builds starts only
/// above `min_free_gb` plus `keep_free_pct` of the disk, and those two
/// numbers live on the host row — never typed in the runner (backlog
/// 33fbff95). So the loader refuses a shared-scratch host missing either,
/// a `keep_free_pct` of 100 or more (no disk is ever that free), and
/// either field on a dedicated host, where nothing reads them (the gate
/// drive is the gate's alone, and gate.sh's own floor rules it).
#[test]
fn a_shared_scratch_gate_host_declares_its_floor() {
    let text = gates_toml();
    let two = allocate(&with_host(&text, "w-9", 1), "w-9", 5);
    boss_jobs::seed_loader::parse_stations(&two, "with a floor")
        .expect("a shared-scratch host with both floor fields loads");
    let parse = |t: &str| {
        boss_jobs::seed_loader::parse_stations(t, "case")
            .expect_err("refused")
            .to_string()
    };
    for (drop, other) in [
        ("min_free_gb", "keep_free_pct"),
        ("keep_free_pct", "min_free_gb"),
    ] {
        let without = two.replacen(&format!("{drop} = 1\n"), "", 1);
        assert_ne!(without, two, "the fixture dropped `{drop}`");
        let err = parse(&without);
        assert!(
            err.contains("w-9") && err.contains(drop) && err.contains("shared-scratch"),
            "a shared-scratch host without `{drop}` (with `{other}`): {err}"
        );
    }
    let err = parse(&two.replacen("keep_free_pct = 1\n", "keep_free_pct = 100\n", 1));
    assert!(
        err.contains("w-9") && err.contains("keep_free_pct"),
        "{err}"
    );
    for line in ["min_free_gb = 12", "keep_free_pct = 50"] {
        let err = parse(&in_w1_host(&text, line));
        assert!(
            err.contains("w-1") && err.contains("dedicated"),
            "{line} on the dedicated host: {err}"
        );
    }
}

/// The gates row's text with `host:<node>` added to its allocation.
fn allocate(text: &str, node: &str, vcpu: u32) -> String {
    let line = text
        .lines()
        .find(|l| l.starts_with("allocation = { ") && l.ends_with(" }"))
        .expect("the gates row has a one-line allocation");
    let grown = format!(
        "{}, \"host:{node}\" = {vcpu} }}",
        line.strip_suffix(" }").expect("it ends the table")
    );
    text.replacen(line, &grown, 1)
}

/// The one `<key><sep><whole number>` line of `text`, read as a number.
fn the_one_number(text: &str, rel: &str, key: &str) -> i64 {
    let found: Vec<i64> = text
        .lines()
        .map(str::trim)
        .filter_map(|l| l.strip_prefix(key))
        .map(|v| {
            v.trim()
                .parse()
                .unwrap_or_else(|e| panic!("{rel}: {key}{v}: {e}"))
        })
        .collect();
    assert_eq!(found.len(), 1, "{rel} declares {key} once: {found:?}");
    found[0]
}

/// A SHARED-SCRATCH HOST'S FLOOR IS READ FROM WHERE IT IS DECLARED
/// (design f0a10a23 D4, car 5; backlog d20e2f1f). The host row is the
/// floor's one home for the runner (car 4), but its two numbers are
/// another file's: `min_free_gb` is the gate floor GATE_MIN_FREE_GB of
/// infra/build-floor.env, and `keep_free_pct` the free share the node's
/// kubelet image GC keeps — 100 minus `imageGCHighThresholdPercent` in its
/// Talos patch (50% used on w-4) — which is the larger of the two shares
/// D4 names: Longhorn's storage-minimal-available-percentage is 25, a live
/// setting no file in this tree declares, so it cannot be read here; it is
/// below the kubelet's half while the patch keeps 50. Retyped, either
/// would drift from its source silently; here it cannot.
#[test]
fn a_shared_scratch_hosts_floor_is_read_from_where_it_is_declared() {
    let floor_env = "infra/build-floor.env";
    let gate_min_free_gb = the_one_number(&repo_file(floor_env), floor_env, "GATE_MIN_FREE_GB=");
    let mut shared = 0;
    for host in authored_hosts(&gates_toml()) {
        if host["disk"].as_str() != Some("shared-scratch") {
            continue;
        }
        shared += 1;
        let node = host["node"].as_str().expect("a host names its node");
        let patch = format!("infra/cluster/talos/patches/{node}.yaml");
        let gc_high = the_one_number(&repo_file(&patch), &patch, "imageGCHighThresholdPercent:");
        assert_eq!(
            host["min_free_gb"].as_integer(),
            Some(gate_min_free_gb),
            "{node}'s min_free_gb is {floor_env}'s GATE_MIN_FREE_GB"
        );
        assert_eq!(
            host["keep_free_pct"].as_integer(),
            Some(100 - gc_high),
            "{node}'s keep_free_pct is the share {patch}'s image GC keeps free"
        );
    }
    assert_eq!(shared, 1, "w-4 is the one shared-scratch host (car 5)");
}

/// The authored gates row's host rows, as TOML tables.
fn authored_hosts(text: &str) -> Vec<toml::Table> {
    let raw: toml::Value = toml::from_str(text).expect("gates.toml is TOML");
    raw["station"][0]["gate_hosts"]
        .as_array()
        .expect("the gates row declares gate_hosts")
        .iter()
        .map(|h| h.as_table().expect("a host row is a table").clone())
        .collect()
}

/// A repo file's text.
fn repo_file(rel: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join(rel),
    )
    .unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// Where a gate host's claim is declared: the converged gate volumes file.
const GATE_VOLUMES: &str = "infra/cluster/manifests/gate-seed-local.yaml";

/// The documents of [`GATE_VOLUMES`].
fn gate_volume_docs() -> Vec<serde_json::Value> {
    use serde::Deserialize;
    yaml_serde::Deserializer::from_str(&repo_file(GATE_VOLUMES))
        .map(|d| {
            serde_json::Value::deserialize(d).unwrap_or_else(|e| panic!("{GATE_VOLUMES}: {e}"))
        })
        .collect()
}

/// Whether `claim` is a PersistentVolumeClaim in boss-dev in `docs`, bound
/// by `volumeName` to a PersistentVolume whose claimRef names it back and
/// whose node affinity is `node` alone; else what is missing.
fn claim_on_node(docs: &[serde_json::Value], node: &str, claim: &str) -> Result<(), String> {
    let of_kind = |kind: &str, name: &str| {
        docs.iter()
            .find(|d| d["kind"] == kind && d["metadata"]["name"] == name)
    };
    let pvc = of_kind("PersistentVolumeClaim", claim)
        .ok_or_else(|| format!("{GATE_VOLUMES} declares no claim `{claim}` for {node}'s gates"))?;
    if pvc["metadata"]["namespace"] != "boss-dev" {
        return Err(format!("claim `{claim}` is not in boss-dev"));
    }
    let volume = pvc["spec"]["volumeName"]
        .as_str()
        .ok_or_else(|| format!("claim `{claim}` binds no volume by name"))?;
    let pv = of_kind("PersistentVolume", volume)
        .ok_or_else(|| format!("{GATE_VOLUMES} declares no volume `{volume}` for `{claim}`"))?;
    if (
        &pv["spec"]["claimRef"]["namespace"],
        &pv["spec"]["claimRef"]["name"],
    ) != (&serde_json::json!("boss-dev"), &serde_json::json!(claim))
    {
        return Err(format!("volume `{volume}` does not name `{claim}` back"));
    }
    let affinity = serde_json::json!([{"matchExpressions": [
        {"key": "kubernetes.io/hostname", "operator": "In", "values": [node]}]}]);
    if pv["spec"]["nodeAffinity"]["required"]["nodeSelectorTerms"] != affinity {
        return Err(format!("volume `{volume}` is not {node}'s alone"));
    }
    Ok(())
}

/// EVERY GATE HOST'S CLAIM IS DECLARED, ON ITS NODE (design f0a10a23 D2,
/// car 2; review f5092a61 F2, written by car 5's builder and moved here).
/// Car 2 makes a host row's `node` and `claim` load-bearing: the launcher
/// binds every gate it sends to that node with a required hostname match
/// and mounts that claim, and nothing creates the claim but the converged
/// [`GATE_VOLUMES`]. A row naming a claim the file does not declare, or a
/// claim whose local volume is on another node, would leave each of its
/// gates Pending (unscheduled, so never judged too long) while it holds a
/// bay until the Job's deadline. So each host's claim is a claim in
/// boss-dev there, bound by name to a local volume that names it back and
/// whose node affinity is that host's node alone (CLAUDE.md §9a: a fact
/// that lives twice gets an equality test). With this pin a host row
/// cannot board ahead of its volume.
#[test]
fn every_gate_hosts_claim_is_declared_on_its_node() {
    let docs = gate_volume_docs();
    let hosts = authored_hosts(&gates_toml());
    assert!(!hosts.is_empty(), "the gates row declares a host");
    for host in hosts {
        let node = host["node"].as_str().expect("a host names its node");
        let claim = host["claim"].as_str().expect("a host names its claim");
        if let Err(e) = claim_on_node(&docs, node, claim) {
            panic!("gate host {node}: {e}");
        }
    }
    // The pin refuses what review f5092a61 F2 named: a claim no manifest
    // declares, and a declared claim whose volume is another node's.
    let missing = claim_on_node(&docs, "w-9", "gate-w-9").expect_err("gate-w-9 is undeclared");
    assert!(
        missing.contains("declares no claim `gate-w-9`"),
        "{missing}"
    );
    let elsewhere = claim_on_node(&docs, "w-4", "gate").expect_err("claim gate is w-1's");
    assert!(elsewhere.contains("is not w-4's alone"), "{elsewhere}");
}

/// The gates row's text with `key = value` added to w-1's host row.
fn in_w1_host(text: &str, line: &str) -> String {
    let anchor = "disk = \"dedicated\"\n";
    assert!(text.contains(anchor), "w-1's host row is dedicated");
    text.replacen(anchor, &format!("{anchor}{line}\n"), 1)
}

/// A GATE BAY IS A NODE'S (design f0a10a23 D1, backlog 739d417d): the
/// gates row declares one `gate_hosts` row per node that may run gates,
/// and its `bays` and `capacity` are DERIVED as the sum of the hosts'
/// bays — never typed (David's rule of 2026-12-08, backlog 33fbff95: a
/// hard-coded value becomes data). The authored row carries neither key.
/// Car 1 derived today's three from w-1 alone; car 5 (backlog d20e2f1f)
/// activated w-4 on its scratch filesystem, and it runs two bays since
/// gates v16 (backlog c5bb354b), so the derived count is five, and the row
/// allocates w-4 what two gate pods ask.
#[test]
fn the_gates_bays_are_the_sum_of_its_gate_hosts() {
    let text = gates_toml();
    let raw: toml::Value = toml::from_str(&text).expect("gates.toml is TOML");
    let row = &raw["station"][0];
    assert!(
        row.get("bays").is_none() && row.get("capacity").is_none(),
        "the gates row types no bays or capacity; they are its hosts' sum"
    );
    let hosts = authored_hosts(&text);
    let shape: Vec<_> = hosts
        .iter()
        .map(|h| {
            (
                h["node"].as_str().unwrap_or("?"),
                h["claim"].as_str().unwrap_or("?"),
                h["bays"].as_integer().unwrap_or(0),
                h["disk"].as_str().unwrap_or("?"),
            )
        })
        .collect();
    // w-1 first, so it is tried first on a tie (D3): w-4's bay is
    // overflow, and builds keep w-4's disk unless gates are queued. The
    // seed is `seed/` on claim `gate` since 2026-09-30 (52ea56ac); the
    // `gate-seed` claim was retired 2026-10-10 (1f13b894), so a host row
    // names the one claim the runner mounts and no seed claim.
    assert_eq!(
        shape,
        [
            ("w-1", "gate", 3, "dedicated"),
            ("w-4", "gate-w-4", 2, "shared-scratch")
        ]
    );
    // ONE HOME FOR A HOST'S SHARE (CLAUDE.md §9a): a host's vCPU are the
    // row's `host:<node>` allocation, so no host row restates a `vcpu`.
    for host in &hosts {
        assert!(
            !host.contains_key("seed_claim") && !host.contains_key("vcpu"),
            "a host row names no seed claim and restates no vCPU: {host:?}"
        );
    }
    assert_eq!(
        row["allocation"]
            .get("host:w-4")
            .and_then(toml::Value::as_integer),
        Some(9),
        "w-4's two bays hold 9 vCPU of w-4, two gate pods at 4.25"
    );

    let gates = station(boss_jobs::stations::GATES_STATION);
    assert_eq!((gates.bays, gates.capacity), (Some(5), Some(5)));

    // A further host adds its bays to both.
    let three = boss_jobs::seed_loader::parse_stations(
        &allocate(&with_host(&text, "w-9", 1), "w-9", 5),
        "three hosts",
    )
    .expect("a row with three gate hosts loads");
    assert_eq!((three[0].bays, three[0].capacity), (Some(6), Some(6)));
}

/// What the derivation refuses, each by name: a typed `bays` or
/// `capacity` beside the hosts (two homes for one number), a node
/// declared twice, a host with no bay, a host with no claim, and a host
/// whose node the row allocates nothing of.
#[test]
fn a_gates_row_refuses_a_typed_count_a_twice_declared_node_and_an_empty_host() {
    let text = gates_toml();
    let parse = |t: &str| {
        boss_jobs::seed_loader::parse_stations(t, "case")
            .expect_err("refused")
            .to_string()
    };
    for typed_line in ["bays = 3", "capacity = 3"] {
        let typed = text.replacen(
            "kind = \"equipment\"\n",
            &format!("kind = \"equipment\"\n{typed_line}\n"),
            1,
        );
        assert_ne!(typed, text, "the fixture inserted `{typed_line}`");
        let err = parse(&typed);
        assert!(
            err.contains("derived") && err.contains("gate_hosts"),
            "{typed_line}: {err}"
        );
    }

    let err = parse(&with_host(&text, "w-1", 1));
    assert!(err.contains("w-1") && err.contains("twice"), "{err}");

    let err = parse(&allocate(&with_host(&text, "w-9", 0), "w-9", 5));
    assert!(
        err.contains("w-9") && err.contains("at least one bay"),
        "{err}"
    );

    let blank = allocate(&with_host(&text, "w-9", 1), "w-9", 5).replacen(
        "claim = \"gate-w-9\"",
        "claim = \" \"",
        1,
    );
    let err = parse(&blank);
    assert!(err.contains("w-9") && err.contains("no claim"), "{err}");

    // A host's share of its node is the row's `host:<node>` allocation,
    // its one home: a host the row allocates nothing of — absent or
    // zero — holds no share to run a bay on.
    let err = parse(&with_host(&text, "w-9", 1));
    assert!(err.contains("w-9") && err.contains("host:w-9"), "{err}");
    let err = parse(&allocate(&with_host(&text, "w-9", 1), "w-9", 0));
    assert!(err.contains("w-9") && err.contains("host:w-9"), "{err}");

    // The authored w-1 row itself at a zero share (review 6da577f2): the
    // shape a recorded proof once derived three bays from, refused here
    // as the car's probe now refuses it.
    let zero = text
        .lines()
        .map(|l| {
            if l.starts_with("allocation = { \"host:w-1\" = ") {
                "allocation = { \"host:w-1\" = 0 }"
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(
        zero,
        text.lines().collect::<Vec<_>>().join("\n"),
        "the fixture zeroed w-1's allocation line"
    );
    let err = parse(&zero);
    assert!(err.contains("w-1") && err.contains("host:w-1"), "{err}");
}

/// The host row restates neither a retired seed claim nor its node's
/// share. `seed_claim` named `gate-seed`, a claim retired on 2026-10-10
/// (backlog 1f13b894) that car 2 would have mounted on every w-1 gate;
/// `vcpu` restated the row's `host:<node>` allocation and only a comment
/// held the two equal (CLAUDE.md §9a). Both are collapsed: the loader
/// refuses either key as unknown, so a second home cannot come back.
#[test]
fn a_gate_host_names_no_seed_claim_and_restates_no_vcpu() {
    let text = gates_toml();
    for line in ["seed_claim = \"gate-seed\"", "vcpu = 7"] {
        let key = line.split(' ').next().expect("a key");
        let err = boss_jobs::seed_loader::parse_stations(&in_w1_host(&text, line), "case")
            .expect_err("refused")
            .to_string();
        assert!(
            err.contains(&format!("unknown field `{key}`")),
            "{line}: {err}"
        );
    }
}

/// Pass item 4 of design ccfe87ff (backlog 1bb8c479): the pin. Every
/// edge a platform station declares — a route a packet takes next —
/// names an active row of this bundle, judged by the same check the seed
/// runs before any publish. And at least one station declares one, so
/// the floor's layout has a route to read and this pin is not vacuous.
#[test]
fn every_edge_a_platform_station_declares_names_a_declared_station() {
    let stations = bundle();
    let failures = boss_jobs::stations::validate_station_edges(&stations, &stations);
    assert!(failures.is_empty(), "{failures:?}");
    assert!(
        stations.iter().any(|s| !s.edges.is_empty()),
        "no platform station declares where its packets go next"
    );
}

/// The refusal names the station that declares the edge and the station
/// it could not find, and a retired row is not a station an edge may
/// name.
#[test]
fn an_edge_to_a_station_no_active_row_declares_is_refused_naming_both() {
    let with_edge = |to: &str| {
        let mut stations = bundle();
        let gates = stations
            .iter_mut()
            .find(|s| s.name == "gates")
            .expect("the gates row");
        gates.edges = vec![to.to_string()];
        stations
    };
    let judged = |stations: &[StationSpec]| -> Vec<String> {
        boss_jobs::stations::validate_station_edges(stations, stations)
            .iter()
            .map(ToString::to_string)
            .collect()
    };
    assert!(
        judged(&with_edge("loading-dock")).is_empty(),
        "loading-dock is a declared station"
    );
    let failures = judged(&with_edge("no-such-station"));
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(
        failures[0].contains("[gates]") && failures[0].contains("`no-such-station`"),
        "{}",
        failures[0]
    );
    let retired: Vec<StationSpec> = with_edge("loading-dock")
        .into_iter()
        .map(|mut s| {
            if s.name == "loading-dock" {
                s.status = boss_jobs::registry::WorkflowStatus::Retired;
            }
            s
        })
        .collect();
    assert!(
        judged(&retired)
            .iter()
            .any(|f| f.contains("[gates]") && f.contains("`loading-dock`")),
        "a retired station row does not count"
    );
}

/// Backlog 277df300 (design 09bf454d R1, as David amended it on
/// 2026-12-01): the gates, the factory's constraint, declare the most work
/// their feed may hold, and build declares that it feeds them. The feeds of
/// the bundle are judged by the check the seed runs before any publish.
///
/// Backlog 98a38ff6 (David's decision of 2026-12-05 00:11Z): the review
/// station declares its seats, as `capacity`, and a WIP target, as its
/// `feed_limit`, which nothing feeds, so its depth alone is judged.
///
/// The gates' number itself is not pinned: `boss station publish` moves it
/// without a car, and the row is brought level after (backlog 2e49ef93).
#[test]
fn the_gates_declare_a_feed_limit_and_build_feeds_them() {
    let stations = bundle();
    let of = |name: &str| {
        let s = stations
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("the bundle declares `{name}`"));
        (s.feed_limit, s.feeds.clone())
    };
    assert!(of("gates").0.is_some(), "the gates declare a feed limit");
    assert_eq!(of("gates").1, Vec::<String>::new());
    assert_eq!(of("build"), (None, vec!["gates".to_string()]));
    assert_eq!(of("review"), (Some(6), vec![]));
    let review = stations.iter().find(|s| s.name == "review").unwrap();
    assert_eq!(review.capacity, Some(3), "the review station's seats");
    let declaring: Vec<&str> = stations
        .iter()
        .filter(|s| s.feed_limit.is_some() || !s.feeds.is_empty())
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(
        declaring.len(),
        3,
        "no other row declares one: {declaring:?}"
    );
    assert_eq!(
        boss_jobs::stations::validate_station_feeds(&stations, &stations),
        Vec::new()
    );
}

/// Backlog f70c4726 (David, 2026-12-05T00:11Z): the gates' row names
/// what its feed counts, on one line, and that line is the parts the
/// counter counts, in its order (`station_feed::FEED_PARTS`). A part added
/// to the count without the row, or to the row without the count, fails
/// here.
#[test]
fn the_gates_row_names_the_parts_its_feed_counts() {
    let file = std::path::Path::new(platform_stations_path()).join("gates.toml");
    let text = std::fs::read_to_string(&file).expect("read the gates row");
    let line = format!(
        "# The feed counts: {}.",
        boss_jobs::station_feed::FEED_PARTS.join(" + ")
    );
    let named: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("# The feed counts:"))
        .collect();
    assert_eq!(named, [line.as_str()], "{}", file.display());
}

fn platform_workflows() -> Vec<boss_jobs::registry::WorkflowSpec> {
    boss_jobs::seed_loader::load_workflows(
        boss_testing::repo_root().join("infra/platform/workflows"),
    )
    .expect("the workflow bundle loads")
}

/// Backlog 11fb5155 (design 5704c7dc): the dock declares the two steps
/// that record its crossings, the ones the yard's borders count, and no
/// other row does. The seed's own two questions pass on the bundle.
#[test]
fn the_dock_alone_declares_its_crossing_marks() {
    use boss_jobs::stations::{validate_flow_mark_steps, validate_station_flow_marks};
    let stations = bundle();
    let declaring: Vec<&str> = stations
        .iter()
        .filter(|s| s.flow.is_some())
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(declaring, ["loading-dock"]);
    let dock = stations
        .iter()
        .find(|s| s.name == "loading-dock")
        .expect("the dock row");
    assert_eq!(
        serde_json::to_value(&dock.flow).unwrap(),
        serde_json::json!({
            "arrived": {"kind": "ship-a-change", "step": "gate"},
            "departed": {"kind": "pr-train", "step": "collect", "each": "boarded_jobs",
                         "closed_outcome_in": ["arrived"]},
        })
    );
    let workflows = platform_workflows();
    assert_eq!(validate_flow_mark_steps(&stations, &workflows), Vec::new());
    assert_eq!(
        validate_station_flow_marks(&stations, &stations),
        Vec::new()
    );
}

/// A kind, a step or a closing outcome no workflow declares is refused,
/// naming the station, the mark and the word: a renamed step would
/// otherwise read as a station nothing crosses.
#[test]
fn a_mark_naming_what_no_workflow_declares_is_refused() {
    let workflows = platform_workflows();
    for (path, field, says) in [
        ("/arrived/kind", "flow.arrived", "kind `renamed`"),
        ("/arrived/step", "flow.arrived", "step `renamed`"),
        ("/departed/kind", "flow.departed", "kind `renamed`"),
        ("/departed/step", "flow.departed", "step `renamed`"),
        (
            "/departed/closed_outcome_in/0",
            "flow.departed",
            "outcome `renamed`",
        ),
    ] {
        let mut stations = bundle();
        let dock = stations
            .iter_mut()
            .find(|s| s.name == "loading-dock")
            .expect("the dock row");
        let mut marks = serde_json::to_value(&dock.flow).unwrap();
        *marks.pointer_mut(path).expect("the mark") = "renamed".into();
        dock.flow = serde_json::from_value(marks).unwrap();
        let problems = boss_jobs::stations::validate_flow_mark_steps(&stations, &workflows);
        assert_eq!(problems.len(), 1, "{path}: {problems:?}");
        assert_eq!(
            (problems[0].station.as_str(), problems[0].field.as_str()),
            ("loading-dock", field)
        );
        assert!(problems[0].reason.contains(says), "{path}: {problems:?}");
    }
}

/// Marks and a subtree do not stand on one station: a group counts the
/// distinct steps of what stands in it, and a crossing is not a step. The
/// seed refuses the pair, and the live door refuses whichever of the two
/// rows would make it; a retired child stands nowhere.
#[test]
fn marks_on_a_station_that_holds_stations_are_refused() {
    use boss_jobs::stations::{gate_publish, validate_station_flow_marks};
    let mut stations = bundle();
    let at = |stations: &[StationSpec], name: &str| {
        stations.iter().position(|s| s.name == name).expect(name)
    };
    let dock = at(&stations, "loading-dock");
    let child = at(&stations, "probe-shed");
    let before = stations.clone();
    stations[child].parent = stations[dock].id.clone();
    let problems = validate_station_flow_marks(&stations, &stations);
    let named: Vec<&str> = problems.iter().map(|p| p.station.as_str()).collect();
    assert_eq!(
        named.len(),
        2,
        "once from the dock and once from the child: {problems:?}"
    );
    assert!(
        named.contains(&"loading-dock") && named.contains(&"probe-shed"),
        "{named:?}"
    );
    for p in &problems {
        assert_eq!(p.field, "flow");
        assert!(
            p.reason.contains("`loading-dock`") && p.reason.contains("`probe-shed`"),
            "{p:?}"
        );
    }
    // The live door, on the child moved under the dock and on the dock
    // published over a child already there.
    let refused = |spec: &StationSpec, active: &[StationSpec]| -> Vec<String> {
        gate_publish(spec, active, &[])
            .err()
            .unwrap_or_default()
            .iter()
            .filter(|p| p.field == "flow")
            .map(|p| p.station.clone())
            .collect()
    };
    let mut placed = stations[child].clone();
    placed.placement = None;
    assert_eq!(refused(&placed, &before), ["probe-shed"]);
    assert_eq!(refused(&stations[dock], &stations), ["loading-dock"]);
    assert_eq!(refused(&before[dock], &before), Vec::<String>::new());
    let mut unmarked = stations.clone();
    unmarked[dock].flow = None;
    assert_eq!(refused(&placed, &unmarked), Vec::<String>::new());
    stations[child].status = boss_jobs::registry::WorkflowStatus::Retired;
    assert_eq!(
        refused(&stations[dock], &stations),
        Vec::<String>::new(),
        "a retired station stands nowhere"
    );
}

/// A row file says its stillness bound as the wire does (backlog
/// f54fa212), and a key no floor reads is refused, not dropped.
#[test]
fn a_row_file_declares_its_still_bound() {
    let with = |bound: &str| {
        boss_jobs::seed_loader::parse_stations(
            &format!(
                "[[station]]\nname = \"press\"\nversion = 1\nstatus = \"active\"\n\
                 title = \"Press\"\nkind = \"group\"\nid = \"press-id\"\nmode = \"standing\"\n\
                 predicate = {{ tags_any = [\"station:press\"] }}\nstill_bound = {bound}\n"
            ),
            "fixture",
        )
    };
    let rows = with("{ waiting_hours = 72, held_hours = 8 }").expect("a declared bound parses");
    assert_eq!(
        serde_json::to_value(&rows[0]).unwrap()["still_bound"],
        serde_json::json!({"waiting_hours": 72, "held_hours": 8})
    );
    assert!(with("{ waiting_days = 3 }").is_err());
    assert!(with("{ waiting_hours = 0 }").is_err());
}

/// The wait before a gate request may move is data on the gates row (design
/// ba7d80d1, backlog 7fe00359), and the shipped row's is ten minutes, by the
/// measurement in gates.toml. No other station declares one. A bound the
/// lint refuses, or not a whole number, is refused.
#[test]
fn the_gates_row_says_how_long_a_request_waits_before_it_may_move() {
    let shipped = bundle();
    assert_eq!(
        shipped
            .iter()
            .filter_map(|s| Some((s.name.as_str(), s.gate_move_after_minutes?)))
            .collect::<Vec<_>>(),
        vec![("gates", 10)]
    );
    let line = "\ngate_move_after_minutes = 10\n";
    let file = std::path::Path::new(platform_stations_path()).join("gates.toml");
    let text = std::fs::read_to_string(&file).expect("read the gates row");
    let with = |bound: &str| {
        let edited = text.replace(line, &format!("\ngate_move_after_minutes = {bound}\n"));
        assert_ne!(edited, text, "the row declares it on a line of its own");
        boss_jobs::seed_loader::parse_stations(&edited, "gates.toml")
    };
    let row = &with("20").expect("a declared bound parses")[0];
    assert_eq!(
        serde_json::to_value(row).unwrap()["gate_move_after_minutes"],
        serde_json::json!(20)
    );
    for bound in ["0", "-1", "1441", "'20'", "20.5"] {
        assert!(with(bound).is_err(), "{bound}");
    }
}

/// The gates row's feed limit, and the line of gates.toml that spells it.
fn gates_feed_limit(stations: &[boss_jobs::stations::StationSpec]) -> (i32, String) {
    let limit = stations
        .iter()
        .find(|s| s.name == "gates")
        .and_then(|s| s.feed_limit)
        .expect("the gates row declares a feed limit");
    (limit, format!("\nfeed_limit = {limit}\n"))
}

/// The limit is data: another number is another number in the row, and the
/// loader refuses one the lint refuses, or one that is not a whole number,
/// naming it.
#[test]
fn a_feed_limit_is_a_whole_number_of_at_least_one_in_the_row() {
    let (limit, limit_line) = gates_feed_limit(&bundle());
    let another = limit + 1;
    let file = std::path::Path::new(platform_stations_path()).join("gates.toml");
    let text = std::fs::read_to_string(&file).expect("read the gates row");
    let with = |limit: &str| {
        let edited = text.replace(&limit_line, &format!("\nfeed_limit = {limit}\n"));
        assert_ne!(
            edited, text,
            "the row spells its limit on a line of its own"
        );
        boss_jobs::seed_loader::parse_stations(&edited, "gates.toml")
    };
    assert_eq!(
        with(&another.to_string()).expect("any limit parses")[0].feed_limit,
        Some(another)
    );
    for limit in ["0", "-1", "'6'", "6.5"] {
        let err = with(limit).expect_err("not a limit").to_string();
        assert!(
            err.contains("feed_limit") || err.contains("invalid type"),
            "{limit}: {err}"
        );
    }
}

/// Every bundled row passes the same viability gate an API publish
/// passes (`station_lint::gate_active`) and can be published as-is
/// into an empty registry at its declared version. The seed publishes
/// the Workflow bundle first, so a row declaring `admits_with` (the
/// admission station, 00fa31bf) is judged against the bundle's owner.
#[tokio::test]
async fn every_bundled_station_is_viable_and_publishable() {
    use boss_jobs::registry::WorkflowRegistry;
    let actor = boss_core::actor::ActorId::Automation("platform-workflow-seed".into());
    let now = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
    let workflows = std::sync::Arc::new(boss_jobs::registry::InMemoryWorkflows::for_fixture());
    let bundle_workflows =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the Workflow bundle parses");
    workflows
        .bootstrap_reconcile(&bundle_workflows, &actor, now)
        .await
        .expect("the Workflow bundle publishes");
    let registry = boss_jobs::stations::InMemoryStations::new().with_admission_workflows(workflows);
    for spec in bundle() {
        boss_jobs::station_lint::gate_active(&spec)
            .unwrap_or_else(|problems| panic!("{} is not viable: {problems:?}", spec.name));
        let declared = spec.version;
        let published = registry
            .publish_declared(spec, &actor, now)
            .await
            .expect("a bundle row publishes");
        assert_eq!(published.version, declared, "the declared version lands");
    }
}

/// A file that declares anything but an active row, or a version below
/// 1, is refused by the loader with the station named — a bundle row is
/// what a fresh deployment gets, and that is an active row.
#[test]
fn a_bundle_row_must_be_active_at_a_real_version() {
    let retired = "\
[[station]]
name = \"x\"
version = 1
status = \"retired\"
title = \"X\"
kind = \"group\"
[station.predicate]
kind = \"ship-a-change\"
";
    let err = boss_jobs::seed_loader::parse_stations(retired, "x.toml")
        .expect_err("a retired declaration is refused");
    assert!(err.to_string().contains("`x`"), "{err}");
    assert!(err.to_string().contains("retired"), "{err}");

    let err = boss_jobs::seed_loader::parse_stations(
        &retired
            .replace("version = 1", "version = 0")
            .replace("retired", "active"),
        "x.toml",
    )
    .expect_err("version 0 is refused");
    assert!(err.to_string().contains("version"), "{err}");

    // The deleted kind (item 0a78f8f8) is no declaration at all, and an
    // equipment row without its automaton and bays is not viable.
    let active = retired.replace("retired", "active");
    let err = boss_jobs::seed_loader::parse_stations(
        &active.replace("kind = \"group\"", "kind = \"batch\""),
        "x.toml",
    )
    .expect_err("batch is no station kind");
    assert!(err.to_string().contains("batch"), "{err}");
    let err = boss_jobs::seed_loader::parse_stations(
        &active.replace("kind = \"group\"", "kind = \"equipment\""),
        "x.toml",
    )
    .expect_err("an equipment row names its automaton and bays");
    assert!(
        err.to_string().contains("automaton") && err.to_string().contains("bays"),
        "{err}"
    );
}

/// A bundle row declares no upstream: the walk upstream is DERIVED from
/// the tree, as the parent station's page (backlog a1c0a0ff, design
/// deba3000). Seven rows hand-typed `href = "/system/yard"` and the dock
/// `/system/feedback`, both routes the IT consolidation retired on
/// 2026-08-31, so the pointer led nowhere for ten weeks and nothing read
/// it against the router. The loader refuses the key by name and says
/// where the link comes from instead.
#[test]
fn a_bundle_row_declares_no_upstream_because_the_tree_derives_it() {
    let declared = "\
[[station]]
name = \"x\"
version = 1
status = \"active\"
title = \"X\"
kind = \"group\"
[station.predicate]
kind = \"ship-a-change\"
[station.upstream]
label = \"THE YARD\"
href = \"/system/yard\"
";
    let err = boss_jobs::seed_loader::parse_stations(declared, "x.toml")
        .expect_err("a declared upstream is refused");
    let why = err.to_string();
    assert!(why.contains("`x`"), "{why}");
    assert!(why.contains("upstream") && why.contains("parent"), "{why}");

    // Every row the bundle holds parses, and so none declares one: the
    // loader refuses the whole bundle on the first that does, and
    // StationSpec has no field left to carry one (backlog d2cb38af).
    boss_jobs::seed_loader::load_stations(boss_jobs::station_seed::platform_stations_path())
        .expect("the platform station bundle parses");
}

// ---------------------------------------------------------------------------
// /it/design — IN, WORKING and OUT, as the two design stations declare them
// ---------------------------------------------------------------------------
//
// WHY (backlog 08372fdb, from page audit 79db48ae, 2026-09-23). /it/design
// rendered one station, `design-review`, whose lens asked for no steps, so
// three things were invisible: a review saved but not completed looked
// exactly like one never touched (the review step stays `ready` through a
// Save — only a `pending` step is flipped — so its answers are the only
// trace, and they live on the step); a design decided and waiting at
// `fold` vanished the moment its review completed; and nothing settled
// was shown at all — 34 designs closed on 2026-09-23 alone. These pin
// what the DATA must hand the page for each of the three, evaluated the
// way `GET /api/stations/{name}/queue` evaluates it, with no database.

use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use chrono::NaiveDate;

fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 9, d).expect("a real September day")
}

fn station(name: &str) -> StationSpec {
    bundle()
        .into_iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("the bundle declares `{name}`"))
}

/// A design-doc packet opened on `day(1)` with its review and fold steps
/// in the given states — the two steps the stations read.
fn design(review: StepStatus, fold: StepStatus) -> (Job, Vec<Step>) {
    let mut job = Job::new(
        "design-doc",
        Subject::new("custom", "boss-platform"),
        "a design",
        "agent-claude",
        Priority::Standard,
        day(1),
    );
    job.status = JobStatus::Open;
    let mut r = Step::new(job.id, "review-design", "review", 1);
    r.spec_slug = Some("review".into());
    r.status = review;
    let mut f = Step::new(job.id, "task", "fold", 2);
    f.spec_slug = Some("fold".into());
    f.status = fold;
    (job, vec![r, f])
}

fn closed_on(mut packet: (Job, Vec<Step>), on: u32) -> (Job, Vec<Step>) {
    packet.0.status = JobStatus::Closed;
    packet.0.closed_on = Some(day(on));
    packet
}

/// IN — the review queue carries its members' steps, so a row can say
/// "saved, 2 of 3 answered" from the review step's own `resolutions`
/// instead of rendering a half-made decision as an untouched one.
#[test]
fn the_review_queue_carries_the_review_step_it_is_waiting_on() {
    let spec = station("design-review");
    let lens = spec.lens.as_ref().expect("design-review declares a lens");
    assert!(
        lens.with_steps,
        "design-review must carry steps: a saved review is visible only on its step"
    );
    assert!(
        lens.panels.iter().any(|p| p == "queue") && lens.panels.iter().any(|p| p == "decided"),
        "the page renders the queue AND the decided designs: {:?}",
        lens.panels
    );

    let waiting = design(StepStatus::Ready, StepStatus::Pending);
    let id = waiting.0.id.to_string();
    let q = boss_jobs::evaluate_station(&spec, vec![waiting], day(24));
    assert_eq!(q.total, 1);
    let steps = q
        .steps
        .get(&id)
        .expect("the member's steps ride the envelope");
    assert!(
        steps
            .iter()
            .any(|s| s.spec_slug.as_deref() == Some("review")),
        "the review step is among them"
    );
}

/// WORKING and OUT — `design-decided` holds every design whose review
/// completed: open ones are at `fold` (decided, not yet landed), closed
/// ones stay for the station's terminal window and then leave. A design
/// still under review is not decided and is not held here.
#[test]
fn the_decided_station_holds_folds_in_flight_and_recently_settled_designs() {
    let spec = station("design-decided");
    let window = spec
        .terminal_window_days
        .expect("design-decided declares a terminal window — OUT is its reason to exist");
    assert!(
        spec.lens.as_ref().is_some_and(|l| l.with_steps),
        "the fold step's status and `folded_into` are what the rows show"
    );

    let under_review = design(StepStatus::Ready, StepStatus::Pending);
    let at_fold = design(StepStatus::Completed, StepStatus::Active);
    let settled = closed_on(design(StepStatus::Completed, StepStatus::Completed), 20);
    let long_gone = closed_on(
        design(StepStatus::Completed, StepStatus::Completed),
        20 - window - 1,
    );
    let (fold_id, settled_id) = (at_fold.0.id.to_string(), settled.0.id.to_string());

    let q = boss_jobs::evaluate_station(
        &spec,
        vec![under_review, at_fold, settled, long_gone],
        day(20),
    );
    let mut held: Vec<String> = q.data.iter().map(|j| j.id.to_string()).collect();
    held.sort();
    let mut want = vec![fold_id.clone(), settled_id.clone()];
    want.sort();
    assert_eq!(
        held,
        want,
        "decided = the fold in flight and the design settled inside the window; \
         not the one still under review, not the one settled {} days ago",
        window + 1
    );
    assert!(q.steps.contains_key(&fold_id) && q.steps.contains_key(&settled_id));
}

#[test]
fn the_recorded_design_station_exposes_question_free_folds_and_recent_records() {
    use StepStatus::{Active, Completed, Pending, Ready};

    let spec = station("design-recorded");
    assert!(spec.lens.as_ref().is_some_and(|lens| lens.with_steps));
    let window = spec.terminal_window_days.expect("a bounded settled view");
    let recorded = |fold| {
        let mut packet = design(Pending, fold);
        packet.0.metadata = serde_json::json!({ "no_open_questions": "true" });
        packet
    };
    let ready = recorded(Ready);
    let active = recorded(Active);
    let settled = closed_on(recorded(Completed), 20);
    let older = closed_on(recorded(Completed), 19 - window);
    let drafting = recorded(Pending);
    let reviewed = design(Completed, Active);
    let expected: std::collections::HashSet<_> = [&ready, &active, &settled]
        .into_iter()
        .map(|(job, _)| job.id)
        .collect();

    let queue = boss_jobs::evaluate_station(
        &spec,
        vec![ready, active, settled, older, drafting, reviewed],
        day(20),
    );
    assert_eq!(
        queue
            .data
            .into_iter()
            .map(|job| job.id)
            .collect::<std::collections::HashSet<_>>(),
        expected,
    );
}

// ---------------------------------------------------------------------------
// Drafting — the queue of designs nobody had drafted (backlog c4ab4e11)
// ---------------------------------------------------------------------------
//
// Measured 2026-11-26 23:10Z: 128 open backlog items stood at a ready
// `draft-design` step that no station held and no seat pulled, the oldest
// since 2026-09-21. `drafting` is the station that holds them, and the
// coordinator's written duty is the seat rule that pulls from it. This is
// the narrower first car: a station predicate matches ONE Job kind, so it
// holds backlog-item's draft-design only, and user-feedback's waits for a
// reviewed decision on how a station holds a second kind.

/// Engineering's Design station became Architecture under the same id
/// (`ecea7948`), so what counted for it still does: a packet standing
/// there by the old tag alone stays in its queue (review 9b5ff53e F2),
/// beside one that carries the new tag, and an untagged one does not.
#[test]
fn the_architecture_station_keeps_the_packets_tagged_for_design() {
    let spec = station("architecture");
    let tagged = |tag: Option<&str>| {
        let (mut job, steps) = design(StepStatus::Completed, StepStatus::Completed);
        job.tags = tag.into_iter().map(String::from).collect();
        spec.predicate.matches(&job, &steps)
    };
    assert!(tagged(Some("station:design")), "the tag it had");
    assert!(tagged(Some("station:architecture")), "the tag it has");
    assert!(!tagged(Some("station:build")));
    assert!(!tagged(None), "a container holds no other packet");
}

/// A packet of `kind` opened on `day(on)` whose `draft-design` step is in
/// `draft`, beside a `build` step in `build`, the two steps an item can
/// stand at after triage.
fn drafting_packet(
    kind: &str,
    on: u32,
    priority: Priority,
    draft: StepStatus,
    build: StepStatus,
) -> (Job, Vec<Step>) {
    let mut job = Job::new(
        kind,
        Subject::new("custom", "boss-platform"),
        "an item that wants a design",
        "agent-claude",
        priority,
        day(on),
    );
    job.status = JobStatus::Open;
    let mut d = Step::new(job.id, "task", "Draft the design", 1);
    d.spec_slug = Some("draft-design".into());
    d.status = draft;
    let mut b = Step::new(job.id, "task", "Build the change", 2);
    b.spec_slug = Some("build".into());
    b.status = build;
    (job, vec![d, b])
}

/// IN — every open backlog item whose `draft-design` is ready or being
/// drafted, urgent first and then oldest, which is the order a seat takes
/// them in. Not an item routed to build, not one whose draft is filed, not
/// one still at triage, and not user-feedback's draft-design: a station
/// predicate matches one Job kind, and widening that is a reviewed
/// decision this car does not make.
#[test]
fn the_drafting_station_holds_every_backlog_item_waiting_for_its_design() {
    use StepStatus::{Active, Completed, Pending, Ready};
    let spec = station("drafting");
    assert_eq!(
        spec.discipline,
        station("build").discipline,
        "drafting is ordered as build is: priority, then age"
    );

    let old_standard = drafting_packet("backlog-item", 2, Priority::Standard, Ready, Pending);
    let new_urgent = drafting_packet("backlog-item", 9, Priority::Urgent, Ready, Pending);
    let being_drafted = drafting_packet("backlog-item", 5, Priority::Standard, Active, Pending);
    let routed_to_build = drafting_packet("backlog-item", 1, Priority::Urgent, Pending, Ready);
    let drafted = drafting_packet("backlog-item", 1, Priority::Urgent, Completed, Pending);
    let at_triage = drafting_packet("backlog-item", 1, Priority::Urgent, Pending, Pending);
    let feedback = drafting_packet("user-feedback", 1, Priority::Urgent, Ready, Pending);
    let mut closed = drafting_packet("backlog-item", 1, Priority::Urgent, Ready, Pending);
    closed.0.status = JobStatus::Closed;
    closed.0.closed_on = Some(day(20));

    let want: Vec<String> = [&new_urgent, &old_standard, &being_drafted]
        .iter()
        .map(|p| p.0.id.to_string())
        .collect();
    let q = boss_jobs::evaluate_station(
        &spec,
        vec![
            old_standard,
            routed_to_build,
            drafted,
            at_triage,
            feedback,
            closed,
            being_drafted,
            new_urgent,
        ],
        day(20),
    );
    let held: Vec<String> = q.data.iter().map(|j| j.id.to_string()).collect();
    assert_eq!(
        held, want,
        "drafting holds the ready and active draft-design steps of open backlog \
         items, urgent first, then oldest, and nothing else"
    );
}

/// The station stands in Engineering's Architecture stage, and the step its
/// predicate names is a step the backlog-item protocol declares: a slug
/// renamed in the Workflow row would leave a station that holds nothing,
/// and an empty queue reads exactly like a drained one.
#[test]
fn the_drafting_station_stands_in_design_and_names_a_step_the_backlog_declares() {
    let spec = station("drafting");
    assert_eq!(
        spec.parent,
        station("architecture").id,
        "drafting is a queue of the Architecture stage"
    );
    assert_eq!(spec.kind, boss_jobs::stations::StationKind::Group);
    assert_eq!(spec.predicate.kind.as_deref(), Some("backlog-item"));
    assert_eq!(spec.predicate.status, Some(JobStatus::Open));
    let step = spec
        .predicate
        .step
        .as_ref()
        .expect("drafting is read off the item's step");
    assert_eq!(step.slug.as_deref(), Some("draft-design"));
    assert_eq!(step.status_in, vec![StepStatus::Ready, StepStatus::Active]);

    let flows = boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
        .expect("the platform workflow bundle parses");
    let backlog = flows
        .iter()
        .find(|w| w.kind == "backlog-item")
        .expect("the bundle declares backlog-item");
    let draft = backlog
        .steps
        .iter()
        .find(|s| s.title == "draft-design")
        .expect("backlog-item declares the draft-design step drafting reads");
    assert_eq!(
        draft.agent.as_ref().map(|a| a.profile.as_str()),
        Some("analyst"),
        "the step drafting holds is an analyst's, the run the coordinator dispatches"
    );
}

/// THE SEAT RULE. A station no seat pulls is the defect this car repairs,
/// so the pull is written where the seat reads its duty: the coordinator's
/// rules document, which `boss dispatch` briefs the coordinator with. It
/// names the station by the one door that takes from it, and this pin
/// holds the document and the station row to one name (CLAUDE.md 9a).
#[test]
fn the_coordinator_pulls_draft_runs_from_the_drafting_station_by_its_written_rule() {
    let doc = Path::new(platform_stations_path())
        .join("../documents/coordinator-rules.md")
        .canonicalize()
        .expect("the coordinator's rules document exists beside the station bundle");
    let text = std::fs::read_to_string(&doc).expect("the coordinator's rules read");
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let station = station("drafting");
    let door = format!("boss dispatch --next --station {}", station.name);
    assert!(
        flat.contains(&door),
        "{} must name the pull `{door}`",
        doc.display()
    );
    assert!(
        flat.contains("fewer than one analyst draft run"),
        "the rule states its rate: one draft run open whenever fewer than one is"
    );
}

// ---------------------------------------------------------------------------
// Folding — the fold step is the record (backlog 84d94505)
// ---------------------------------------------------------------------------

/// `folding` holds every open design whose `fold` is ready or being
/// worked — one that asked no question included, which `design-decided`
/// never holds — and nothing settled. It stands in design, where the step
/// is addressed (`at`), and the slug it names is the protocol's own.
#[test]
fn the_folding_station_holds_every_open_design_at_its_fold() {
    use StepStatus::{Active, Completed, Pending, Ready, Skipped};
    let spec = station("folding");
    let design = station("architecture");
    assert_eq!(spec.parent, design.id, "a queue of the Architecture stage");

    let flows = boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
        .expect("the platform workflow bundle parses");
    let fold = flows
        .iter()
        .find(|w| w.kind == "design-doc")
        .and_then(|w| w.steps.iter().find(|s| s.title == "fold"))
        .expect("design-doc declares the fold step folding reads");
    assert_eq!(
        fold.metadata_defaults.get("at").and_then(|v| v.as_str()),
        design.id.as_deref(),
        "the fold is worked in the stage its queue stands in"
    );

    let packet = |on: u32, review: StepStatus, fold: StepStatus| {
        let mut job = Job::new(
            "design-doc",
            Subject::new("custom", "boss-platform"),
            "a design",
            "agent-claude",
            Priority::Standard,
            day(on),
        );
        job.status = JobStatus::Open;
        let step = |slug: &str, status: StepStatus, order: i32| {
            let mut s = Step::new(job.id, "task", slug, order);
            s.spec_slug = Some(slug.into());
            s.status = status;
            s
        };
        let steps = vec![step("review", review, 1), step("fold", fold, 2)];
        (job, steps)
    };
    let decided = packet(3, Completed, Ready);
    let asked_nothing = packet(2, Skipped, Ready);
    let folding = packet(4, Completed, Active);
    let under_review = packet(1, Ready, Pending);
    let mut settled = packet(1, Completed, Completed);
    settled.0.status = JobStatus::Closed;
    settled.0.closed_on = Some(day(20));

    let want: Vec<String> = [&asked_nothing, &decided, &folding]
        .iter()
        .map(|p| p.0.id.to_string())
        .collect();
    let q = boss_jobs::evaluate_station(
        &spec,
        vec![decided, under_review, settled, folding, asked_nothing],
        day(20),
    );
    let held: Vec<String> = q.data.iter().map(|j| j.id.to_string()).collect();
    assert_eq!(held, want);
}
