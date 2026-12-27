//! `boss-jobs-api` service: jobs domain + NATS event bus + HTTP API.
//!
//! Wires the jobs repository (Postgres) to NATS for
//! event distribution and exposes an axum HTTP API.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use boss_jobs::http::{JobsApiState, router_shared, run_map_warmer, run_mover};

#[path = "boss_jobs_api/database_diagnostics.rs"]
mod database_diagnostics;
use boss_jobs::jobs_config::JobsApiConfig;
use boss_jobs::port::JobsRepository;
use boss_nats::NatsEventBus;
use boss_policy_client::role_reader::{
    HttpRoleReader, MonotonicRoleSnapshotClock, MountedReportMode, SnapshotRoleReader,
};
use boss_policy_client::role_reporting::ReportingPolicyClient;
use clap::Parser;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(name = "boss-jobs-api", about = "Boss Jobs API service", version)]
struct Cli {
    /// Path to the service config (TOML)
    #[arg(short, long, default_value = "/etc/boss-jobs-api.toml")]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .compact()
        .init();

    let cli = Cli::parse();
    let cfg = JobsApiConfig::load(&cli.config)
        .with_context(|| format!("loading config from {}", cli.config.display()))?;

    info!(
        nats_url = %cfg.nats_url,
        http_bind = %cfg.http_bind,
        postgres = cfg.postgres_url.is_some(),
        "boss-jobs-api starting"
    );

    // Connect to NATS.
    let bus = Arc::new(
        NatsEventBus::connect(&cfg.nats_url)
            .await
            .with_context(|| format!("connecting to NATS at {}", cfg.nats_url))?,
    );

    // Seed the executive-role cache from the Class registry — the
    // escalation router below filters recipients by `is_executive`.
    // Skip on missing config or transport failure; the router still
    // runs but won't page anyone in that state.
    if let Some(url) = &cfg.classes_api_url {
        let client = boss_classes_client::ReqwestClassesClient::new(url.clone());
        match boss_classes_client::seed_executive_role_cache(&client).await {
            Ok(n) => info!(count = n, classes_api_url = %url, "executive role cache seeded"),
            Err(e) => {
                tracing::warn!(error = %e, "failed to seed executive roles from classes; escalation router will skip executive paging")
            }
        }
    } else {
        info!("classes_api_url unset; executive role cache disabled");
    }

    // Spawn the escalation router as a background subscriber. It
    // listens for jobs.job.created events and pages executives when
    // a critical ticket lands on a platinum/gold account. Running
    // inside the jobs-api service keeps the subscriber close to the
    // publisher without a new deploy unit.
    // Concrete bus, not the port: the router opens a JetStream durable
    // consumer (at-least-once) and only falls back to the port-shaped
    // core subscription when JetStream is absent.
    let _escalation_handle = boss_jobs::escalation::spawn_router(
        bus.clone(),
        boss_jobs::escalation::EscalationConfig::default(),
    );

    let (cancel_tx, cancel_rx) = watch::channel(false);

    // Both publication holder evidence and ordinary policy asks use
    // the same configured authority service.
    let policy_url = policy_service_url();

    // Build the publisher: bus + (optional) Postgres audit writer.
    let mut publisher = boss_core::publisher::DomainPublisher::new(
        bus.clone() as std::sync::Arc<dyn boss_core::port::EventBus>,
        "jobs",
    );

    // Optional cross-service calendar client. None → step
    // reservation hook is a no-op; rollout-friendly across the
    // calendar service deploy.
    let calendar: Option<Arc<dyn boss_calendar_client::CalendarClient>> =
        cfg.calendar_api_url.as_deref().map(|url| {
            info!(calendar_api_url = %url, "calendar client wired up — step reservation hook live");
            // Signed as this service (backlog 11721a25): the calendar
            // asks policy of every write, and the step write has already
            // asked it of the caller the hook reserves for.
            Arc::new(
                boss_calendar_client::ReqwestCalendarClient::new(url).signed_as("automation:jobs"),
            ) as Arc<dyn boss_calendar_client::CalendarClient>
        });
    if calendar.is_none() {
        info!("calendar_api_url unset — step reservation hook disabled");
    }

    // Optional SubjectKind registry client. None → Subject writes
    // accept any kind string. Same opt-in shape as `calendar`.
    let subject_kinds: Option<Arc<dyn boss_subject_kinds_client::SubjectKindsClient>> =
        cfg.subject_kinds_api_url.as_deref().map(|url| {
            info!(subject_kinds_api_url = %url, "subject-kinds client wired up — Custom subject validation live");
            Arc::new(boss_subject_kinds_client::ReqwestSubjectKindsClient::new(url))
                as Arc<dyn boss_subject_kinds_client::SubjectKindsClient>
        });
    if subject_kinds.is_none() {
        info!(
            "subject_kinds_api_url unset — Custom subject validation disabled (Phase A behaviour)"
        );
    }

    // Authoritative clock — every audit_log row + every "now" the
    // jobs API stamps comes from clock-api. Default URL pulled
    // from boss-ports; override via BOSS_CLOCK_URL. Constructed
    // here (not in run_server) because the boot-time registry
    // reconcile below already needs a clock-routed "now" for the
    // events its writes record.
    let clock_url = std::env::var("BOSS_CLOCK_URL").unwrap_or_else(|_| boss_ports::url("clock"));
    info!(%clock_url, "clock client wired");
    let clock: Arc<dyn boss_clock_client::ClockClient> =
        Arc::new(boss_clock_client::ReqwestClockClient::new(clock_url));

    // Postgres, or refuse: the in-memory serving branch is deleted (below).
    if let Some(ref pg_url) = cfg.postgres_url {
        info!("using Postgres jobs storage");
        // Named, so a slow request's moment can tell this pool's backends
        // from every other client of the database (d9b39685).
        let options = pg_url
            .parse::<sqlx::postgres::PgConnectOptions>()
            .with_context(|| "parsing the Postgres URL")?
            .application_name("boss-jobs");
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(20)
            .connect_with(options)
            .await
            .with_context(|| "connecting to Postgres")?;
        // Subject existence validator: one indexed lookup against the
        // `subjects` identity table, uniform for every kind — platform,
        // tenant-defined, all of them (subject-model design R1, approved
        // 2026-07-15). Replaces the four-upstream HTTP prober and its
        // fall-through kinds; the create handler fails CLOSED when the
        // check is unavailable (Q2: abort by default).
        let subject_existence: Option<
            Arc<dyn boss_jobs::subject_existence::SubjectExistenceCheck>,
        > = {
            info!("subject existence gate wired to the subjects identity table (all kinds)");
            Some(
                Arc::new(boss_jobs::subject_existence::PgSubjectExistence::new(
                    pool.clone(),
                )) as Arc<dyn boss_jobs::subject_existence::SubjectExistenceCheck>,
            )
        };
        publisher = publisher.with_audit(std::sync::Arc::new(boss_events::PgAuditWriter::new(
            pool.clone(),
        )));
        info!("audit_log persistence enabled");
        // Serve native selection from this pool; its actor/alias/policy
        // locks conflict with the actual writers through receipt COMMIT.
        // Credential identity and mode retain the bounded ingress lifetime.
        // Pass the URLs alongside the pool so the demo-loop
        // restart-epoch endpoint can spawn boss-rebuild-all against the
        // same DB, and purge the JetStream delivery buffer on the same
        // broker, without re-parsing config. The NATS URL comes from
        // config rather than the environment — this service has never
        // set `BOSS_NATS_URL`, so reading one would skip the purge.
        let jobs = Arc::new(boss_jobs::PgJobs::with_urls(
            pool.clone(),
            pg_url.to_string(),
            cfg.nats_url.clone(),
        ));
        let kind_registry: Arc<dyn boss_jobs::WorkflowRegistry> =
            Arc::new(boss_jobs::PgWorkflows::guarded(
                pool.clone(),
                Arc::new(
                    boss_policy_client::coverage::HttpCoverageSnapshotSource::new(
                        policy_url.clone(),
                    ),
                ),
            ));
        reconcile_platform_workflows(kind_registry.as_ref(), jobs.as_ref(), &clock).await;
        let plugin_registry: Arc<dyn boss_jobs::StepPluginRegistry> =
            Arc::new(boss_jobs::PgStepPlugins::new(pool.clone()));
        let scheduling: Arc<dyn boss_jobs::scheduling::SchedulingRepository> =
            Arc::new(boss_jobs::scheduling::PgScheduling::new(pool.clone()));
        // One adapter, both halves: the conductor's reads and claims,
        // and the registry the operator's publish / retire door and
        // the platform seed write through (backlog 13d1fff3).
        let cadence = Arc::new(boss_jobs::cadence::PgCadence::new(pool.clone()));
        let cadence: (
            Arc<dyn boss_jobs::cadence::CadenceRepository>,
            Arc<dyn boss_jobs::cadence::CadenceRegistry>,
        ) = (cadence.clone(), cadence);
        // The dispatcher's firing record (backlog b14afc48), read-only:
        // the world map's borders ask every machine when it last fired,
        // and the reactive layer — the most automated hop there is —
        // had no record to answer from.
        let dispatcher_firings: Arc<
            dyn boss_jobs::dispatcher_firings::DispatcherFiringsRepository,
        > = Arc::new(boss_jobs::dispatcher_firings::PgDispatcherFirings::new(
            pool.clone(),
        ));
        // The delivery pipeline's policy content, served to the train
        // conductor through the same door as everything else it reads
        // (docs/design/delivery-as-protocol.md).
        let delivery: Arc<dyn boss_jobs::delivery::DeliveryPolicyRepository> =
            Arc::new(boss_jobs::delivery::PgDeliveryPolicy::new(pool.clone()));
        // The credentials registry: knowledge about credentials —
        // scopes, storage locations, consumers — never values
        // (packet 7ee101aa, second leg).
        let credentials: Arc<dyn boss_jobs::credentials::CredentialsRegistry> =
            Arc::new(boss_jobs::credentials::PgCredentials::new(pool.clone()));
        // The agent-run record (backlog 83344e16): what an actor's run
        // cost, on the one door `boss-api` already reaches.
        let agent_runs: Arc<dyn boss_jobs::agent_runs::AgentRunLog> =
            Arc::new(boss_jobs::agent_runs::PgAgentRuns::new(pool.clone()));
        // Which surfaces an operator opens (backlog 628f182b): the SPA's
        // route opens, credited to the session, rolled up daily. Its own
        // record — not an audit event, by §Policy & auth.
        let surface_opens: Arc<dyn boss_jobs::surface_opens::SurfaceOpens> =
            Arc::new(boss_jobs::surface_opens::PgSurfaceOpens::new(pool.clone()));
        // The tenant publish stamp (backlog 42da8bd2): the row the
        // launcher's once-per-database guard reads plus its
        // tenant.published fact, one transaction, credited to the
        // signed caller — so a publish from a seat with no database
        // is on the record too.
        let tenant_publishes: Arc<dyn boss_jobs::tenant_publishes::TenantPublishes> = Arc::new(
            boss_jobs::tenant_publishes::PgTenantPublishes::new(pool.clone()),
        );
        // The sensor registry and its readings (design 14c9b2ad, backlog
        // 2d33e111): what the platform polls, tenant-published; the
        // readings are telemetry outside the audit log, the packets a
        // poll opens are the audit fact.
        let sensors: Arc<dyn boss_jobs::sensors::Sensors> =
            Arc::new(boss_jobs::sensors::PgSensors::new(pool.clone()));
        // What a department IS (backlog 80a77466): the `departments`
        // table, whose id IS the code a packet carries — not the
        // employee Class drawer, which is the set of values an
        // employee's `department` column may take.
        let departments: Arc<dyn boss_jobs::department::registry::DepartmentRegistry> = Arc::new(
            boss_jobs::department::registry::PgDepartments::new(pool.clone()),
        );
        // The agents registry (design 6fda05ae): what an agent's login
        // resolves to at this service's door, the way a human's
        // resolves at the gateway's.
        let agents: Arc<dyn boss_jobs::agents::AgentsRegistry> =
            Arc::new(boss_jobs::agents::PgAgents::new(pool.clone()));
        // Q7: human job-owner resolution over the people roster.
        let people_url =
            std::env::var("BOSS_PEOPLE_URL").unwrap_or_else(|_| boss_ports::url("people"));
        let roster: Option<Arc<dyn boss_jobs::owner_resolution::RosterLookup>> = Some(Arc::new(
            boss_jobs::owner_resolution::ReqwestRosterLookup::new(people_url.clone()),
        ));
        info!(%people_url, "human job-owner resolution wired (Q7)");
        let stations: Arc<dyn boss_jobs::StationRegistry> =
            Arc::new(boss_jobs::PgStations::new(pool.clone()));
        verify_station_viability(stations.as_ref()).await;
        // The migration ledger, read on every health request so
        // `capabilities.schema` says whether THIS database is migrated
        // to THIS build (design a5323701, backlog 7c298c34).
        let schema_ledger: Arc<dyn boss_jobs::schema_level::SchemaLedger> =
            Arc::new(boss_jobs::schema_level::PgSchemaLedger::new(pool.clone()));
        // The yard's moves record (design e765b3fc §3, car M1): the log
        // read and the record written by this replica's mover loop,
        // served at /api/yard/moves and its stream.
        let yard_moves = Arc::new(boss_jobs::moves::MovesFeed::new(Arc::new(
            boss_jobs::moves::PgMoves::new(pool.clone()),
        )));
        return run_server(
            Some(
                std::sync::Arc::new(boss_jobs::job_edges::PgJobEdges::new(pool.clone()))
                    as std::sync::Arc<dyn boss_jobs::job_edges::JobEdgesRegistry>,
            ),
            Some(stations),
            jobs,
            bus,
            publisher,
            Some(kind_registry),
            Some(plugin_registry),
            Some(scheduling),
            Some(cadence),
            Some(dispatcher_firings),
            Some(delivery),
            Some(credentials),
            Some(agent_runs),
            Some(surface_opens),
            Some(tenant_publishes),
            Some(sensors),
            Some(departments),
            Some(schema_ledger),
            Some(yard_moves),
            agents,
            calendar,
            subject_kinds,
            subject_existence,
            roster,
            cfg.classes_api_url.clone(),
            clock.clone(),
            cancel_tx,
            cancel_rx,
            &cfg.http_bind,
            boss_events::outbox::PgOutboxRecorder::shared(&pool),
            &pool,
        )
        .await;
    }

    anyhow::bail!(
        "boss-jobs-api: postgres_url is required. The in-memory serving branch was deleted \
         (be793304): nothing ever set the opt-in it guarded, every image builds --features postgres, \
         and a system of record whose writes vanish on restart is not a degraded mode but a lie."
    )
}

fn policy_service_url() -> String {
    std::env::var("BOSS_POLICY_URL").unwrap_or_else(|_| boss_ports::url("policy"))
}

#[allow(clippy::too_many_arguments)]
async fn run_server<R: JobsRepository + 'static>(
    job_edges: Option<std::sync::Arc<dyn boss_jobs::job_edges::JobEdgesRegistry>>,
    stations: Option<Arc<dyn boss_jobs::StationRegistry>>,
    jobs: Arc<R>,
    bus: Arc<NatsEventBus>,
    publisher: boss_core::publisher::DomainPublisher,
    kind_registry: Option<Arc<dyn boss_jobs::WorkflowRegistry>>,
    plugin_registry: Option<Arc<dyn boss_jobs::StepPluginRegistry>>,
    scheduling: Option<Arc<dyn boss_jobs::scheduling::SchedulingRepository>>,
    cadence: Option<(
        Arc<dyn boss_jobs::cadence::CadenceRepository>,
        Arc<dyn boss_jobs::cadence::CadenceRegistry>,
    )>,
    dispatcher_firings: Option<Arc<dyn boss_jobs::dispatcher_firings::DispatcherFiringsRepository>>,
    delivery: Option<Arc<dyn boss_jobs::delivery::DeliveryPolicyRepository>>,
    credentials: Option<Arc<dyn boss_jobs::credentials::CredentialsRegistry>>,
    agent_runs: Option<Arc<dyn boss_jobs::agent_runs::AgentRunLog>>,
    surface_opens: Option<Arc<dyn boss_jobs::surface_opens::SurfaceOpens>>,
    tenant_publishes: Option<Arc<dyn boss_jobs::tenant_publishes::TenantPublishes>>,
    sensors: Option<Arc<dyn boss_jobs::sensors::Sensors>>,
    departments: Option<Arc<dyn boss_jobs::department::registry::DepartmentRegistry>>,
    schema_ledger: Option<Arc<dyn boss_jobs::schema_level::SchemaLedger>>,
    yard_moves: Option<Arc<boss_jobs::moves::MovesFeed>>,
    agents: Arc<dyn boss_jobs::agents::AgentsRegistry>,
    calendar: Option<Arc<dyn boss_calendar_client::CalendarClient>>,
    subject_kinds: Option<Arc<dyn boss_subject_kinds_client::SubjectKindsClient>>,
    subject_existence: Option<Arc<dyn boss_jobs::subject_existence::SubjectExistenceCheck>>,
    roster: Option<Arc<dyn boss_jobs::owner_resolution::RosterLookup>>,
    classes_api_url: Option<String>,
    clock: Arc<dyn boss_clock_client::ClockClient>,
    cancel_tx: watch::Sender<bool>,
    cancel_rx: watch::Receiver<bool>,
    http_bind: &str,
    gate_recorder: Arc<dyn boss_core::port::EventRecorder>,
    // The actor-role report states its facts through this pool's outbox
    // and reads its window back from this pool's audit_log (e0bdba74).
    role_pool: &sqlx::PgPool,
) -> Result<()> {
    let process_shutdown = boss_core::gate_evidence::ShutdownGuard::hold();
    // Start axum HTTP server.
    let step_registry = Arc::new(boss_jobs::step_registry::StepRegistry::v1());
    info!(
        step_types = step_registry.all().len(),
        "step type registry loaded"
    );

    // Policy client: wires boss-policy-api for row-level authorization.
    // Default URL pulled from the boss-ports table — single source
    // of truth shared with the config generator. Override via
    // BOSS_POLICY_URL. The 7060/7250 collision (`bb60c58` +
    // `8bf0f0a`) that motivated boss-ports lived right here.
    let policy_url = policy_service_url();
    // Banner so a port-collision misconfiguration surfaces in
    // journalctl immediately — not 30 minutes later when the
    // landing page won't load — a guard against the historical
    // 7060/7250 port collision.
    tracing::info!(policy_url = %policy_url, "policy client configured");
    // The sim-origin bypass, on a sim instance only (BOSS_SIM_ENABLED):
    // a sim caller on a sim chain is authorized at the boundary; every
    // other caller, and every caller on an instance without a sim, is
    // enforced per-role by the inner ReqwestPolicyClient (backlog
    // 85e7f10f — the header alone used to pass every check).
    let original_policy: Arc<dyn boss_policy_client::PolicyClient> =
        boss_policy_client::SimBypassPolicyClient::from_env(Arc::new(
            boss_policy_client::ReqwestPolicyClient::new("jobs", policy_url),
        ));
    let role_mode = Arc::new(MountedReportMode::mount());
    let roles = Arc::new(SnapshotRoleReader::new(
        boss_policy_client::role_service::SNAPSHOT_MAX_AGE,
        Arc::new(MonotonicRoleSnapshotClock),
    ));
    let role_source = Arc::new(HttpRoleReader::new(
        std::env::var("BOSS_JOBS_URL").unwrap_or_else(|_| boss_ports::url("jobs")),
        std::env::var("BOSS_PEOPLE_URL").unwrap_or_else(|_| boss_ports::url("people")),
        boss_policy_client::User::service("jobs"),
    )?);
    let role_tally = boss_events::role_tally::durable("jobs", role_mode.clone(), Some(role_pool));
    let policy: Arc<dyn boss_policy_client::PolicyClient> =
        Arc::new(ReportingPolicyClient::with_mode_source(
            original_policy.clone(),
            roles.clone(),
            role_tally.clone(),
            role_mode.clone(),
        ));
    // The cadence door's publish / retire ask the same client the
    // workflow routes do; clone before the state takes it.
    let cadence_policy = policy.clone();
    // The scheduling reads ask it too (backlog a621d091).
    let scheduling_policy = policy.clone();

    // Wire the sim-mode probe into the publisher so every stamp
    // injects `_simulated: bool` into the audit_log payload without
    // per-handler changes. `publisher` here is `DomainPublisher`
    // (not Option) — wire directly.
    let publisher = publisher.with_sim_probe(Arc::new(boss_clock_client::ClockSimProbe::new(
        clock.clone(),
    )));
    let scheduling_publisher = publisher.clone();
    let door_publisher = publisher.clone();

    // The department reads below share the jobs repo, the workflow
    // registry and the sensor registry with the main router and the
    // sensors door; clone the Arcs before the state takes them.
    let department_jobs: Arc<dyn JobsRepository> = jobs.clone();
    // The broker-stage door (design 6e28ed42; backlog 1e50e66b): OFF
    // unless all five BOSS_BROKER_STAGE_* variables are set — which
    // boss.yaml does since the activation (backlog 25fff647). One Arc,
    // read by the layer that takes the token off the request and by the
    // rotation door that judges a runner credential's stage with it.
    let stage_door = Arc::new(boss_jobs::credentials::broker_stage::Door::from_env());
    // One read of the key set at boot, off the request path, so the log
    // says whether this pod's ServiceAccount can fetch it before any stage
    // needs it. It refuses nothing and holds nothing: every verification
    // fetches afresh, and a pod whose read failed here still boots.
    {
        let door = stage_door.clone();
        tokio::task::spawn_blocking(move || match door.check_keys() {
            None => {}
            Some(Ok(count)) => info!(
                count,
                "broker-stage key set read: {count} trusted RS256 key(s)"
            ),
            Some(Err(why)) => error!(
                %why,
                "broker-stage key set UNREADABLE at boot: every runner credential stage will be refused until it reads"
            ),
        });
    }
    let stage_packets: Arc<dyn boss_jobs::credentials::broker_stage::StagePackets> = Arc::new(
        boss_jobs::credentials::broker_stage::JobsStagePackets(jobs.clone()),
    );
    let department_kinds = kind_registry.clone();
    let department_sensors = sensors.clone();
    // The dispatcher's own surface, read for the departments' rules part
    // (`/api/dispatcher/rules`, what is FIRING). The all-in-one pod serves
    // it on boss-ports' dispatcher port, overridable the way the people
    // URL is.
    let dispatcher_url =
        std::env::var("BOSS_DISPATCHER_URL").unwrap_or_else(|_| boss_ports::url("dispatcher"));
    let mut completion_contracts = boss_jobs::completion_contract::Contracts::new();
    if let Some(workflows) = &kind_registry {
        let files = Arc::new(
            boss_jobs::browser_qualification_adapter::HttpObservationFiles::new(
                std::env::var("BOSS_CONTENT_URL").unwrap_or_else(|_| boss_ports::url("content")),
            )?,
        );
        for (name, accepting) in [
            ("attended-browser-qualify-v1", false),
            ("attended-browser-accept-v1", true),
        ] {
            completion_contracts.insert(
                name.into(),
                Arc::new(
                    boss_jobs::browser_qualification_adapter::BrowserQualification {
                        jobs: jobs.clone(),
                        workflows: workflows.clone(),
                        agents: agents.clone(),
                        files: files.clone(),
                        accepting,
                    },
                ) as Arc<dyn boss_jobs::completion_contract::CompletionContract>,
            );
        }
        // Completions another service accepts first (design a62c9eac D3).
        // A declaration that cannot be read stops no boot: the steps that
        // name its contracts are refused, and every other step completes.
        let checks = std::env::var(boss_jobs::service_accepts::ENV).unwrap_or_default();
        match boss_jobs::service_accepts::declared(&checks) {
            Ok(checks) => {
                for (contract, url) in checks {
                    info!(%contract, %url, "a completion naming this contract asks here first");
                    completion_contracts.insert(
                        contract,
                        Arc::new(boss_jobs::service_accepts::ServiceAccepts::new(url)?),
                    );
                }
            }
            Err(why) => error!(
                %why,
                "completion checks NOT wired: a step whose protocol names one is refused"
            ),
        }
    }
    let claims_history: Arc<dyn boss_jobs::claims_console::ClaimsHistory> = Arc::new(
        boss_jobs::claims_console::PgClaimsHistory::new(role_pool.clone()),
    );
    let claims_history_clock: Arc<dyn boss_clock_client::ClockClient> =
        Arc::new(boss_clock_client::WallClockClient);
    let claims_projection_task = tokio::spawn(boss_jobs::claims_console::source::run(
        claims_history.clone(),
        role_pool.clone(),
        claims_history_clock.clone(),
        cancel_rx.clone(),
    ));
    let state = JobsApiState {
        claims_history: Some(claims_history),
        claims_history_clock,
        completion_contracts,
        agents: Some(agents.clone()),
        job_edges,
        stations: stations.clone(),
        // The live pools door (`/api/pools`, backlog f399458f): the same
        // registry the seed publishes into and the claim door reads.
        pools: Some(Arc::new(boss_jobs::pools::PgPools::new(role_pool.clone()))),
        jobs,
        bus,
        publisher,
        step_registry,
        policy,
        kind_registry,
        plugin_registry,
        calendar,
        subject_kinds,
        subject_existence,
        roster,
        clock: clock.clone(),
        // The passkey rule of a workflow publish reads the admission edges
        // off the dispatcher's LIVE rule registry (backlog a4b57aca).
        publish_rules: Some(Arc::new(
            boss_jobs::department::rules::ReqwestDispatcherRules::new(dispatcher_url.clone()),
        )),
        // The yard-status read-model reads these registries directly (the
        // /api/cadence and /api/delivery doors are operator-only, so the
        // browser cannot). Clone the Arc — the same repos back both the
        // operator doors below and this read-model.
        cadence: cadence.as_ref().map(|(repo, _)| repo.clone()),
        delivery: delivery.clone(),
        // The claim door's budget gate (c87fb59b car 3) reads the same
        // two registries the /api/agents and /api/agent-runs doors
        // serve; without a run log there is no spend to measure and
        // every claim is admitted as before.
        dispatcher_firings,
        schema_ledger,
        schema_read_timeout: boss_jobs::schema_level::READ_TIMEOUT,
        // The gateway alone verifies cookies and tickets. This client
        // reaches its dedicated listener on the pod's shared loopback.
        gateway_verifier: Some(Arc::new(
            boss_core::gateway_verifier::HttpGatewayVerifier::local()?,
        )),
        agent_budget: agent_runs.as_ref().map(|log| {
            Arc::new(boss_jobs::agent_budget::BudgetDoor {
                agents: agents.clone(),
                runs: log.clone(),
            })
        }),
        yard_moves,
        // NEXT UP (design ea906603 Q3): the same registry the
        // /api/credentials door serves below.
        credentials: credentials.clone(),
        sensors: sensors.clone(),
        map_readings: Arc::new(boss_jobs::http::MapReadings::new()),
        role_guards: Some(Arc::new(
            boss_policy_client::role_guard::RoleGuardReporter::new(
                roles.clone(),
                role_tally.clone(),
                role_mode.clone(),
            ),
        )),
        routing_draft_roles: Some(role_source.clone()),
    };
    let state = Arc::new(state);
    // The mover loop beside the routes: one per replica, reading the
    // audit log's head once a second (design e765b3fc §3). It stops when
    // the server does.
    tokio::spawn(run_mover(state.clone(), cancel_rx.clone()));
    tokio::spawn(run_map_warmer(state.clone(), cancel_rx.clone()));
    info!("yard map warmer started for authorized default and active readers");
    info!("yard mover started: /api/yard/moves and /api/yard/moves/stream");
    let scheduling_role_guards = state.role_guards.clone();
    let mut app = router_shared(state);
    app = app.merge(boss_policy_client::role_inventory::router(
        "jobs",
        "/api/jobs/actor-role-reports",
        original_policy,
        roles.clone(),
        role_mode.clone(),
        role_tally,
    ));
    if let Some(repo) = scheduling {
        info!("scheduling routes mounted at /api/scheduling/*");
        app = app.merge(boss_jobs::scheduling::http::router(
            boss_jobs::scheduling::http::SchedulingApiState {
                role_guards: scheduling_role_guards,
                repo,
                publisher: Some(scheduling_publisher),
                clock: clock.clone(),
                policy: scheduling_policy,
            },
        ));
    }
    if let Some((repo, registry)) = cadence {
        info!("cadence routes mounted at /api/cadence/*");
        app = app.merge(boss_jobs::cadence::http::router(
            boss_jobs::cadence::http::CadenceApiState {
                repo,
                registry,
                policy: cadence_policy,
                clock: clock.clone(),
            },
        ));
    }
    if let Some(repo) = delivery {
        info!("delivery policy routes mounted at /api/delivery/policy/*");
        app = app.merge(boss_jobs::delivery::http::router(
            boss_jobs::delivery::http::DeliveryPolicyApiState { repo },
        ));
    }
    if let Some(registry) = credentials {
        info!("credentials registry routes mounted at /api/credentials (locations, never values)");
        app = app.merge(boss_jobs::credentials::http::router(
            boss_jobs::credentials::http::CredentialsApiState::new(registry)
                .with_stage(stage_door.clone(), Some(stage_packets)),
        ));
    }
    if let Some(log) = agent_runs {
        info!(
            "agent-run record mounted at /api/agent-runs (+ /cost) and /api/agent-rate-card              (read-only card)"
        );
        app = app.merge(boss_jobs::agent_runs::http::router(
            boss_jobs::agent_runs::http::AgentRunsApiState { log },
        ));
    }
    if let Some(repo) = surface_opens {
        info!("surface opens mounted at /api/surface-opens (+ /rollup, /sweep)");
        app = app.merge(boss_jobs::surface_opens::http::router(
            boss_jobs::surface_opens::http::SurfaceOpensApiState { repo },
        ));
    }
    if let Some(repo) = tenant_publishes {
        info!("tenant publish stamp mounted at /api/tenant/publishes (row + tenant.published)");
        app = app.merge(boss_jobs::tenant_publishes::http::router(
            boss_jobs::tenant_publishes::http::TenantPublishesApiState { repo },
        ));
    }
    // The recorder and the slow-moment observer get two connections of
    // their own, so a queue on the serving pool is observed, never joined:
    // 14 of 51 recorder failures in one pod hour were its 1 s bound expiring
    // on that pool (d9b39685). Lazy, so boot never waits on it.
    let telemetry_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(std::time::Duration::from_secs(2))
        .connect_lazy_with(
            (*role_pool.connect_options())
                .clone()
                .application_name("boss-jobs-telemetry"),
        );
    let request_latency = Arc::new(boss_jobs::sensors::request_latency::PgLatency::new(
        telemetry_pool.clone(),
    ));
    app = app.merge(boss_jobs::sensors::request_latency::router(
        request_latency.clone(),
    ));
    if let Some(repo) = sensors {
        info!("sensors mounted at /api/sensors (+ /batch, /<id>/readings, /<id>/polled, /sweep)");
        app = app.merge(boss_jobs::sensors::http::router(
            boss_jobs::sensors::http::SensorsApiState { repo },
        ));
    }
    // The agents roster and the tenant batch (backlog f56155f0): the
    // same registry the login door below resolves through, so an
    // alias a tenant declares resolves on the next request.
    // An agent's role / department are Class codes checked at the
    // batch door against the same registry an employee's are
    // (backlog ab192a9f); the client is built from classes_api_url,
    // the URL the executive-role seed above already reads.
    let agent_classes: Option<Arc<dyn boss_classes_client::ClassesClient>> =
        classes_api_url.as_deref().map(|url| {
            Arc::new(boss_classes_client::ReqwestClassesClient::new(url))
                as Arc<dyn boss_classes_client::ClassesClient>
        });
    info!(
        class_checked = agent_classes.is_some(),
        "agents mounted at /api/agents (+ /batch)"
    );
    let department_classes = agent_classes.clone();
    app = app.merge(boss_jobs::agents::http::router(
        boss_jobs::agents::http::AgentsApiState {
            registry: agents.clone(),
            classes: agent_classes,
            // An agent's department is a row of the departments
            // registry this service serves — the list an employee's is
            // validated against too (backlog c87e3d6d).
            departments: departments.clone(),
            // An agent's model class is the <class> of an active
            // robots:<class> pool in this database's registry
            // (factory taxonomy T2d, backlog 06d8988b).
            pools: Some(Arc::new(boss_jobs::pools::PgPools::new(role_pool.clone()))),
            // An agent's seats name active stations of the registry
            // this service serves at /api/stations (design 506e0a1c
            // car 1, backlog 1a74c2bc).
            stations,
        },
    ));
    // The observer grant door (design 38d4db5b Q2, backlog 7bfa8db1): one
    // adapter's lifecycle observer is granted on the platform owner's
    // passkey approval of exactly that grant — a `grant-lifecycle-observer`
    // ops-request, read under lock, judged and spent once in the grant's
    // own transaction — never on the caller's asserted name. The runner
    // files it (infra/ops/verbs/grant-lifecycle-observer.json); the
    // executors are read from the same agents registry the login door
    // resolves through. It moves no live executor. Mounted here once, and
    // only beside that verb (the_observer_grant_door_waits_for_its_ingress).
    info!(
        path = boss_jobs::root_invocation::observer::http::GRANTS_PATH,
        "observer grant door mounted (the owner's passkey approval is the grantor)"
    );
    app = app.merge(boss_jobs::root_invocation::observer::http::router(
        boss_jobs::root_invocation::observer::http::ObserverGrantsApiState {
            writer: boss_jobs::root_invocation::observer::postgres::PgObserverGrantWriter::new(
                role_pool.clone(),
            ),
            executors: Arc::new(
                boss_jobs::root_invocation::observer::EveryRegisteredAgent::new(agents.clone()),
            ),
        },
    ));
    // The attestation intake (designs 89530c55 and 38d4db5b Q1; backlog
    // 7bfa8db1): a lifecycle observer files what it read of a root
    // executor, as the observer its credential door below authenticated
    // and as nobody else, so it is merged inside that door. Until the
    // owner's passkey has minted a credential, that door resolves no
    // observer and every filing is refused before the store is touched.
    // After that, a filing no grant covers is refused by the store, which
    // reads the grants in its transaction and retains nothing.
    info!(
        path = boss_jobs::root_invocation::observer::intake::ATTESTATIONS_PATH,
        max_age_seconds = boss_jobs::root_invocation::observer::LIFECYCLE_MAX_AGE_SECONDS,
        "attestation intake mounted (only a presented observer credential attests)"
    );
    app = app.merge(boss_jobs::root_invocation::observer::intake::router(
        boss_jobs::root_invocation::observer::intake::AttestationIntakeState {
            pool: role_pool.clone(),
        },
    ));
    // The launch route (design b1a57de0, option A, David 2026-12-13;
    // backlog 7bfa8db1): a factory seat's launcher files the launch it
    // saw the API server answer, as the launcher the launcher credential
    // door below authenticated and as nobody else. Until the broker's
    // launcher Secret exists that door resolves no one, so every filing
    // is refused before the store is touched. A GET there answers the
    // observer its own door authenticated, and nobody else: one
    // invocation's launch, or which of its adapter's launches are still
    // unfinished (design 3c174524 D1).
    info!(
        path =
            boss_jobs::root_invocation::observer::factory_pod::launch_record::route::LAUNCHES_PATH,
        "launch route mounted (only a presented launcher credential files a launch; only a presented observer credential reads one)"
    );
    app = app.merge(
        boss_jobs::root_invocation::observer::factory_pod::launch_record::route::router(
            boss_jobs::root_invocation::observer::factory_pod::launch_record::route::LaunchRecordsApiState {
                pool: role_pool.clone(),
            },
        ),
    );
    // The departments the departments registry holds (the table, not
    // the employee Class drawer — backlog 80a77466), and which of the
    // six template parts each has (design 3613f0af, backlog 1dffde5d) —
    // every part read from a live registry, never a seed. The rules
    // part reads the dispatcher's own surface (`/api/dispatcher/rules`,
    // what is FIRING), at the `dispatcher_url` the state's schedule
    // reader was built on above.
    let department_rules: Arc<dyn boss_jobs::department::rules::DispatcherRules> = Arc::new(
        boss_jobs::department::rules::ReqwestDispatcherRules::new(dispatcher_url.clone()),
    );
    info!(
        roster_backed = departments.is_some(),
        %dispatcher_url,
        "departments mounted at /api/departments (+ /<code>/readiness)"
    );
    app = app.merge(boss_jobs::department::http::router(
        boss_jobs::department::http::DepartmentsApiState {
            departments,
            kinds: department_kinds,
            jobs: department_jobs,
            sensors: department_sensors,
            rules: Some(department_rules),
            // A declared department's `function` is a Class under
            // (department, function), checked at the batch door
            // against the same registry the agents door reads
            // (backlog 7edf0e97).
            classes: department_classes,
        },
    ));
    // Sim-origin middleware: extract x-sim-origin header and set the
    // per-request task-local so the publisher inherits the sim
    // marker. Closes the gap where a sim chain could trigger a
    // non-sim event on a service running with a wall clock.
    let app = app.layer(axum::middleware::from_fn(
        boss_policy_client::request_context_middleware,
    ));
    // The login door (design 6fda05ae): an X-Boss-User id the
    // actor_aliases table maps is rewritten to the registered agent's
    // id BEFORE the request-context middleware above reads it — so
    // this layer must stay OUTSIDE that one. An address no alias maps
    // is admitted and counted (`actor.login.unresolved`) while the
    // migration window is open; the refusal is the next car.
    //
    // THE ROW'S ROLE (backlog 4e51bf23): while the `agent-role` word
    // says `enforce`, a registered agent's role and tier are its
    // registry row's and what it asserted is dropped. The word is one
    // more key of the boss-machine-gate ConfigMap this pod mounts whole;
    // no key is `off`, which is what this door did before.
    // The mount and the closure over it are the door's own
    // (`judging_rows_by_the_mounted_word`), which one test runs
    // (tests/the_login_door_mounts_the_agent_role_word_the_pod_mounts.rs);
    // this file's one call is held as text, since no test runs a binary.
    let door = Arc::new(
        boss_jobs::agents::LoginDoor::new(agents, door_publisher)
            .judging_rows_by_the_mounted_word(),
    );
    let app = database_diagnostics::mount_with_login(app, role_pool.clone(), door);
    info!("login door mounted: agent logins resolve through actor_aliases (window open)");
    // The credential door (design f623e425 Q1, option A; backlog
    // 6c9183de): a runner that PRESENTS its host's credential is known to
    // the declared-writer check as that runner, whatever `x-boss-user`
    // says. It refuses nothing; with no slot directory mounted — until
    // the broker's Secret is — every request passes uncredentialed, as
    // every request did before it.
    let runner_slots = boss_jobs::runner_credential::dir();
    info!(
        dir = %runner_slots.display(),
        "credential door mounted: {} resolves to runner:ops for its host (+ GET {})",
        boss_jobs::runner_credential::HEADER,
        boss_jobs::runner_credential::WHOAMI_PATH,
    );
    let app = boss_jobs::runner_credential::mount(app, runner_slots);
    // The observer credential door (design 38d4db5b Q1, David 2026-12-08;
    // backlog 7bfa8db1): a lifecycle observer that PRESENTS its adapter's
    // credential is known as observer:<adapter>. It refuses nothing and
    // confers no writer, role or grant; with no observer Secret mounted
    // every request passes with no observer, as before.
    let observer_slots = boss_jobs::observer_credential::dir();
    info!(
        dir = %observer_slots.display(),
        "observer credential door mounted: {} resolves to observer:<adapter> (+ GET {})",
        boss_jobs::observer_credential::HEADER,
        boss_jobs::observer_credential::WHOAMI_PATH,
    );
    let observer_gate_door = boss_jobs::observer_credential::gate_door(observer_slots.clone());
    let app = boss_jobs::observer_credential::mount(app, observer_slots);
    // The launcher credential door (design b1a57de0, option A, David
    // 2026-12-13; backlog 7bfa8db1): a factory seat's launcher that
    // PRESENTS its adapter's credential is known as launcher:<adapter>,
    // which files at the launch route alone; the attestation intake reads
    // it only to refuse a caller presenting both credentials. This door
    // refuses nothing and confers no writer, role or grant; with no
    // launcher Secret mounted every request passes with no launcher, as
    // before.
    let launcher_slots = boss_jobs::launcher_credential::dir();
    info!(
        dir = %launcher_slots.display(),
        "launcher credential door mounted: {} resolves to launcher:<adapter> (+ GET {})",
        boss_jobs::launcher_credential::HEADER,
        boss_jobs::launcher_credential::WHOAMI_PATH,
    );
    // The same slot directory is the machine gate's launcher door below:
    // the launcher's credential, presented alone, passes the gate on the
    // launch route and its whoami read and nowhere else (review f8d0b4f7
    // F1), so the launcher never needs the estate token every seat holds.
    let launcher_gate_door = boss_jobs::launcher_credential::gate_door(launcher_slots.clone());
    let app = boss_jobs::launcher_credential::mount(app, launcher_slots);
    info!(
        "broker-stage door mounted: {} is taken off every request; {}",
        boss_jobs::credentials::broker_stage::HEADER,
        stage_door.describe(),
    );
    let app = boss_jobs::credentials::broker_stage::mount(app, stage_door);
    // The machine gate (design 6805c764; it was 7fcd78fa phase 1 here
    // alone): the shared boss-core middleware every service port
    // mounts, reading its mode and token slots from mounted files —
    // `off` until the mode file says otherwise, which is what the jobs
    // API ran before (its env var was set nowhere). It wraps the merged
    // app so the scheduling/cadence routers are behind the same gate,
    // and exempts the health read the off-cluster watchdog
    // (infra/forge/cluster-watchdog.sh) makes without a token. What it
    // would refuse is stated on the log through the outbox (design
    // 21946380).
    let http_addr: SocketAddr = http_bind
        .parse()
        .with_context(|| format!("invalid http_bind `{http_bind}`"))?;
    let listener = TcpListener::bind(http_addr)
        .await
        .with_context(|| format!("binding HTTP listener on {http_addr}"))?;
    info!(addr = %http_addr, "jobs HTTP API listening");

    let (timing, latency_worker) = boss_core::request_latency::Timing::start_observed(
        request_latency,
        "jobs".into(),
        boss_core::startup::build_commit()
            .unwrap_or("unavailable")
            .to_string(),
        Arc::new(boss_clock_client::wall_now),
        boss_jobs::sensors::request_latency::classify,
        Some(Arc::new(
            boss_jobs::sensors::request_latency::PgSlowObserver::new(
                role_pool.clone(),
                telemetry_pool,
            ),
        )),
    );
    let app = boss_core::machine_gate::mount_with_request_latency(
        app,
        "jobs",
        &["/api/jobs/health"],
        Some(gate_recorder),
        timing,
        vec![launcher_gate_door, observer_gate_door],
    );

    let role_refresh = tokio::spawn(roles.run_refresh_loop(
        role_source,
        role_mode,
        boss_policy_client::role_service::REFRESH_CADENCE,
        cancel_rx.clone(),
    ));

    let mut http_rx = cancel_rx.clone();
    let http_task = tokio::spawn(async move {
        let shutdown = async move {
            let _ = http_rx.changed().await;
        };
        let served = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await;
        if let Err(e) = &served {
            error!(error = %e, "HTTP server exited with error");
        }
        served
    });

    process_shutdown.requested().await;
    info!("shutdown signal received");
    let _ = cancel_tx.send(true);
    role_refresh
        .await
        .context("joining jobs actor-role refresh")??;

    let http_result = http_task.await;
    if matches!(&http_result, Ok(Ok(()))) {
        latency_worker.shutdown().await;
    } else {
        latency_worker.shutdown_incomplete().await;
    }
    claims_projection_task
        .await
        .context("joining owned claims history updater")?;
    info!("boss-jobs-api shut down cleanly");
    process_shutdown.finish().await;
    Ok(())
}

/// Reconcile the code-resident platform Workflows against the live
/// registry: insert if missing, refresh bootstrap-owned drift, preserve
/// operator edits — same shape as
/// `boss_policy_client::PolicyRepository::bootstrap_reconcile`.
///
/// `platform_workflows()` IS EMPTY since 2026-09-11, so this is a no-op
/// on every boot and logs `total=0`. That is the destination, not a
/// regression: every platform protocol is a file under
/// infra/platform/workflows/ seeded by `boss-platform-workflow-seed`
/// (insert-if-missing), and the four rows that were reconciled until
/// then are simply no longer reconciled — they keep the version they
/// reached, and an operator's edit to one now survives a pod roll.
///
/// The call stays because the reconcile contract is still a port method
/// with two adapters and its own tests, and because the stats line is
/// where a platform kind reappearing as a Rust literal would announce
/// itself. Retiring reconcile outright is a separate change.
///
/// Logs the stats line on every boot so operators can see the
/// reconcile decision land in real time.
///
/// Each inserted/republished row records `jobs.kind.published`
/// with the row (registry-events invariant), attributed to the
/// named `bootstrap-reconciler` automation at a clock-routed
/// "now" — a boot-time reconcile in sim mode stamps sim time.
async fn reconcile_platform_workflows<R: JobsRepository>(
    registry: &dyn boss_jobs::WorkflowRegistry,
    jobs: &R,
    clock: &Arc<dyn boss_clock_client::ClockClient>,
) {
    use boss_jobs::registry::platform_workflows;
    let defaults = platform_workflows();
    let actor = boss_core::actor::ActorId::Automation("bootstrap-reconciler".into());
    let now = boss_clock_client::now_from(clock).await;
    match registry.bootstrap_reconcile(&defaults, &actor, now).await {
        Ok(stats) => {
            info!(
                inserted = stats.inserted,
                republished = stats.republished,
                preserved = stats.preserved,
                unchanged = stats.unchanged,
                rejected = stats.rejected,
                total = defaults.len(),
                "reconciled platform Workflows"
            );
            if stats.rejected > 0 {
                // A shipped default that fails the viability lint is
                // a code bug, not an operational one — the reconcile
                // already refused to seed it and named it at ERROR.
                tracing::error!(
                    rejected = stats.rejected,
                    "platform Workflow default(s) failed the viability lint and were NOT seeded"
                );
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "platform Workflow reconcile failed");
        }
    }
    verify_registry_viability(registry, jobs).await;
}

/// Boot-time viability check over the station registry — the sibling
/// of [`verify_registry_viability`], for the queues rather than the
/// protocols, under the same contract.
///
/// Never exits and never writes. Until 2026-09-08 this retired each
/// unviable row at boot — a persisted write from a boot path, the
/// same defect class that took the system of record down twice on
/// 2026-09-07 through the Workflow check (packet 7752e636). A boot
/// check reports; it does not act. A failure of the CHECK itself is
/// logged and start continues: the station registry is a read surface
/// over packets, and losing the check is not a reason to take the
/// jobs API down. See `boss_jobs::station_quarantine`.
async fn verify_station_viability(stations: &dyn boss_jobs::StationRegistry) {
    match boss_jobs::station_quarantine::check_active_stations_viable(stations).await {
        Ok(report) if !report.unviable.is_empty() => {
            tracing::error!(
                unviable = report.unviable.len(),
                active = report.checked,
                "started with unviable active station(s) — each is named above; nothing was \
                 retired, service is up"
            );
        }
        Ok(_) => {}
        Err(e) => {
            tracing::error!(error = %e, "boot station viability check could not complete; starting anyway");
        }
    }
}

/// Boot-time viability re-verification: every active Workflow in the
/// registry must still pass the viability lint. A previously-valid
/// spec can become invalid if an upstream StepType's enum domain
/// changes.
///
/// Never exits and never writes. This used to `exit(1)` on the first
/// bad row — one registry row, whole-service outage (2026-08-13) —
/// and then to auto-retire unpinned rows and refuse to start over
/// pinned ones, which on 2026-09-07 crash-looped the system of record
/// over one pinned `incident-post-mortem` Job and silently retired a
/// live `publish-to-github`. A boot check reports; it does not act.
/// See `boss_jobs::workflow_quarantine`.
async fn verify_registry_viability<R: JobsRepository>(
    registry: &dyn boss_jobs::WorkflowRegistry,
    jobs: &R,
) {
    match boss_jobs::workflow_quarantine::check_active_workflows_viable(registry, jobs).await {
        Ok(report) if !report.unviable.is_empty() => {
            tracing::error!(
                unviable = report.unviable.len(),
                active = report.checked,
                "started with unviable active Workflow(s) — each is named above; nothing was \
                 retired, service is up"
            );
        }
        Ok(_) => {}
        Err(e) => {
            // The check itself could not run. Losing the check is not
            // a reason to take the system of record down.
            tracing::error!(error = %e, "boot viability check could not complete; starting anyway");
        }
    }
}
