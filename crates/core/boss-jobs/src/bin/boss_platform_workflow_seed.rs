//! `boss-platform-workflow-seed` — load the platform Workflow bundle
//! into the registry, inserting only what is missing.
//!
//! David, 2026-08-15: "get those protocols prioritized to be fully
//! moved into data and registry configurations. That is hunting
//! leakage between the layers too." Three of the four registries
//! carrying the operating model already seed as data; `workflows` did
//! not, and a kind that lives as a Rust literal cannot be changed
//! without a deploy — CLAUDE.md's own definition of a protocol that
//! has leaked into the substrate.
//!
//! INSERT-IF-MISSING, AND NOTHING ELSE. This is protocols-as-data Q1,
//! as David answered it: "the seed binary inserts what is missing and
//! touches nothing that exists — the same idempotent posture
//! boss-operator-baseline-seed already has ... Drift-healing goes away
//! deliberately: it is the feature that reverts operator edits."
//!
//! So this deliberately does NOT reconcile. `bootstrap_reconcile`
//! republishes the code default over any bootstrap-owned row whose body
//! drifted, which is exactly how two protocol edits were silently
//! undone on 2026-08-14 (68331085). A kind that has moved to the bundle
//! is out of `platform_workflows()` and therefore out of reconcile's
//! reach; this binary gives it a first version and then leaves it
//! alone forever.
//!
//! Publishing goes through `create_draft` + `publish` rather than an
//! INSERT, so the viability lint runs on every row exactly as it would
//! for a workflow authored in the UI. A malformed bundle fails here,
//! loudly, on the deployment that is booting — not later, on the first
//! Job that tries to use it.
//!
//! STATIONS RIDE THE SAME SEED (backlog 393d3234, consolidation H4,
//! 2026-09-18). The platform station bundle lives BESIDE the Workflow
//! bundle — `infra/platform/stations/`, found as the sibling of
//! `--seed-path` — and is published after the workflows by
//! `boss_jobs::station_seed::seed_stations`: insert-if-missing by
//! (name, version), a version bump the edit path, and a bundle row
//! that differs from the live active row of the same (name, version)
//! a REFUSAL that names the field. Deriving the directory rather than
//! adding a flag every launcher must learn is what let bootstrap-db.sh,
//! the quickstart's init.sh and the image go untouched;
//! `--stations-path` exists for a bundle that lives elsewhere. The
//! binary keeps its name because two launchers and a bootstrap invoke
//! it by name.
//!
//! STEP PLUGINS RIDE IT TOO (car 2 of the same packet). The row that
//! names a plugin's JS bundle lives in `infra/platform/step-plugins/`
//! — the sibling of `--seed-path` again, `--step-plugins-path` to
//! override — and is published after the stations by
//! `boss_jobs::step_plugin_seed::seed_step_plugins`, the same decision
//! table (`boss_jobs::bundle_seed`). The JS itself still reaches the
//! cluster as the step-plugins ConfigMap the converge runner builds
//! from `infra/step-plugins/*.js`; this binary publishes the ROW.
//!
//! CADENCE RULES RIDE IT TOO (car 3). The conductor's schedule —
//! `infra/platform/cadence/`, the sibling again, `--cadence-path` to
//! override — is published after the step plugins by
//! `boss_jobs::cadence_seed::seed_cadence_rules`, the same table. The
//! difference this registry carries: it is live-editable by design, so
//! a row an operator re-versioned live is reported as ahead of its
//! file and left alone, and a rule the operator retired stays retired.
//!
//! THE DELIVERY POLICY RIDES IT LAST (car 4, the last registry). What
//! the train conductor decides by — `infra/platform/delivery-policy/`,
//! the sibling again, `--delivery-policy-path` to override — is
//! published after the cadence rules by
//! `boss_jobs::delivery_policy_seed::seed_delivery_policies`, the same
//! table. One row is the whole policy and a train pins the version it
//! departed under, so a version bump here changes the rules for the
//! NEXT boarding and never for a train in flight.
//!
//! THE PRIORITY BANDS RIDE IT TOO (backlog 9ca42fe5, design 67f17da0
//! D2). `infra/platform/priority-bands/` — the sibling again,
//! `--priority-bands-path` to override — read through
//! `boss_core::priority::parse_dir`, so a set the reader refuses is a
//! refused bundle, and published into `priority_bands` by
//! `boss_jobs::priority_bands::seed_priority_bands`, the same table.
//!
//! THE AUTOMATIONS RIDE IT AFTER (backlog ddf0773e, design abf9eeae
//! car 1). Every `automation:*` id that writes, with the role it signs
//! as — `infra/platform/automations/`, the sibling again,
//! `--automations-path` to override — published last through
//! `PgAgents::declare_automations`. Not the versioned table above: an
//! automation row has no version, so it is the agents registry's
//! insert-if-absent, a held row kept as the instance holds it and the
//! fields it differs on named in the line.

use anyhow::{Context, Result};
use boss_core::actor::ActorId;
use boss_jobs::agents::automations::{AutomationActor, automations_beside, load_automations_dir};
use boss_jobs::agents::{AgentsRegistry, PgAgents};
use boss_jobs::cadence::{CadenceRuleSpec, PgCadence};
use boss_jobs::cadence_seed::{cadence_beside, seed_cadence_rules};
use boss_jobs::delivery::{DeliveryPolicySpec, PgDeliveryPolicy};
use boss_jobs::delivery_policy_seed::{delivery_policy_beside, seed_delivery_policies};
use boss_jobs::operating_rule_seed::{baseline_dir, load_baselines, seed_baselines};
use boss_jobs::pools::{
    PgPools, PoolRegistry, PoolSpec, load_pools, pools_beside, seed_pools, validate_pool_stations,
    validate_step_declarations,
};
use boss_jobs::priority_bands::{
    PgPriorityBands, PriorityBandSpec, priority_bands_beside, seed_priority_bands,
};
use boss_jobs::registry::PgWorkflows;
use boss_jobs::seed_loader::{
    SeedLoaderError, load_cadence_rules, load_delivery_policies, load_stations, load_step_plugins,
    load_workflows,
};
use boss_jobs::station_seed::{seed_stations, stations_beside};
use boss_jobs::step_executor::{Declarations, RoleVocabulary, declares_a_role, live_role_codes};
use boss_jobs::step_plugin_seed::{seed_step_plugins, step_plugins_beside};
use boss_jobs::workflow_seed::seed_workflows;
use boss_jobs::{PgJobs, PgStations, PgStepPlugins, StationSpec, StepPluginSpec};
use clap::Parser;
use std::path::{Path, PathBuf};

#[derive(Parser, Debug)]
#[command(
    name = "boss-platform-workflow-seed",
    about = "Insert missing platform Workflow rows from the in-tree bundle",
    version
)]
struct Cli {
    /// Postgres URL for the deployment being seeded.
    #[arg(long, env = "BOSS_POSTGRES_URL")]
    database_url: String,

    /// The bundle: a directory of `<kind>.toml` files (or one bundle
    /// file). Defaults to the in-tree platform bundle.
    #[arg(long, default_value = "infra/platform/workflows")]
    seed_path: PathBuf,

    /// The station bundle: a directory of `<name>.toml` files.
    /// Defaults to the `stations` directory BESIDE `--seed-path`
    /// (`infra/platform/stations` for the in-tree default), so the
    /// launchers that already pass `--seed-path` needed no edit.
    #[arg(long)]
    stations_path: Option<PathBuf>,
    /// Factory pools beside the workflow directory; no capacity is inferred.
    #[arg(long)]
    pools_path: Option<PathBuf>,

    /// The step-plugin bundle: a directory of `<kind>.toml` files.
    /// Defaults to the `step-plugins` directory BESIDE `--seed-path`
    /// (`infra/platform/step-plugins` for the in-tree default).
    #[arg(long)]
    step_plugins_path: Option<PathBuf>,

    /// The cadence bundle: a directory of `<name>.toml` files.
    /// Defaults to the `cadence` directory BESIDE `--seed-path`
    /// (`infra/platform/cadence` for the in-tree default).
    #[arg(long)]
    cadence_path: Option<PathBuf>,

    /// Operating-rule baselines. Defaults to rules/ beside the workflow bundle
    /// when that bundle is present.
    #[arg(long)]
    operating_rules_path: Option<PathBuf>,

    /// The delivery-policy bundle: a directory of `<name>.toml` files.
    /// Defaults to the `delivery-policy` directory BESIDE `--seed-path`
    /// (`infra/platform/delivery-policy` for the in-tree default).
    #[arg(long)]
    delivery_policy_path: Option<PathBuf>,

    /// The automations bundle: a directory of `<slug>.toml` files.
    /// Defaults to the `automations` directory BESIDE `--seed-path`
    /// (`infra/platform/automations` for the in-tree default).
    #[arg(long)]
    automations_path: Option<PathBuf>,

    /// The priority band bundle: a directory of `<name>.toml` files.
    /// Defaults to the `priority-bands` directory BESIDE `--seed-path`
    /// (`infra/platform/priority-bands` for the in-tree default).
    #[arg(long)]
    priority_bands_path: Option<PathBuf>,

    /// Report what would be inserted and write nothing.
    #[arg(long)]
    dry_run: bool,
}

/// Where a sibling bundle is, and that it is there. A directory
/// `--seed-path` names has its siblings REQUIRED: the image copies
/// infra/platform whole, so a missing `stations/` or `step-plugins/`
/// beside a present `workflows/` is a packaging fault, and a packaging
/// fault must read like one rather than as a seed that quietly did
/// less (the three silences bootstrap-db.sh records). A single bundle
/// FILE has no sibling to derive, so a sibling bundle is published
/// only when its `--<name>-path` names it, and the binary says so.
fn load_sibling_bundle<T>(
    cli: &Cli,
    label: &str,
    name: &str,
    flag: &str,
    override_path: &Option<PathBuf>,
    beside: fn(&Path) -> PathBuf,
    load: fn(&Path) -> std::result::Result<Vec<T>, SeedLoaderError>,
) -> Result<Option<(PathBuf, Vec<T>)>> {
    let dir = match override_path {
        Some(p) => p.clone(),
        None if cli.seed_path.is_dir() => beside(&cli.seed_path),
        None => {
            println!(
                "{label}: --seed-path is a file, so no {name} bundle sits beside it; \
                 pass {flag} to publish {name}"
            );
            return Ok(None);
        }
    };
    if !dir.is_dir() {
        anyhow::bail!(
            "{label}: {name} bundle NOT FOUND at {} — the platform {name} bundle is \
             published from the `{name}` directory beside the Workflow bundle \
             (infra/platform/{name}/ in the tree, copied into the image with \
             infra/platform/). A missing bundle is a packaging fault: every platform \
             row of this registry would be absent from this deployment.",
            dir.display()
        );
    }
    let specs = load(&dir).with_context(|| format!("reading {}", dir.display()))?;
    Ok(Some((dir, specs)))
}

fn load_station_bundle(cli: &Cli) -> Result<Option<(PathBuf, Vec<StationSpec>)>> {
    load_sibling_bundle(
        cli,
        "platform-station-seed",
        "stations",
        "--stations-path",
        &cli.stations_path,
        stations_beside,
        |dir| load_stations(dir),
    )
}

fn load_pool_bundle(cli: &Cli) -> Result<Option<(PathBuf, Vec<PoolSpec>)>> {
    load_sibling_bundle(
        cli,
        "platform-pool-seed",
        "pools",
        "--pools-path",
        &cli.pools_path,
        pools_beside,
        |dir| load_pools(dir),
    )
}

fn load_step_plugin_bundle(cli: &Cli) -> Result<Option<(PathBuf, Vec<StepPluginSpec>)>> {
    load_sibling_bundle(
        cli,
        "platform-step-plugin-seed",
        "step-plugins",
        "--step-plugins-path",
        &cli.step_plugins_path,
        step_plugins_beside,
        |dir| load_step_plugins(dir),
    )
}

fn load_cadence_bundle(cli: &Cli) -> Result<Option<(PathBuf, Vec<CadenceRuleSpec>)>> {
    load_sibling_bundle(
        cli,
        "platform-cadence-seed",
        "cadence",
        "--cadence-path",
        &cli.cadence_path,
        cadence_beside,
        |dir| load_cadence_rules(dir),
    )
}

fn load_delivery_policy_bundle(cli: &Cli) -> Result<Option<(PathBuf, Vec<DeliveryPolicySpec>)>> {
    load_sibling_bundle(
        cli,
        "platform-delivery-policy-seed",
        "delivery-policy",
        "--delivery-policy-path",
        &cli.delivery_policy_path,
        delivery_policy_beside,
        |dir| load_delivery_policies(dir),
    )
}

/// The bands, through the one reader's run-time parse, so the seed
/// refuses exactly the sets `boss_core::priority` refuses.
fn load_priority_band_bundle(
    cli: &Cli,
) -> Result<Option<(PathBuf, Vec<boss_core::priority::Band>)>> {
    load_sibling_bundle(
        cli,
        "platform-priority-band-seed",
        "priority-bands",
        "--priority-bands-path",
        &cli.priority_bands_path,
        priority_bands_beside,
        |dir| {
            boss_core::priority::parse_dir(dir)
                .map(|bands| bands.all().to_vec())
                .map_err(|e| SeedLoaderError::Parse(dir.display().to_string(), e.to_string()))
        },
    )
}

fn load_automations_bundle(cli: &Cli) -> Result<Option<(PathBuf, Vec<AutomationActor>)>> {
    load_sibling_bundle(
        cli,
        "platform-automation-seed",
        "automations",
        "--automations-path",
        &cli.automations_path,
        automations_beside,
        |dir| {
            load_automations_dir(dir)
                .map_err(|e| SeedLoaderError::Parse(dir.display().to_string(), e))
        },
    )
}

/// Who the platform seed publishes as.
///
/// Machine-shaped on purpose. It is not `bootstrap`: that string is
/// reconcile's discriminator for "the platform owns this row and may
/// rewrite it", and a bundled kind is precisely one nothing should
/// rewrite. Naming the seed also means a row's provenance survives —
/// `created_by` answers "who put this here" for a bundle row the same
/// way it now does for an operator's edit.
const SEED_ACTOR: &str = "automation:platform-workflow-seed";

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let specs = load_workflows(&cli.seed_path)
        .with_context(|| format!("reading {}", cli.seed_path.display()))?;
    // Read EVERY bundle before touching the database: a station bundle
    // that does not parse refuses the whole run before any workflow is
    // published, so a half-seeded deployment is not a state this binary
    // can leave behind.
    let stations = load_station_bundle(&cli)?;
    let resource_pools = load_pool_bundle(&cli)?;
    let declared_pools = resource_pools
        .as_ref()
        .map(|(_, p)| p.as_slice())
        .unwrap_or_default();
    let declared_stations = stations
        .as_ref()
        .map(|(_, s)| s.as_slice())
        .unwrap_or_default();
    // The declaration lint, on what the tree declares: pools for a
    // `resources` block and a `model:` executor, station rows for an
    // `equipment:` executor (factory taxonomy M3, item 0a78f8f8). A
    // `role:` executor waits for the Class registry, read below.
    let tree_declarations = Declarations {
        pools: declared_pools,
        stations: declared_stations,
        roles: RoleVocabulary::NotReadHere,
    };
    let failures = validate_step_declarations(&specs, &tree_declarations);
    if !failures.is_empty() {
        anyhow::bail!(
            "resource-pool declaration lint failed before any publish:\n{}",
            failures.join("\n")
        );
    }
    // A pool's `station` names a row of the same station bundle (pass
    // item 3 of design ccfe87ff, backlog 56efd9c2). This seed is the one
    // door a pool row is published through, so an unknown station is
    // refused here, by name, before any row of any registry is written.
    // And no agent is named by two account rows (backlog e97cb864): the
    // claim door would refuse every run of it. `seed_pools` asks it again
    // beside the live rows, which no file here holds.
    let mut failures = validate_pool_stations(declared_pools, declared_stations);
    failures.extend(boss_jobs::pools::validate_account_draws(declared_pools));
    // A provider's credit names an account declared here (ba92070d Q1).
    failures.extend(boss_jobs::pools::validate_provider_grants(declared_pools));
    if !failures.is_empty() {
        anyhow::bail!(
            "pool row lint failed before any publish:\n{}",
            failures.join("\n")
        );
    }
    // A station's `edges` name rows of the same bundle (pass item 4 of
    // design ccfe87ff, backlog 1bb8c479), refused here for the same
    // reason a pool's station is: this seed is the one door a platform
    // station row is published through. The live authoring door asks
    // the same function of each row it publishes (backlog 5b80b9f4).
    let failures =
        boss_jobs::stations::validate_station_edges(declared_stations, declared_stations);
    if !failures.is_empty() {
        anyhow::bail!(
            "station edge lint failed before any publish:\n{}",
            failures
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    // A station's `feeds` name constraints of the same bundle that declare
    // a feed limit, and never lead back to it (backlog 277df300), refused
    // here for the reason an edge is, by the function the live door asks.
    let failures =
        boss_jobs::stations::validate_station_feeds(declared_stations, declared_stations);
    if !failures.is_empty() {
        anyhow::bail!(
            "station feed lint failed before any publish:\n{}",
            failures
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    // A station's crossing marks name steps and outcomes of this bundle's
    // workflows, and no station stands in it (backlog 11fb5155), refused
    // here for the reason an edge is. A renamed step would otherwise read
    // as a station nothing crosses.
    let failures: Vec<_> = boss_jobs::stations::validate_flow_mark_steps(declared_stations, &specs)
        .into_iter()
        .chain(boss_jobs::stations::validate_station_flow_marks(
            declared_stations,
            declared_stations,
        ))
        .collect();
    if !failures.is_empty() {
        anyhow::bail!(
            "station crossing-mark lint failed before any publish:\n{}",
            failures
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    let failures =
        boss_jobs::stations::validate_bundled_admission_protocols(declared_stations, &specs);
    if !failures.is_empty() {
        anyhow::bail!(
            "station admission protocol lint failed before any publish:\n{}",
            failures
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    // A station's placement overlaps no sibling's on its parent's floor
    // (backlog e3a927c3), refused here for the reason an edge is: this
    // seed is the one door a platform station row is published through,
    // and the live door asks the same function of each row it publishes.
    let failures =
        boss_jobs::stations::validate_station_placements(declared_stations, declared_stations);
    if !failures.is_empty() {
        anyhow::bail!(
            "station placement lint failed before any publish:\n{}",
            failures
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    // The station tree (T2 of design 4b27a65a, backlog 3f58c823): one
    // root, every parent declared, no cycle, and no station holding more
    // of a pool than the station it stands in. Judged across the station
    // and pool bundles here, at the one door both are published through,
    // before any row of any registry is written.
    let failures =
        boss_jobs::station_tree::validate_station_tree(declared_stations, declared_pools);
    if !failures.is_empty() {
        anyhow::bail!(
            "station tree lint failed before any publish:\n{}",
            failures.join("\n")
        );
    }
    let step_plugins = load_step_plugin_bundle(&cli)?;
    let cadence = load_cadence_bundle(&cli)?;
    let operating_rules = baseline_dir(&cli.seed_path, cli.operating_rules_path.as_deref())?
        .map(|path| load_baselines(&path).map(|rows| (path, rows)))
        .transpose()?;
    let delivery_policy = load_delivery_policy_bundle(&cli)?;
    let priority_bands = load_priority_band_bundle(&cli)?;
    let automations = load_automations_bundle(&cli)?;
    if specs.is_empty() {
        println!("platform-workflow-seed: bundle is empty, nothing to do");
    }

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&cli.database_url)
        .await
        .context("connecting to Postgres")?;
    // A `role:` executor names an employee role Class, and roles live in
    // the `classes` table — some declared through its door and in no
    // migration — so they are judged here, against the live rows, still
    // before any publish. Read only when a step declares one, so a
    // bundle declaring none adds nothing to the boot path.
    if declares_a_role(&specs) {
        let roles = live_role_codes(&pool)
            .await
            .context("reading the employee role Classes a role executor names")?;
        let live_declarations = Declarations {
            roles: RoleVocabulary::Read(&roles),
            ..tree_declarations
        };
        let failures = validate_step_declarations(&specs, &live_declarations);
        if !failures.is_empty() {
            anyhow::bail!(
                "executor declaration lint failed before any publish:\n{}",
                failures.join("\n")
            );
        }
    }
    // An equipment station's automaton is a REGISTERED automation
    // (backlog d0cf2cdc): the question the live publish door asks, asked
    // of every station row here, still before any publish. Registered
    // means what `automation_actors` holds once this run has declared the
    // automations bundle: the rows held now and the rows about to land
    // (the automations are declared after the stations below).
    if !declared_stations.is_empty() {
        let mut registered: Vec<String> = PgAgents::new(pool.clone())
            .list_automations()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
            .context("reading the automations registry an equipment station names")?
            .into_iter()
            .map(|a| a.id)
            .collect();
        registered.extend(
            automations
                .iter()
                .flat_map(|(_, rows)| rows.iter().map(|a| a.id.clone())),
        );
        let failures =
            boss_jobs::stations::validate_station_automatons(declared_stations, &registered);
        if !failures.is_empty() {
            anyhow::bail!(
                "station automaton lint failed before any publish:\n{}",
                failures
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }
    let registry = PgWorkflows::for_bootstrap(pool.clone());
    let actor = ActorId::Automation(SEED_ACTOR.trim_start_matches("automation:").to_string());
    // Bootstrap runs before the clock-api is necessarily up, so this
    // takes the wall client explicitly rather than reaching for
    // `Utc::now()` — which infra/lint/no-wallclock.sh forbids outside
    // the clock crate, for the good reason that a stray wallclock stamp
    // in a sim-mode deployment is invisible until someone reads the
    // audit log months later. A seed row's created_at is the one
    // timestamp where wall time is honest: it records when the
    // deployment was built, not when its work happened.
    let clock: std::sync::Arc<dyn boss_clock_client::ClockClient> =
        std::sync::Arc::new(boss_clock_client::WallClockClient);
    let now = boss_clock_client::now_from(&clock).await;

    // Every bundle is seeded, and a refusal is collected rather than
    // returned (backlog 07ed1269). Until 2026-11-18 each registry below
    // ended in `?`, so ONE correct refusal — a pool row edited without a
    // version bump, say — returned before every later bundle, and the
    // quickstart's init.sh, which warns and starts services anyway, came
    // up with those bundles stale or missing behind a line naming only
    // the first. Each seed is its own decision, so a refusal in one is no
    // reason to skip a registry that does not depend on it; the run still
    // exits nonzero at the end, naming EVERY bundle that did not seed,
    // because a verdict must name what failed.
    //
    // The registries are NOT all independent (review f1fe4d25 B2). The
    // workflows and the stations were judged above against the POOL
    // bundle (`validate_step_declarations`, `validate_station_tree`), and
    // pools.rs owes an order: "the pools' `models` go live before a bill
    // that reads them". `seed_bundle` refuses a bundle whole, so one pool
    // row edited without a version bump also withholds every NEW pool in
    // it; publishing the workflows anyway would admit a step bill naming
    // a pool that never went live, every claim on it refused, and a
    // station holding such a pool would breach the station tree. So when
    // the pools do not seed, those two bundles are WITHHELD and named as
    // withheld; every other registry still carries on.
    let mut not_seeded: Vec<String> = Vec::new();
    let mut pools_not_seeded = false;

    if let Some((dir, pool_specs)) = resource_pools {
        let registry = PgPools::new(pool.clone());
        match seed_pools(&registry, &pool_specs, &actor, now, cli.dry_run).await {
            Ok(report) => println!("{report}"),
            Err(e) => {
                pools_not_seeded = true;
                not_seeded.push(refusal("pools", &dir, e));
            }
        }
    }

    // Present means ANY version — the decision is `bundle_seed`'s, the
    // same table the stations and step plugins below read. Until
    // 2026-09-18 (backlog 8b2eaff2) it was an inline loop here that
    // read "present" as "an active row exists", and re-published the
    // kind an operator had retired twenty-two minutes earlier.
    if !specs.is_empty() {
        if pools_not_seeded {
            not_seeded.push(withheld("workflows", &cli.seed_path));
        } else {
            match seed_workflows(&registry, &specs, &actor, now, cli.dry_run).await {
                Ok(report) => println!("{report}"),
                Err(e) => not_seeded.push(refusal("workflows", &cli.seed_path, e)),
            }
        }
    }

    // A refusal is collected for every row before anything is written,
    // and it is the boot's to see: the row the tree declares and the
    // row the deployment runs disagree, and only a version bump in the
    // tree resolves that. A REFUSED registry writes nothing of its own;
    // a registry that FAILS on one row has published the rows before
    // it, and its line names that row. Either way the registries not
    // judged against it are still seeded (backlog 07ed1269).
    if let Some((dir, station_specs)) = stations {
        if station_specs.is_empty() {
            println!(
                "platform-station-seed: bundle at {} is empty",
                dir.display()
            );
        } else if pools_not_seeded {
            not_seeded.push(withheld("stations", &dir));
        } else {
            // The pools as they stand now that their own bundle has seeded:
            // what a linked pair's budgets are judged against (backlog
            // 58ee2187). Read live, not from the bundle, since a pool
            // row may have been published past the bundle's version.
            let registry = PgStations::new(pool.clone());
            match PgPools::new(pool.clone()).list_active().await {
                Ok(live) => {
                    match seed_stations(&registry, &station_specs, &live, &actor, now, cli.dry_run)
                        .await
                    {
                        Ok(report) => println!("{report}"),
                        Err(e) => not_seeded.push(refusal("stations", &dir, e)),
                    }
                }
                Err(e) => not_seeded.push(refusal(
                    "stations",
                    &dir,
                    format!("reading the live pools its budgets are judged against: {e}"),
                )),
            }
        }
    }

    if let Some((dir, plugin_specs)) = step_plugins {
        if plugin_specs.is_empty() {
            println!(
                "platform-step-plugin-seed: bundle at {} is empty",
                dir.display()
            );
        } else {
            let registry = PgStepPlugins::new(pool.clone());
            match seed_step_plugins(&registry, &plugin_specs, &actor, now, cli.dry_run).await {
                Ok(report) => println!("{report}"),
                Err(e) => not_seeded.push(refusal("step-plugins", &dir, e)),
            }
        }
    }

    if let Some((dir, cadence_specs)) = cadence {
        if cadence_specs.is_empty() {
            println!(
                "platform-cadence-seed: bundle at {} is empty",
                dir.display()
            );
        } else {
            let registry = PgCadence::new(pool.clone());
            match seed_cadence_rules(&registry, &cadence_specs, &actor, now, cli.dry_run).await {
                Ok(report) => println!("{report}"),
                Err(e) => not_seeded.push(refusal("cadence", &dir, e)),
            }
        }
    }

    if let Some((dir, policy_specs)) = delivery_policy {
        if policy_specs.is_empty() {
            println!(
                "platform-delivery-policy-seed: bundle at {} is empty",
                dir.display()
            );
        } else {
            let registry = PgDeliveryPolicy::new(pool.clone());
            match seed_delivery_policies(&registry, &policy_specs, &actor, now, cli.dry_run).await {
                Ok(report) => println!("{report}"),
                Err(e) => not_seeded.push(refusal("delivery-policy", &dir, e)),
            }
        }
    }

    // The priority bands (backlog 9ca42fe5, design 67f17da0 D2): the
    // directory every binary compiles in, published as the audited
    // record of which band versions went live. Nothing depends on it
    // yet, so a refusal here withholds no other bundle.
    if let Some((dir, bands)) = priority_bands {
        let registry = PgPriorityBands::new(pool.clone());
        let specs: Vec<PriorityBandSpec> = bands
            .into_iter()
            .map(|band| PriorityBandSpec {
                status: boss_jobs::registry::WorkflowStatus::Active,
                band,
                created_at: now,
            })
            .collect();
        match seed_priority_bands(&registry, &specs, &actor, now, cli.dry_run).await {
            Ok(report) => println!("{report}"),
            Err(e) => not_seeded.push(refusal("priority-bands", &dir, e)),
        }
    }

    if let Some((dir, rows)) = operating_rules {
        let registry = PgJobs::new(pool.clone());
        if let Err(error) = seed_baselines(&registry, &rows, &actor, cli.dry_run).await {
            not_seeded.push(refusal("operating rules", &dir, format!("{error:#}")));
        }
    } else {
        println!("platform-operating-rule-seed: no declared baseline directory");
    }

    // Insert-if-absent and nothing else (the agents registry's posture,
    // design e187198f): a held row is kept and the line names what it
    // differs on; nothing here can rewrite a role.
    if let Some((dir, rows)) = automations {
        if rows.is_empty() {
            println!(
                "platform-automation-seed: bundle at {} is empty",
                dir.display()
            );
        } else {
            let registry = PgAgents::new(pool);
            let outcome = if cli.dry_run {
                registry
                    .list_automations()
                    .await
                    .map(|held| boss_jobs::agents::automations::classify(&held, &rows))
            } else {
                let stamp = boss_core::publisher::EventStamp::new("jobs", actor.clone());
                registry.declare_automations(&rows, &stamp).await
            };
            match outcome {
                Ok(outcome) => println!("{outcome}"),
                Err(e) => not_seeded.push(refusal("automations", &dir, e)),
            }
        }
    }
    if not_seeded.is_empty() {
        return Ok(());
    }
    // These opening words are quoted by infra/oss-quickstart/init.sh to
    // tell this verdict from a whole-run refusal that wrote nothing
    // (review f1fe4d25 B1); tests/resource_pools.rs holds the two equal.
    // "Declared" because a sibling bundle a FILE `--seed-path` has no
    // flag for is never loaded, and says so on stdout.
    anyhow::bail!(
        "platform seed: {} bundle(s) NOT SEEDED; every other declared bundle was seeded:\n{}",
        not_seeded.len(),
        not_seeded.join("\n")
    )
}

/// One bundle that did not seed, named by registry and directory, with
/// the registry's own words: a refusal (nothing of it written; which
/// row, and what to bump) or a failure on one row (the rows before it
/// published).
fn refusal(registry: &str, dir: &Path, error: impl std::fmt::Display) -> String {
    format!("  [{registry}] {}: {error}", dir.display())
}

/// A bundle judged against the pool bundle, withheld because the pools
/// did not seed (review f1fe4d25 B2): nothing of it was written.
fn withheld(registry: &str, dir: &Path) -> String {
    format!(
        "  [{registry}] {}: WITHHELD because [pools] did not seed — this bundle was \
         judged against the pool bundle, and publishing it would admit rows naming a \
         pool that never went live; nothing of it was written",
        dir.display()
    )
}
