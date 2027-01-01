//! boss-dispatcher — core service that reacts to the record: the rules
//! runner and the schedule runner. It names nobody to a step (backlog
//! e1eaf72b). See lib.rs for the architectural rationale.

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use boss_calendar_client::ReqwestCalendarClient;
use boss_dispatcher::config::DispatcherConfig;
use boss_dispatcher::http::{HttpState, router};
use boss_dispatcher::liveness::DispatcherLiveness;
use boss_dispatcher::rules::dead_letter::{DeadLetterSink, JobsApiDeadLetters};
use boss_dispatcher::rules::handler::HandlerRegistry;
use boss_dispatcher::rules::helpers_inventory::InventoryHelpers;
use boss_dispatcher::rules::jobs_spawn::JobsSpawn;
use boss_dispatcher::rules::registry::{
    Registry as RuleRegistry, load_active_rules, rules_changed, rules_fingerprint, wait_for_rules,
};
use boss_dispatcher::rules::runner::RulesRunner;
use boss_dispatcher::rules::schedule_runner::{DEFAULT_CATCHUP_CAP, ScheduleRunner};
use boss_dispatcher::rules::seed::{SeedHeadline, seed_authored_rules};
use boss_dispatcher_handlers::handlers::{
    bill_payment_batch::BillPaymentBatch,
    cadence_silence::CadenceSilenceSweep,
    chore_file_reds::ChoreFileReds,
    claims_retention_watch::ClaimsRetentionWatch,
    commerce_invoice_issue::CommerceInvoiceIssue,
    credential_issuer,
    credential_rotate_cloudflare_tunnel::CredentialRotateCloudflareTunnel,
    credential_rotate_forgejo::CredentialRotateForgejo,
    credential_rotate_github_app::CredentialRotateGitHubApp,
    credential_rotate_launcher::CredentialRotateLauncher,
    credential_rotate_lifecycle_observer::CredentialRotateLifecycleObserver,
    credential_rotate_ops_runner::CredentialRotateOpsRunner,
    credential_rotate_self_issued::{self, CredentialRotateSelfIssued},
    dispatch_refusal_rate::DispatchRefusalRate,
    dns_observe::DnsObserve,
    estate_alarm::EstateAlarm,
    estate_compare::EstateCompare,
    estate_recover::EstateRecover,
    gate_resolve::GateResolve,
    inventory_bill_approve::InventoryBillApprove,
    inventory_overhead_absorb::InventoryOverheadAbsorb,
    inventory_parts_consume::InventoryPartsConsume,
    inventory_po_place::InventoryPoPlace,
    inventory_receive::InventoryReceive,
    jobs_age_out_step::JobsAgeOutStep,
    jobs_agent_step_overdue::JobsAgentStepOverdue,
    jobs_auto_park::JobsAutoPark,
    jobs_changes_alarm_retirement::JobsChangesAlarmRetirement,
    jobs_changes_repair_watch::JobsChangesRepairWatch,
    jobs_changes_return_the_build::JobsChangesReturnTheBuild,
    jobs_clear_waiting::JobsClearWaiting,
    jobs_complete_linked_step::JobsCompleteLinkedStep,
    jobs_complete_step::JobsCompleteStep,
    jobs_complete_step_from_record::JobsCompleteStepFromRecord,
    jobs_complete_step_matching::JobsCompleteStepMatching,
    jobs_converge_trains_on_rolled::JobsConvergeTrainsOnRolled,
    jobs_dock_red_returns_the_build::JobsDockRedReturnsTheBuild,
    jobs_end_qualification_with_its_car::JobsEndQualificationWithItsCar,
    jobs_end_unlaunched_car::JobsEndUnlaunchedCar,
    jobs_end_wait_on_flag::JobsEndWaitOnFlag,
    jobs_factory_idle_watch::JobsFactoryIdleWatch,
    jobs_flight_overdue::JobsFlightOverdue,
    jobs_hand_off_to_station::JobsHandOffToStation,
    jobs_held_review_age_watch::JobsHeldReviewAgeWatch,
    jobs_idle_actor_watch::JobsIdleActorWatch,
    jobs_nominate_car_reviewer::JobsNominateCarReviewer,
    jobs_nominate_station_seat::JobsNominateStationSeat,
    jobs_nominate_untriaged_batch::JobsNominateUntriagedBatch,
    jobs_offer_ready_batch::JobsOfferReadyBatch,
    jobs_open_due_observations::JobsOpenDueObservations,
    jobs_proof_only_priority::JobsProofOnlyPriority,
    jobs_receipt_overdue::JobsReceiptOverdue,
    jobs_reclaim_abandoned_step::JobsReclaimAbandonedStep,
    jobs_reconcile_readiness::JobsReconcileReadiness,
    jobs_refresh_source_gate::JobsRefreshSourceGate,
    jobs_release_executor_refused::JobsReleaseExecutorRefused,
    jobs_release_on_review::JobsReleaseOnReview,
    jobs_reoffer_waiting::JobsReofferWaiting,
    jobs_retire_folded_cars::JobsRetireFoldedCars,
    jobs_retract_matching::JobsRetractMatching,
    jobs_return_stranded_review::JobsReturnStrandedReview,
    jobs_run_car_probes::JobsRunCarProbes,
    jobs_silent_session_watch::JobsSilentSessionWatch,
    jobs_subjob_resolve::JobsSubjobResolve,
    jobs_supersede_by_next::JobsSupersedeByNext,
    jobs_supersede_stale_unsigned::JobsSupersedeStaleUnsigned,
    jobs_sweep_resource_leases::JobsSweepResourceLeases,
    jobs_unheld_review_watch::JobsUnheldReviewWatch,
    jobs_urgent_item_watch::JobsUrgentItemWatch,
    jobs_urgent_pin_watch::JobsUrgentPinWatch,
    ledger_bill_approve::LedgerBillApprove,
    ledger_keg_deposit_settle::LedgerKegDepositSettle,
    ledger_payroll_run_submit::LedgerPayrollRunSubmit,
    ledger_tax_accrue::LedgerTaxAccrue,
    ledger_tax_remit::LedgerTaxRemit,
    machine_gate_asked_alarm::MachineGateAskedAlarm,
    messages_expire_for_job::MessagesExpireForJob,
    messages_expire_notices::MessagesExpireNotices,
    messages_notify::MessagesNotify,
    messages_notify_job_terminal::MessagesNotifyJobTerminal,
    network_census::NetworkCensus,
    ops_discover_remedies::OpsDiscoveredRemedies,
    ops_file_remedies::OpsFileRemedies,
    ops_file_tag_release::OpsFileTagRelease,
    ops_judge::OpsJudge,
    ops_queue_alarm::OpsQueueAlarm,
    packaging_allocate::PackagingAllocate,
    packet_budget_cohort::PacketBudgetPoll,
    people_hire::PeopleHire,
    people_terminate::PeopleTerminate,
    policy_apply_signed_change::PolicyApplySignedChange,
    policy_check_refusals_alarm::PolicyCheckRefusalsAlarm,
    policy_coverage_alarm::PolicyCoverageAlarm,
    pools_observe_rosters::PoolsObserveRosters,
    products_consume::ProductsConsume,
    products_consume_from_invoice::ProductsConsumeFromInvoice,
    products_produce::ProductsProduce,
    retro_cancel_absent::RetroCancelAbsent,
    retro_open::RetroOpen,
    rule_drift_alarm,
    sensor_poll::{CredentialValues, SensorPoll, SensorSource},
    shipping_create::ShippingCreate,
    station_queue_growth::StationQueueGrowth,
    stripe_balance::StripeBalance,
    stripe_charges::StripeCharges,
    stripe_payouts::StripePayouts,
    sweep_empty_decisions::MaintenanceSweepInspect,
    sweep_judge_report::MaintenanceSweepJudge,
    verdict_streak::VerdictStreak,
    webhook_notify::WebhookNotify,
};
use tokio::net::TcpListener;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

/// `registry` with each rule attributed to its station's dispatcher row
/// (design 3d91184f D2, backlog 096a4354), read off the active station
/// tree and the automation rows in the dispatcher's own database.
///
/// FAIL CLOSED, AND NEVER FATAL. A read that fails attributes nothing,
/// and a rule whose walk is refused carries nothing: its firing record
/// keeps the shape it had before this design rather than naming the root
/// row for a station nobody resolved. Each is logged by name. Neither
/// stops a runner, because attribution is a record and the rules are the
/// work — and nothing here reaches what a write signs as (D3).
async fn attributed(pool: &sqlx::PgPool, registry: RuleRegistry) -> RuleRegistry {
    use boss_jobs::agents::port::AgentsRegistry;
    use boss_jobs::stations::StationRegistry;
    let stations = boss_jobs::stations::PgStations::new(pool.clone())
        .list_active()
        .await;
    let automations = boss_jobs::agents::postgres::PgAgents::new(pool.clone())
        .list_automations()
        .await;
    match (stations, automations) {
        (Ok(stations), Ok(automations)) => {
            let (registry, refused) = registry.attributed(&stations, &automations);
            for why in &refused {
                warn!(rule = %why, "dispatcher rule not attributed to a station's dispatcher row; its firings name none");
            }
            info!(
                rules = registry.rules().len(),
                unattributed = refused.len(),
                "dispatcher rules attributed to their stations' dispatcher rows"
            );
            registry
        }
        (Err(e), _) => {
            warn!(error = %e, "station tree unread: no dispatcher firing is attributed until the next rebind");
            registry
        }
        (_, Err(e)) => {
            warn!(error = %e, "automation rows unread: no dispatcher firing is attributed until the next rebind");
            registry
        }
    }
}

/// Publish the authored rule registry into `dispatcher_rules`, waiting
/// out a boot race rather than accepting one as final.
///
/// The pool above connects or the process exits, so the database is
/// reachable by the time this runs — but on a BRAND NEW deployment the
/// `dispatcher_rules` table may not exist yet, because `migrate.sh` is
/// still applying. A single attempt that lost that race would leave
/// every rule this tree authors and no migration seeds absent until
/// something restarted the dispatcher, and nothing would: the same shape
/// as the one-shot rule load that dead-aired the runner forever
/// (backlog 823fcb22). So it retries a bounded number of times and then
/// reports, loudly.
async fn seed_rules_with_retry(
    pool: &sqlx::PgPool,
    dir: &std::path::Path,
) -> Result<boss_dispatcher::rules::seed::SeedReport, boss_dispatcher::rules::registry::RegistryError>
{
    const ATTEMPTS: usize = 5;
    const BETWEEN: std::time::Duration = std::time::Duration::from_secs(3);
    let mut last = None;
    for attempt in 1..=ATTEMPTS {
        match seed_authored_rules(pool, dir).await {
            Ok(report) => return Ok(report),
            Err(e) => {
                if attempt < ATTEMPTS {
                    tracing::warn!(
                        attempt,
                        error = %e,
                        "seeding the dispatcher-rule registry failed — retrying (the \
                         schema may still be applying on a fresh deployment)"
                    );
                    tokio::time::sleep(BETWEEN).await;
                }
                last = Some(e);
            }
        }
    }
    Err(last.expect("at least one attempt ran"))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .compact()
        .init();

    let cfg = DispatcherConfig::default();
    info!(
        nats_url = %cfg.nats_url,
        jobs_api_url = %cfg.jobs_api_url,
        people_api_url = %cfg.people_api_url,
        inventory_api_url = %cfg.inventory_api_url,
        "boss-dispatcher starting"
    );

    // The one constructor every service uses (design ad9519bc car 1,
    // CLAUDE.md 9a): a dark bus retries in the background instead of
    // failing here, and the durable stream is re-ensured on reconnect.
    // `bus` stays bound for the whole of main, because that re-ensure
    // lives only as long as a clone of the bus does.
    let bus = boss_nats::NatsEventBus::connect(&cfg.nats_url)
        .await
        .with_context(|| format!("connecting to NATS at {}", cfg.nats_url))?;
    let jetstream = bus.jetstream();

    // `--reset-stream`: dev/regen one-shot. Drop the durable buffer (and its
    // consumers) and recreate it empty, then exit — so a fresh regen doesn't
    // replay the previous run's events against the just-reset database.
    if std::env::args().any(|a| a == "--reset-stream") {
        boss_nats::durable::reset_stream(&jetstream)
            .await
            .context("resetting BOSS_EVENTS stream")?;
        info!("BOSS_EVENTS stream reset; exiting");
        return Ok(());
    }
    // No boot-time ensure of the durable stream here (backlog 2e45840a,
    // design ad9519bc car 2). It used to be fatal, so a dark NATS exited
    // the dispatcher 5-15 s after car 1 had made its connect survive
    // one. The bus ensures the stream on EVERY (re)connect, and the
    // durable consumers below open through a capped-backoff retry, so
    // the dispatcher waits for the bus instead: /api/dispatcher/readyz
    // reads "rules not running" until they bind.

    // Shared consumer liveness — the rules loops mark it; /api/dispatcher/readyz
    // reads it. Lets readiness probes see the consumers actually bound, not
    // just the process answering /health.
    let live = Arc::new(DispatcherLiveness::default());
    // The StepType registry the marker and gate handlers classify kinds
    // by. It rode on the matchmaker's context until that was retired
    // (backlog e1eaf72b).
    let step_registry = Arc::new(boss_jobs::step_registry::StepRegistry::v1());

    // Postgres pool — the dispatcher loads its rule registry from the
    // append-only versioned `dispatcher_rules` table (replacing the legacy
    // rules.toml file) and serves it at /api/dispatcher/rules.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&cfg.postgres_url)
        .await
        .with_context(|| "connecting to Postgres for the dispatcher rule registry")?;

    // THE REGISTRY IS DERIVED FROM THE TREE, and this is where the
    // derivation runs (backlog 41ba00cd, CLAUDE.md §9a). A dispatcher
    // rule used to be written twice — a file under
    // `infra/dispatcher/rules/` and a hand-written row INSERTed into the
    // table by a migration — with nothing deriving one from the other,
    // so the tree
    // could say a rule existed while the running system enforced
    // something else and nothing reported a difference. The authored
    // directory is now the single definition: this seeds what it declares
    // and the table does not have, and retires what it no longer names.
    // Adding a rule is dropping a file in; no migration writes rules.
    //
    // IT RUNS HERE because the dispatcher is the one process that already
    // holds both halves — the pool and `BOSS_DISPATCHER_RULES` (the image
    // carries it at /opt/boss/infra/dispatcher/rules, which the read
    // surface already reads each rule's `why` from) — and it restarts on
    // every converge, so a merged rule file is live one deploy later with
    // no separate seed container to schedule.
    //
    // IT LOGS AND STARTS, NEVER REFUSES. A boot guard that declines to
    // start over registry content took the system of record down twice on
    // 2026-09-07; the rules this seed could not write are named in the
    // journal and the dispatcher proceeds on whatever the table holds.
    // Its failure mode is therefore "no change", never "no rules".
    match cfg.authored_rules_dir.as_deref() {
        Some(dir) => match seed_rules_with_retry(&pool, dir).await {
            Ok(report) => {
                // "Wrote nothing" is not "matches" (backlog 732c3cf9): the
                // line said "already matches ... present=88" over four
                // rules edited without a version bump.
                match report.headline() {
                    SeedHeadline::Seeded => info!(
                        dir = %dir.display(),
                        inserted = ?report.inserted,
                        retired = ?report.retired,
                        present = report.present.len(),
                        drifted = report.drifted.len(),
                        "seeded the dispatcher-rule registry from the authored directory"
                    ),
                    SeedHeadline::Matches => info!(
                        dir = %dir.display(),
                        present = report.present.len(),
                        "dispatcher-rule registry already matches the authored directory"
                    ),
                    SeedHeadline::Differs => tracing::warn!(
                        dir = %dir.display(),
                        present = report.present.len(),
                        drifted = report.drifted.len(),
                        behind = report.behind.len(),
                        rejected = report.rejected.len(),
                        "dispatcher-rule registry does NOT match the authored directory — \
                         each rule that differs is named below"
                    ),
                }
                for d in &report.drifted {
                    tracing::warn!(
                        rule = %d.name,
                        version = d.version,
                        row_status = %d.status,
                        fields = ?d.fields,
                        "the authored rule file DIFFERS from the live row at its own version — \
                         it was edited without a version bump, so its edit is NOT in effect; \
                         bump `version` in the file"
                    );
                }
                // Said as a packet too, beside the boot and never in
                // front of it: a boot line is read by nobody, and a boot
                // that waited on the jobs API would be an arm that needs
                // the patient.
                if !report.drifted.is_empty() {
                    let owner: Arc<dyn boss_core::platform_owner::PlatformOwner> = Arc::new(
                        boss_people_client::ReqwestPlatformOwner::new(cfg.people_api_url.clone()),
                    );
                    tokio::spawn(rule_drift_alarm::file_at_boot(
                        cfg.jobs_api_url.clone(),
                        owner,
                        report.drifted.clone(),
                    ));
                }
                for (name, authored, live) in &report.behind {
                    tracing::warn!(
                        rule = %name,
                        authored_version = authored,
                        live_version = live,
                        "the authored rule file is BEHIND the live registry — someone \
                         published this rule through the API without writing the file \
                         back; the live version is left alone"
                    );
                }
                for (name, reason) in &report.rejected {
                    tracing::error!(
                        rule = %name,
                        reason = %reason,
                        "an authored rule did NOT reach the registry"
                    );
                }
            }
            Err(e) => tracing::error!(
                error = %e,
                dir = %dir.display(),
                "could not seed the dispatcher-rule registry from the authored \
                 directory — NOTHING was written; the registry is whatever the \
                 table already holds, which may be missing rules this tree authors"
            ),
        },
        None => tracing::error!(
            "BOSS_DISPATCHER_RULES is unset, so the authored rule registry cannot be \
             read and the `dispatcher_rules` table cannot be derived from it — this \
             deployment enforces whatever rows it already has, and a rule added to the \
             tree will never arrive"
        ),
    }

    // Load the rule registry from `dispatcher_rules` and start the rules
    // runner alongside the legacy role-assignment loop. They share the NATS
    // connection but subscribe to disjoint topics — the legacy loop owns
    // jobs.step.>, the runner owns whatever the registry declares.
    // Wait out an empty-at-boot rules table instead of accepting it
    // as final (823fcb22 mechanism 2: the one-shot load raced the
    // seed and the runner dead-aired forever). 60s covers any honest
    // init; past it we proceed empty, loudly.
    // The RAW rows are kept alongside the compiled registry: the
    // cadence-silence sweep derives half its roster from the rules the
    // dispatcher is ENFORCING (their schedules and dedup guards), and
    // `Registry::from_raw` compiles the `when` source away.
    let (registry, enforced_rules) = match wait_for_rules(
        &pool,
        std::time::Duration::from_secs(2),
        std::time::Duration::from_secs(60),
    )
    .await
    .and_then(|raw| {
        let enforced = raw.rules.clone();
        RuleRegistry::from_raw(raw).map(|registry| (registry, enforced))
    }) {
        Ok((registry, enforced_rules)) => {
            info!(
                rule_count = registry.rules().len(),
                "rules registry loaded from dispatcher_rules"
            );
            (Some(registry), enforced_rules)
        }
        Err(e) => {
            warn!(error = %e, "failed to load dispatcher_rules registry; runner not started");
            (None, Vec::new())
        }
    };
    // Authoring can check a corrective version even if the active rules
    // did not load. The runners still require a loaded rule registry.
    let handler_names = {
        let handlers = {
            let mut handlers = HandlerRegistry::new();
            // WHO THE PLATFORM'S PACKETS ARE FILED TO (backlog 3c23662d):
            // the platform owner, read from the people registry through
            // the one port and cached for this process — never a literal
            // person. Every alarm handler and auto-park share this one.
            let platform_owner: Arc<dyn boss_core::platform_owner::PlatformOwner> = Arc::new(
                boss_people_client::ReqwestPlatformOwner::new(cfg.people_api_url.clone()),
            );
            handlers.register(JobsSpawn::new(cfg.jobs_api_url.clone()));
            // Auto-park: on a gate-run's green `gate-verdict` step, file
            // the car the `--park-*` intent describes, so a gate-green
            // branch never strands unparked. Its gate-step stamp
            // (dock-queue-time) is the green event's own instant, so it
            // holds no clock (2b03a2df). Inert until a rule on
            // `step.done.gate-verdict` is published.
            // The raiser the estate series was recorded for: a HARD
            // finding persisting N consecutive comparisons becomes an
            // urgent packet (a5adfb99). Inert until a rule on
            // jobs.estate.compared is published.
            handlers.register(EstateAlarm::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The half that closes (ef421cd3): an alarm whose finding
            // has been ABSENT from N consecutive comparisons of its
            // series completes its own triage step as `stale`. Reads
            // the same series the raiser reads; needs no clock — the
            // recovery instant is the record's own.
            handlers.register(EstateRecover::new(cfg.jobs_api_url.clone()));
            // A DECLARED cadence with no packet files an alarm
            // (ecca2f43). The estate alarm hears a host that stopped
            // being observed; this hears a CHORE that stopped running —
            // the ML batch dead 23 nights (e109f57e) and the
            // five-minute unit observer quiet four days (408c81f6),
            // both found by hand. Its roster has two sources, both
            // registry data: the declared intervals on its own rule
            // row's args (the timer-executed chores) and the cadences
            // DERIVED from the clock rules that spawn packets — eight of
            // which were off the roster by construction until cf0f5e2d,
            // three families of them silent for nine to nineteen days.
            // That is why it is handed the enforced rules: it also reads
            // each one's dedup guard, so a cadence blocked by an
            // undrained packet is reported as SUPPRESSED, naming the
            // packet. The ages it measures are anchored on its firing
            // day's midnight, not a clock read (2b03a2df).
            handlers.register(CadenceSilenceSweep::new(
                cfg.jobs_api_url.clone(),
                enforced_rules,
                platform_owner.clone(),
            ));
            handlers.register(
                boss_dispatcher_handlers::handlers::board_lock_alarm::BoardLockAlarm::new(
                    cfg.jobs_api_url.clone(),
                    platform_owner.clone(),
                ),
            );
            handlers.register(
                boss_dispatcher_handlers::handlers::station_dead_end_alarm::StationDeadEndAlarm::new(
                    cfg.jobs_api_url.clone(),
                    platform_owner.clone(),
                ),
            );
            handlers.register(
                boss_dispatcher_handlers::handlers::station_feed_alarm::StationFeedAlarm::new(
                    cfg.jobs_api_url.clone(),
                    platform_owner.clone(),
                ),
            );
            handlers.register(JobsAutoPark::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The other end of an admitted car (backlog 366c9fb1): a run
            // or item that ends before any gate ends the car built for
            // it, through `abandoned`.
            handlers.register(JobsEndUnlaunchedCar::new(cfg.jobs_api_url.clone()));
            // A folded car's end (design 2f75d67d D2, backlog 6e6ab9ac): its
            // carrier's train arrived, so it retires `landed-twin`.
            handlers.register(JobsRetireFoldedCars::new(cfg.jobs_api_url.clone()));
            // The week's retros (design 3613f0af, backlog 1dffde5d):
            // one department-retro per department the departments
            // registry holds, read at fire time through
            // GET /api/departments (backlog 80a77466 — it served the
            // employee Class drawer until then), and
            // the platform's own protocol-retro under the same ISO-week
            // window, judged against the firing's own day (`_day`, not a
            // clock read — 2b03a2df). Inert until a scheduled rule names it
            // (infra/dispatcher/rules/department-retros-weekly.toml).
            handlers.register(RetroOpen::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            handlers.register(RetroCancelAbsent::new(cfg.jobs_api_url.clone()));
            // D7 delegate-subjob write-back: on a child Job's
            // close, resolve the parent delegate-subjob step.
            handlers.register(JobsSubjobResolve::new(cfg.jobs_api_url.clone()));
            // A closed Job wakes its waiters: clears metadata.waiting_on
            // (the '*' job edge) so blocked steps re-evaluate (e9291570).
            handlers.register(JobsClearWaiting::new(cfg.jobs_api_url.clone()));
            // A train arriving runs each boarded car's recorded probe:
            // files one ops-request per probed car for the forge's
            // ops-runner (28ac45ab). Inert until a rule on
            // jobs.job.closed names it.
            handlers.register(JobsRunCarProbes::new(cfg.jobs_api_url.clone()));
            handlers.register(JobsReconcileReadiness::new(cfg.jobs_api_url.clone()));
            // A pool that frees re-offers the oldest step waiting in its
            // line (backlog 587f395a): an exhausted pool means wait, and
            // this is the release that ends one.
            handlers.register(JobsReofferWaiting::new(cfg.jobs_api_url.clone()));
            handlers.register(DispatchRefusalRate::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // A claims-history retention pass refused or stalled past its
            // bound files one alarm (backlog 604eae6d).
            handlers.register(ClaimsRetentionWatch::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            handlers.register(StationQueueGrowth::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // Lapsed resource leases expire through the jobs API's sweep
            // door: FLOW released, STOCK an obligation (backlog 3aeaf08c).
            handlers.register(JobsSweepResourceLeases::new(cfg.jobs_api_url.clone()));
            // Every roster pool is observed through the people service's
            // door, so `people:*` capacity is the roster's count, never
            // unknown for want of a caller (backlog a6cb448a).
            handlers.register(PoolsObserveRosters::new(cfg.people_api_url.clone()));
            // The empty-decisions sweep runs itself: on the sweep's
            // Inspect checklist becoming ready, scan open packets for
            // approval decisions that recorded nothing, complete the
            // checklist, and route (action_needed) to Remediate or Clear
            // (ee8ec68a — mechanical inspections become automation).
            handlers.register(MaintenanceSweepInspect::new(cfg.jobs_api_url.clone()));
            // The host-measured sweeps judge themselves from the verb's
            // answer: on an ops-request closing `answered`, read its
            // `verdict:` line and, for the sweep it was filed for,
            // complete the Inspect checklist when clean or write the
            // finding onto the open step when not (970c0c94). Which
            // (target, verb) pair ride the rule row.
            handlers.register(MaintenanceSweepJudge::new(cfg.jobs_api_url.clone()));
            // An answered ops-request's verdict line files the NEXT
            // verb, with args: on the close, match the rule's
            // `verdict_pattern` against the run step's output, evaluate
            // its `when` over the named groups, and spawn `then_verb
            // then_args` on `then_host` linked back by `for_check` — or
            // note on the judged request why nothing was filed
            // (a1d3c762: publish-drift's --for-real by rule). Every noun
            // rides the rule row, so the next verb chain is a rule file.
            // Reads the verb's EXIT before its output (53f54b3f): a
            // measurement that did not finish chains nothing, and files
            // an urgent packet to the platform owner instead.
            handlers.register(OpsJudge::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The reader the ops-runner's queue gauge was built for
            // (a45b38c1): every five minutes, read the open ops-request
            // queue itself and file `ops_queue:<host>` when a host's
            // oldest waiting request is past five of the runner's own
            // cadences — silent (a dead or wedged runner) or not
            // draining — and withdraw it when the queue drains. It
            // reads the queue, not the runner, so a dead runner is seen.
            handlers.register(OpsQueueAlarm::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The build node's capacity alarm (backlog 2b7c78f8): every
            // closed check-pod-scheduling request raises or clears
            // `capacity:<node>` and `unknown:<node>`, ordered by the
            // requests' own SoR admission stamps.
            handlers.register(
                boss_dispatcher_handlers::handlers::scheduling_alarm::SchedulingAlarm::new(
                    cfg.jobs_api_url.clone(),
                    platform_owner.clone(),
                ),
            );
            // An answered flag ends the step wait that named it (0c41987b).
            handlers.register(JobsEndWaitOnFlag::new(cfg.jobs_api_url.clone()));
            // The one write of a signed privilege change (design 71f1113a,
            // backlog 844aa03d), asked for in the signer's name.
            handlers.register(PolicyApplySignedChange::new(
                cfg.jobs_api_url.clone(),
                cfg.policy_api_url.clone(),
            ));
            // The coverage backstop (design 1c4e42e1, backlog 47aed706):
            // hourly, read the policy service's coverage and file one
            // alarm per control no real person holds — the routes no
            // write path sees (a migration, a seed, a restore). It
            // refuses nothing; the guards wait for DR readiness.
            handlers.register(PolicyCoverageAlarm::new(
                cfg.policy_api_url.clone(),
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The lapsed-grant watch (backlog b8e75382 R3): hourly, read
            // the policy check's refusal tally and file one alarm when a
            // service's Read on policy-rule has lapsed — answered today,
            // every door 503 under `enforce` — and one when the tally is
            // full. It refuses nothing.
            handlers.register(PolicyCheckRefusalsAlarm::new(
                boss_ports::url("events"),
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The watch on asks (backlog d653e090): hourly, read the
            // machine gate's durable window and file one alarm when a
            // value no slot holds was asked about by a caller that is
            // neither this dispatcher nor a depositor the rule names.
            // The roster is the rotation's own: every gated port. It
            // refuses nothing.
            handlers.register(MachineGateAskedAlarm::new(
                boss_ports::url("events"),
                cfg.jobs_api_url.clone(),
                boss_ports::all()
                    .filter(|s| boss_core::machine_gate::is_gated(s.name))
                    .map(|s| s.name.to_string())
                    .collect(),
                platform_owner.clone(),
            ));
            // A release packet's `tag` step going ready files the
            // forge's tag-release request itself — v<version> off the
            // packet, the newest closed train's merge_ref off the
            // record, the packet id as the `release` edge the
            // completing rule follows (89c95245: the last hand act on
            // a release). Inert until a rule on step.ready.task names
            // it with the packet kind and step slug.
            handlers.register(OpsFileTagRelease::new(cfg.jobs_api_url.clone()));
            // An estate finding files the passkey-gated request of
            // every verb whose file declares it remedies that finding
            // (backlog 3df309bf): the pairing is data on the verb, so a
            // new remedy is a verb-file edit, not a rule. Files only a
            // verb that runs under a passkey on its rendered plan.
            handlers.register(OpsFileRemedies::new(cfg.jobs_api_url.clone()));
            handlers.register(OpsDiscoveredRemedies::new(cfg.jobs_api_url.clone()));
            // A chore that closed red opens one backlog-item per RED
            // route on its recorded step (ac3270c7): on the close, parse
            // `RED <route> <kind>: <error>` lines off the step the rule
            // names, dedup by route against the open board, file the
            // rest carrying the design id, and note on the chore what
            // was filed. Which chore, which step and which design ride
            // the rule row. Files to the platform owner like every
            // alarm handler.
            handlers.register(ChoreFileReds::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            handlers.register(ChoreFileReds::new_for_recorded_field(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // A chore whose step has read the same verdict on its newest
            // N completed runs files ONE backlog-item (ada4d019): boss-gcp's
            // deposit-key audit reading `unverified` tick after tick was
            // read by nothing. The count is read back from the packets;
            // which kind, step, word and N ride the rule row.
            handlers.register(VerdictStreak::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // A closing Job completes the open step it was authorized
            // by, on the Job its declared edge names — the merged car
            // → feedback-packet obligation (2c4ae549). Generic: which
            // edge and which steps ride the rule row. Files to the
            // platform owner when a rule asks for the failure mode
            // (f47861a5: a FAILED verb annotates the step and alerts).
            handlers.register(JobsCompleteLinkedStep::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // A closing Job completes a step on every open packet whose
            // RECORDED step metadata matches a value it carries — the
            // converge that records a site's hash making the packet
            // that published it `live` (c34583cb). Generic: kind, the
            // two steps, the field and the path ride the rule row, and
            // the rule is the tenant's.
            handlers.register(JobsCompleteStepMatching::new(cfg.jobs_api_url.clone()));
            // The cluster-deploy-runner's mid-run `rolled` report
            // completes `converged` on the train whose merge it rolled,
            // checked against the running jobs API's own build commit —
            // the train no longer waits for the next two-minute
            // reconcile, which stays the safety net (090720c3).
            handlers.register(JobsConvergeTrainsOnRolled::new(cfg.jobs_api_url.clone()));
            // A fact that answers a machine-filed item withdraws every
            // open packet carrying its key — a redelivered or resolved
            // dead letter closes the item filed for its outbox row
            // (ac0a0abd). Generic: kind, key, value and what the act
            // says ride the rule row; the close is common::retraction.
            handlers.register(JobsRetractMatching::new(cfg.jobs_api_url.clone()));
            // A clock rule completes an open step on every packet of a
            // kind that has gone silent past a bound — an agent-run
            // whose builder died is a packet that ages (c87fb59b car 2).
            // Generic: kind, step, the bound and what to write ride the
            // rule row; the tick's own `_at` is the clock.
            handlers.register(JobsAgeOutStep::new(cfg.jobs_api_url.clone()));
            // A step going ready is completed from a record its own
            // packet already holds — an agent-run's pre-green report
            // lands on the green instead of waiting for a second one
            // (b951c00a). Generic: kind, step, which key is the record
            // and which fields it fills ride the rule row.
            handlers.register(JobsCompleteStepFromRecord::new(cfg.jobs_api_url.clone()));
            // The same age read aimed at REAL WORK (078ddcb0): a step on
            // an agent in a workflow the rule declares, waiting past its
            // bound, files one urgent alarm — a payout post sat 63.6h on
            // the agent inside a flat list of ~180. Which workflows and
            // how many hours ride the rule row; it files and withdraws
            // its own alarm and never touches the late step.
            handlers.register(JobsAgentStepOverdue::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The same age read for a review NOBODY holds (f0e604dc): a
            // ready reviewer step past its pinned `duration_hours` files
            // one alarm per station, held while it stays open. Which
            // kind, which profile and which slugs wait only when marked
            // ride the rule row; it never touches the late steps. The
            // alarm is assigned to nobody, so the platform owner is told
            // by a direct inbox message (35dabc3d).
            handlers.register(JobsUnheldReviewWatch::new(
                cfg.jobs_api_url.clone(),
                cfg.messages_api_url.clone(),
                platform_owner.clone(),
            ));
            // An urgent nomination nobody starts (3eb1d84d): one alarm for
            // the rule's station, naming each pin and why it stands. The
            // same row declares the exits `boss dispatch` may take past it.
            handlers.register(JobsUrgentPinWatch::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The pre-board held-review queue also ages after a claim.
            handlers.register(JobsHeldReviewAgeWatch::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The WHOLE factory stopped (5627a4e1): no car gate for the
            // bound while declared ready work waits files one alarm per
            // idle episode and sends the platform owner a direct inbox
            // message — the reader the per-actor alarms lacked on
            // 2026-11-17. The bound and the ready steps ride the row.
            handlers.register(JobsFactoryIdleWatch::new(
                cfg.jobs_api_url.clone(),
                cfg.messages_api_url.clone(),
                platform_owner.clone(),
            ));
            // An open packet whose sign-off is unsigned and whose own
            // later reading names a newer tree than it measured is
            // superseded by a fresh one (design 62f27539 C1, backlog
            // 44caee88: d91c2b7b sat seven days frozen on d88cf723).
            // Which kind, steps and reading ride the rule row.
            handlers.register(JobsSupersedeStaleUnsigned::new(cfg.jobs_api_url.clone()));
            // The full main gate a publish approval shows is read again
            // while nobody has decided it (backlog 44db84f6: b27e9627
            // said `pending` eleven hours after its gate closed). Which
            // step and which known gate ride the rule rows.
            handlers.register(JobsRefreshSourceGate::new(cfg.jobs_api_url.clone()));
            // An open packet of a recurring kind is superseded once a
            // newer one stands on its Subject (design 47c74967 Q4,
            // backlog 21679131). Which kind rides the rule row.
            handlers.register(JobsSupersedeByNext::new(cfg.jobs_api_url.clone()));
            // An unheld qualification ends when its car has left the set
            // one may be opened on (backlog d5676e2d).
            handlers.register(JobsEndQualificationWithItsCar::new(
                cfg.jobs_api_url.clone(),
            ));
            // A required reading stands ready once its window has ended
            // (design 236e5c94, backlog c1203e84).
            handlers.register(JobsOpenDueObservations::new(cfg.jobs_api_url.clone()));
            handlers.register(JobsReceiptOverdue::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The same alarm shape for flights (design c4c2a607): a
            // flight past its observe period with no verdict, or decided
            // and not cleaned out of the code. Which steps and how many
            // days ride the rule row; it files and withdraws its own
            // alarm and never touches the flight.
            handlers.register(JobsFlightOverdue::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The routing half of the same judgement (a3397b01): a
            // step whose named executor run DIED is released back to
            // `ready` and nobody's, a bound AFTER the death was
            // recorded — two facts, so the release is readable in the
            // record before it happens. Generic: the run kind, its
            // step, the value that means dead, the edge key and the
            // second bound all ride the rule row.
            handlers.register(JobsReclaimAbandonedStep::new(cfg.jobs_api_url.clone()));
            // The same release for a hold the step's PINNED executor
            // declaration refuses (231cb747): judged by the claim
            // door's own predicate, on the assignment marker and hourly
            // for standing residue, with an `executor_refused` note. A
            // person on a `role:` step is judged on the people roster,
            // through the claim door's own roster adapter (c17dec0f).
            handlers.register(JobsReleaseExecutorRefused::new(
                cfg.jobs_api_url.clone(),
                cfg.people_api_url.clone(),
            ));
            // The stranded-review return (eb86a174): a ready review
            // nominated to its car's builder, or unclaimed past the
            // rule's bound, goes back to its station's queue for any
            // admissible reviewer to pull. The kind, the profile and the
            // bound ride the rule row.
            handlers.register(JobsReturnStrandedReview::new(cfg.jobs_api_url.clone()));
            // The alarm's reader (3eb9526b, design 3f6b579f slice 5): an
            // alarm item's ready triage step is nominated to the one
            // agent the registry seats at the station that owns it. The
            // station and the alarm lanes ride the rule row.
            handlers.register(JobsNominateStationSeat::new(cfg.jobs_api_url.clone()));
            // The hand-off (074cb7c8 car 2, design ac03ddee): a ready
            // at-station step is handed to the station it names through
            // the admit door, which judges the station and records a
            // refusal on the step.
            handlers.register(JobsHandOffToStation::new(cfg.jobs_api_url.clone()));
            // A held or landed car's reviewer (95f660c1, design 3f6b579f
            // slice 2): a ready review is nominated to the first row the
            // review doors admit that did not build the car, judged by
            // `boss_jobs::review_nominee`; a car no row may review files
            // one telemetry alarm naming its builders and requirement.
            handlers.register(JobsNominateCarReviewer::new(
                cfg.jobs_api_url.clone(),
                platform_owner.clone(),
            ));
            // The backlog's triage reader on a clock (69461314, design
            // 3f6b579f slice 7): the oldest untriaged items topped up to
            // a batch on the same seat. Station, batch and the stop ride
            // the rule row.
            handlers.register(JobsNominateUntriagedBatch::new(cfg.jobs_api_url.clone()));
            // Ready folds offered as one batch (84d94505, design
            // 47c74967 D1): up to ten design folds to the seat that
            // holds the folding station's work. Kind, step, station and
            // thresholds ride the rule row.
            handlers.register(JobsOfferReadyBatch::new(cfg.jobs_api_url.clone()));
            // The urgent-item watch (9788e22d): an urgent item's build
            // claimed with no open run and no car in flight past a bound
            // is released the same way, and an urgent item open for days
            // with landed cars or many runs asks once for a finish line.
            // Which priorities and every bound ride the rule row.
            handlers.register(JobsUrgentItemWatch::new(cfg.jobs_api_url.clone()));
            // An urgent item owing only its proof in production goes to
            // the rule's `to`, and back when work returns (0e13e3b4).
            handlers.register(JobsProofOnlyPriority::new(cfg.jobs_api_url.clone()));
            // The ACTOR half beside it (861360bc): an agent holding a
            // READY urgent nomination with no run open and none moved
            // inside the bound files one alarm naming the actor, the
            // held work, its last run and its session's last prompt.
            // Which priorities and the minutes ride the rule row; it
            // files and never routes; it tells the platform owner by a
            // direct inbox message (35dabc3d).
            handlers.register(JobsIdleActorWatch::new(
                cfg.jobs_api_url.clone(),
                cfg.messages_api_url.clone(),
                platform_owner.clone(),
                Arc::new(boss_people_client::ReqwestPeopleClient::new(
                    cfg.people_api_url.clone(),
                )),
                Arc::new(boss_clock_client::WallClockClient),
            ));
            // The BUSY half beside it (628dc540): an agent holding
            // claimed work whose open work-session has had no write of
            // its own for the bound — a factory stopped at a model limit
            // — files one alarm naming the actor, the silence and its
            // last note, and withdraws it when the session is written
            // again. The bound and the ignored key prefix ride the row.
            // The platform owner is told by a direct inbox message
            // (35dabc3d).
            handlers.register(JobsSilentSessionWatch::new(
                cfg.jobs_api_url.clone(),
                cfg.messages_api_url.clone(),
                platform_owner.clone(),
            ));
            // A held car's dispatched reviewer recording RELEASE asks the
            // release door as the rule (design 393bdef6 Q1, backlog
            // 0cfc57e6): the door's judge decides, and a refusal is
            // recorded on the car's review step. Inert until the rule
            // on jobs.job.updated names it.
            handlers.register(JobsReleaseOnReview::new(cfg.jobs_api_url.clone()));
            // The same verdict's CHANGES half (backlog c2b21676): the
            // item's build goes back to its station, nobody's, for a
            // builder to pull as the car's repair; `boss dispatch`
            // judges the repair at the pull. Inert until the rule on
            // jobs.job.updated names it.
            handlers.register(JobsChangesReturnTheBuild::new(cfg.jobs_api_url.clone()));
            // The same return judged again every hour, and an alarm per
            // held CHANGES car with no repair gate-run past the row's
            // bound (205ce78a): the verdict's own write is the only
            // trigger above, and a build whose run closed later, or a
            // return nobody pulled, was never judged again.
            handlers.register(JobsChangesRepairWatch::new(
                cfg.jobs_api_url.clone(),
                cfg.messages_api_url.clone(),
                platform_owner.clone(),
            ));
            handlers.register(JobsChangesAlarmRetirement::new(cfg.jobs_api_url.clone()));
            // The same return for a car the dock stopped re-gating after
            // two reds in a row on one check (backlog 8f3d731a): the
            // item's build back at its station, the failing check
            // attached. Inert until the rule on jobs.job.updated names it.
            handlers.register(JobsDockRedReturnsTheBuild::new(cfg.jobs_api_url.clone()));
            // System-completes zero-duration, no-role markers
            // (trigger / outcome / milestone) the moment they go
            // Ready, so a Job flows past its structural checkpoints
            // without an executor. Shares the dispatcher's StepType
            // registry to classify markers (vs. real no-role work
            // like `task`).
            handlers.register(JobsCompleteStep::new(
                cfg.jobs_api_url.clone(),
                step_registry.clone(),
            ));
            // Agent gate executor: on step.ready for a gate kind
            // (demand-gate / availability-gate), read real
            // finished-goods stock, decide the outcome, and complete
            // the gate with it — computer-speed, no workforce slot.
            // Shares the StepType registry to classify gates.
            handlers.register(GateResolve::new(
                cfg.jobs_api_url.clone(),
                cfg.products_api_url.clone(),
                step_registry.clone(),
            ));
            // The credential broker's Forgejo rotation (7ee101aa first
            // leg): on a rotation packet's scope step
            // (step.done.credential-rotation), mint→install→verify→
            // revoke via the issuer's admin API + a name-scoped k8s
            // Secret write, recording each phase on the packet itself.
            // Both dependencies degrade to Unconfigured — the handler
            // stays registered (an UnknownHandler aborts EVERY co-fired
            // rule's dispatch) and a firing rule dead-letters naming
            // the missing knob instead. A client that could not be BUILT
            // degrades through Unconfigured::at_boot, which says so as an
            // error now rather than at the first rotation (backlog
            // 3107bfb1).
            {
                use credential_issuer::{
                    AccessApps, CloudflareApi, CloudflareTunnels, ForgeTokenIssuer, ForgejoAdmin,
                    KubeSecretStore, SecretStore, Unconfigured, WorkloadRestarter, ZoneRecords,
                };
                let issuer: Arc<dyn ForgeTokenIssuer> = match &cfg.broker_forgejo_token {
                    Some(root) => {
                        match ForgejoAdmin::new(cfg.broker_forge_url.clone(), root.clone()) {
                            Ok(admin) => admin,
                            Err(e) => Unconfigured::at_boot(format!(
                                "credential broker has no forge admin client: {e}"
                            )),
                        }
                    }
                    None => Unconfigured::at_boot_if_configured(
                        "credential broker unconfigured: BOSS_BROKER_FORGEJO_TOKEN unset \
                         (secret boss-credential-broker-root, key forgejo-token)"
                            .to_string(),
                        false,
                    ),
                };
                // One k8s client serves the Secret writes AND the
                // connector restart (the same ServiceAccount, two
                // name-scoped grants) — and its failure is said once,
                // whichever of the two reaches for it.
                let github_configured = cfg.broker_github_app_id.is_some()
                    || cfg.broker_github_app_installation_id.is_some()
                    || cfg.broker_github_app_private_key.is_some();
                let broker_configured = cfg.broker_forgejo_token.is_some()
                    || cfg.broker_cloudflare_token.is_some()
                    || github_configured;
                let kube = KubeSecretStore::in_cluster().map_err(|e| {
                    Unconfigured::at_boot_if_configured(
                        format!("credential broker has no in-cluster k8s credential: {e}"),
                        broker_configured,
                    )
                });
                let secrets: Arc<dyn SecretStore> = match &kube {
                    Ok(s) => s.clone(),
                    Err(unconfigured) => unconfigured.clone(),
                };
                handlers.register(CredentialRotateForgejo::new(
                    cfg.jobs_api_url.clone(),
                    issuer.clone(),
                    secrets.clone(),
                ));
                // The forge REGISTRY push token (backlog 683d7fe9, design
                // c8502e17): the same issuer, Secret store and rotation,
                // proved by a push the forge's container registry accepts
                // instead of a repository read. Its own handler name, so
                // a rule cannot choose a proof its token passes for the
                // wrong reason.
                handlers.register(CredentialRotateForgejo::registry(
                    cfg.jobs_api_url.clone(),
                    issuer,
                    secrets.clone(),
                ));
                // The Cloudflare Tunnel rotation (04e5f833): same
                // protocol, second issuer — the account API with the
                // Cloudflare root token from the same root Secret
                // (key cloudflare-token), the connector's Secret in
                // the boss namespace, and a rollout restart of the
                // declared connector Deployment.
                // ONE client serves the rotation AND the zone observer
                // below (zone reads and interlocked writes, and the
                // account's Access applications): the same root token
                // is the only credential that can read any of them.
                let (cloudflare, zone_reader, access_apps): (
                    Arc<dyn CloudflareTunnels>,
                    Arc<dyn ZoneRecords>,
                    Arc<dyn AccessApps>,
                ) = match &cfg.broker_cloudflare_token {
                    Some(root) => {
                        let api =
                            CloudflareApi::new(cfg.broker_cloudflare_api_url.clone(), root.clone());
                        (api.clone(), api.clone(), api)
                    }
                    None => {
                        let why =
                            "credential broker unconfigured: BOSS_BROKER_CLOUDFLARE_TOKEN unset \
                                   (secret boss-credential-broker-root, key cloudflare-token)"
                                .to_string();
                        (
                            Unconfigured::at_boot_if_configured(why.clone(), false),
                            Unconfigured::at_boot_if_configured(why.clone(), false),
                            Unconfigured::at_boot_if_configured(why, false),
                        )
                    }
                };
                let workloads: Arc<dyn WorkloadRestarter> = match &kube {
                    Ok(s) => s.clone(),
                    Err(unconfigured) => unconfigured.clone(),
                };
                handlers.register(CredentialRotateCloudflareTunnel::new(
                    cfg.jobs_api_url.clone(),
                    cloudflare,
                    secrets.clone(),
                    workloads,
                ));
                // The GitHub App issuer (design 76155676, backlog
                // 81eb6d4d): one-hour installation tokens minted from the
                // App root — three keys of the same root Secret, whole or
                // not at all. Incomplete, the handler is registered over
                // Unconfigured carrying the refusal that names every
                // missing key, so the refresh cadence records WHAT to
                // place on every firing instead of tripping UnknownHandler.
                let (github, installation_reader): (
                    Arc<dyn credential_issuer::GitHubAppIssuer>,
                    Arc<dyn credential_issuer::installation_read::InstallationReader>,
                ) = match credential_issuer::GitHubAppRoot::from_values(
                    cfg.broker_github_app_id.as_deref(),
                    cfg.broker_github_app_installation_id.as_deref(),
                    cfg.broker_github_app_private_key.as_deref(),
                )
                .and_then(|root| {
                    credential_issuer::GitHubApi::new(cfg.broker_github_api_url.clone(), root)
                }) {
                    Ok(api) => (api.clone(), api),
                    Err(why) => {
                        let fallback = Unconfigured::at_boot_if_configured(why, github_configured);
                        (fallback.clone(), fallback)
                    }
                };
                handlers.register(CredentialRotateGitHubApp::new(
                    cfg.jobs_api_url.clone(),
                    github,
                    secrets.clone(),
                ));
                handlers.register(
                    boss_dispatcher_handlers::handlers::credential_installation_observe::CredentialObserveInstallation::new(
                        &cfg.jobs_api_url, installation_reader,
                    ),
                );
                // The ops runner's credential (design f623e425 Q1, backlog
                // 1e50e66b): no issuer outside the estate — the handler
                // mints 32 random bytes into its host's `next` slot of the
                // Secret the jobs API's credential door mounts, verifies
                // through that door, and promotes to `current` once the
                // host records delivery. It needs only the Secret store.
                handlers.register(CredentialRotateOpsRunner::new(
                    cfg.jobs_api_url.clone(),
                    secrets.clone(),
                ));
                // A lifecycle observer's FIRST credential (design 38d4db5b
                // Q1, backlog 7bfa8db1): the same shape with no host — 32
                // random bytes into `<adapter>.current` of the Secret the
                // observer credential door reads, verified through that
                // door. It mints only where no slot ever held a value and
                // refuses every rotation for a person, so it revokes
                // nothing. Its rules are one per adapter
                // (broker-mints-the-<adapter>-lifecycle-observer-credential).
                handlers.register(CredentialRotateLifecycleObserver::new(
                    cfg.jobs_api_url.clone(),
                    secrets.clone(),
                ));
                // A factory seat launcher's FIRST credential (design
                // b1a57de0 option A, backlog 7bfa8db1): the same walk
                // behind the launcher credential door, into its own Secret
                // (broker-mints-the-<adapter>-launcher-credential).
                handlers.register(CredentialRotateLauncher::new(
                    cfg.jobs_api_url.clone(),
                    secrets.clone(),
                ));
                // Public preparation only; native human scope is checked
                // before storage access. Receiver enrollment is separate.
                handlers.register(
                    boss_dispatcher_handlers::handlers::broker_transport_key::CredentialPrepareSshDeposit::new(
                        &cfg.jobs_api_url,
                        secrets.clone(),
                        Arc::new(boss_dispatcher_handlers::handlers::broker_transport_key::RsaSshIssuer),
                    ),
                );
                // The self-issued estate machine token (design 6805c764,
                // car 3): no issuer and no root, so nothing to configure
                // but the Secret store — the value is generated here and
                // staged, promoted and revoked through the three slots
                // every service's machine gate accepts, read back from
                // those gates at 127.0.0.1 (this process runs in the pod
                // they run in).
                handlers.register(CredentialRotateSelfIssued::new(
                    cfg.jobs_api_url.clone(),
                    secrets.clone(),
                    credential_rotate_self_issued::LocalGates::from_ports(),
                ));
                // The zone observer (5e58922c, 198c5fe9): on a
                // dns-zone-observation packet's observe step, read the
                // account's Access applications and the zone with the
                // same root token, run the tree's comparator
                // (infra/cluster/dns/check-declared.sh, at
                // BOSS_DNS_DECLARATIONS in the image) over the records,
                // create an ABSENT declared Access application, apply a
                // zone record declaring `interlock = "access"` once its
                // application reads present with an allow policy, and
                // complete the step with a verdict per record and per
                // application; DRIFT or ABSENT on either files or
                // refreshes the dns_drift:<zone> estate alarm. Reads the
                // Secret store only to resolve a `tunnel:` reference to
                // its installed TunnelID.
                handlers.register(DnsObserve::new(
                    cfg.jobs_api_url.clone(),
                    zone_reader,
                    access_apps,
                    secrets,
                    cfg.dns_declarations_dir.clone(),
                    platform_owner.clone(),
                ));
            }
            // The first sensor (design 14c9b2ad, backlog 2d33e111): the
            // 5-minute platform cadence fires sensor.poll, which reads
            // the tenant-published sensor registry and, per due sensor,
            // its source adapter — Stripe's charges, with the restricted
            // read-only key from the broker's root Secret — recording
            // readings outside the audit log and opening the declared
            // packet per new one. An absent key is an alarm naming the
            // env var, not a silent skip. The second source (backlog
            // 21eb9516) reads the same account's paid payouts with the
            // same key; a sensor row picks one by its `source`.
            {
                let mut sources: std::collections::HashMap<String, Arc<dyn SensorSource>> =
                    std::collections::HashMap::new();
                sources.insert(
                    "stripe".to_string(),
                    Arc::new(StripeCharges::new(cfg.stripe_api_base.clone())),
                );
                sources.insert(
                    "stripe-payouts".to_string(),
                    Arc::new(StripePayouts::new(cfg.stripe_api_base.clone())),
                );
                // The first gauge (design 02894662, backlog e955e8e9):
                // the account's balance, read with the same key and
                // opened as nothing — the Finance station's Financial
                // accounts tab is a projection of its newest reading.
                sources.insert(
                    "stripe-balance".to_string(),
                    Arc::new(StripeBalance::new(cfg.stripe_api_base.clone())),
                );
                handlers.register(SensorPoll::new(
                    cfg.jobs_api_url.clone(),
                    sources,
                    CredentialValues::new().with(
                        "stripe-restricted-read",
                        "BOSS_BROKER_STRIPE_KEY",
                        cfg.broker_stripe_key.clone(),
                    ),
                    platform_owner.clone(),
                ));
            }
            handlers.register(PacketBudgetPoll::new(cfg.jobs_api_url.clone()));
            // Packaging allocation — splits a produced batch across formats by
            // demand and writes the packaged quantities, so the whole batch
            // always packages (WIP → FG, never dumped).
            handlers.register(PackagingAllocate::new(
                cfg.jobs_api_url.clone(),
                cfg.products_api_url.clone(),
            ));
            // Step-completion handlers — F15 migration. Each
            // is a pure HTTP client to the relevant public API.
            handlers.register(InventoryPoPlace::new(cfg.inventory_api_url.clone()));
            handlers.register(InventoryReceive::new(
                cfg.inventory_api_url.clone(),
                cfg.ledger_api_url.clone(),
            ));
            handlers.register(InventoryBillApprove::new(cfg.inventory_api_url.clone()));
            handlers.register(BillPaymentBatch::new(
                "inventory.bill.payment_batch",
                cfg.inventory_api_url.clone(),
                "/api/inventory/vendor-invoices/batch-pay",
            ));
            handlers.register(InventoryPartsConsume::new(cfg.inventory_api_url.clone()));
            // Production-overhead absorption (DR 1310 / CR <driver
            // expense>) sized rate_cents_per_bbl × batch bbl at runtime —
            // the rate rides the rule args, the batch size the job's own
            // data, so the seed stamps no amounts. Needs the jobs API for
            // the batch-bbl read.
            handlers.register(InventoryOverheadAbsorb::new(
                cfg.jobs_api_url.clone(),
                cfg.inventory_api_url.clone(),
            ));
            // FG cost basis is derived from the brew's real consumed-input
            // cost, not a plug. The drain-actual-wip basis drains exactly
            // what consume capitalized (the ledger's DR-1310 facts), so the
            // handler needs the jobs + inventory + ledger APIs.
            handlers.register(ProductsProduce::new(
                cfg.products_api_url.clone(),
                cfg.jobs_api_url.clone(),
                cfg.inventory_api_url.clone(),
                cfg.ledger_api_url.clone(),
            ));
            handlers.register(ProductsConsume::new(cfg.products_api_url.clone()));
            // Q2 (inventory-value-conservation): the consume owns COGS.
            // Every issued invoice's FG lines drain stock + recognize
            // COGS through the products surface, replacing commerce's
            // in-tx cross-module UPDATE + the invoice JE's COGS leg.
            handlers.register(ProductsConsumeFromInvoice::new(
                cfg.products_api_url.clone(),
            ));
            handlers.register(CommerceInvoiceIssue::new(cfg.commerce_api_url.clone()));
            handlers.register(ShippingCreate::new(cfg.shipping_api_url.clone()));
            // Outbound integration edge: forward matched events to a
            // configured external webhook (e.g. a regen's simulator
            // playing external counterparties). No-op when
            // BOSS_EVENT_WEBHOOK_URL is unset; the system stays
            // unaware of who, if anyone, is on the other end.
            handlers.register(
                WebhookNotify::new(cfg.webhook_url.clone())
                    .context("building the webhook.notify client")?,
            );
            handlers.register(LedgerTaxRemit::new(cfg.ledger_api_url.clone()));
            // Per-production tax accrual (DR 6550 / CR 2320), fired by a
            // tenant's rule when production completes — the liability
            // accrues at production time and the tenant's filing
            // Workflow drains it.
            handlers.register(LedgerTaxAccrue::new(cfg.ledger_api_url.clone()));
            // A reconciled container-return packet settles its deposit:
            // DR 1000 / CR 2400 at the fleet-out date, DR 2400 /
            // CR 1000 refund + CR 4150 forfeiture at the return date
            // (93f936b9, the full balance-sheet deposit model).
            handlers.register(LedgerKegDepositSettle::new(
                cfg.jobs_api_url.clone(),
                cfg.ledger_api_url.clone(),
            ));
            handlers.register(LedgerPayrollRunSubmit::new(cfg.ledger_api_url.clone()));
            // General AP bills (rent/utilities/…) → ledger subledger.
            handlers.register(LedgerBillApprove::new(cfg.ledger_api_url.clone()));
            handlers.register(BillPaymentBatch::new(
                "ledger.bill.payment_batch",
                cfg.ledger_api_url.clone(),
                "/api/ledger/bills/pay-run",
            ));
            handlers.register(PeopleHire::new(cfg.people_api_url.clone()));
            handlers.register(PeopleTerminate::new(cfg.people_api_url.clone()));
            // Push notifier: step.ready.* -> message the role's
            // on-call member (the pull-side assignments query is
            // the actual work driver; this is awareness).
            // The packet-loss census (packet-loss.md, 9fb9904f): count
            // the network's conservation invariant on a clock and land
            // the counts as one jobs.network.census event per firing.
            // Report first — no raiser, no threshold; the series this
            // accumulates is what calibrates one later.
            handlers.register(NetworkCensus::new(cfg.jobs_api_url.clone()));
            // The estate comparison (59ef456a): declared vs observed,
            // fired by each jobs.estate.observed event, recorded as one
            // jobs.estate.compared event per observation. Report first
            // — the raiser comes later, calibrated on this series.
            handlers.register(EstateCompare::new(cfg.jobs_api_url.clone()));
            handlers.register(MessagesNotify::new(
                cfg.jobs_api_url.clone(),
                cfg.people_api_url.clone(),
                cfg.messages_api_url.clone(),
            ));
            // The filer hears how their packet ended, on ANY terminal
            // (David, 2026-08-11: the system may close feedback
            // without the filer approving, but must always tell them
            // the terminal state). Same messages surface, so the
            // deterministic id dedupes on redelivery.
            handlers.register(MessagesNotifyJobTerminal::new(
                cfg.jobs_api_url.clone(),
                cfg.messages_api_url.clone(),
            ));
            // Retire the notifications about a job once it closes
            // (David, 2026-08-14). Unread signals only — the port
            // carries why a direct never expires with the job.
            handlers.register(MessagesExpireForJob::new(cfg.messages_api_url.clone()));
            // ...and the step notifier's own notices — directs among
            // them — once their step ends or their job closes (backlog
            // 0b2bac00: 83 of David's 90 direct notices pointed at
            // completed steps).
            handlers.register(MessagesExpireNotices::new(cfg.messages_api_url.clone()));
            handlers
        };
        let handler_names = handlers.names().into_iter().map(str::to_owned).collect();
        if let Some(registry) = registry {
            let helpers = Arc::new(InventoryHelpers::new(
                cfg.inventory_api_url.clone(),
                cfg.jobs_api_url.clone(),
            ));
            // Both runners rebuild per reload iteration below. The
            // schedule runner shares the SAME handlers (jobs.spawn et
            // al.) + the SAME parsed registry as the event runner — only
            // the trigger differs (clock day vs NATS event). Both are
            // Clone (handlers are Arc'd; the registry is parsed Exprs).
            //
            // Live reload (backlog `1e576baf`): the registry used to be
            // frozen at boot, so an authored rule silently did nothing
            // until the next restart. This supervision loop polls a
            // content fingerprint of `dispatcher_rules` and, when it
            // moves, aborts both runners and rebuilds them from a fresh
            // load — rebinding the durable consumer in case the topic
            // set grew. Aborting mid-event is safe by the existing
            // delivery contracts: an unACK'd JetStream message
            // redelivers after ack_wait, an unadvanced log-tail cursor
            // re-presents its row, and handlers are idempotent.
            //
            // Log-as-the-bus, stage 1 (transactional-audit-log Q6):
            // `BOSS_RULES_SOURCE=log` tails audit_log by id cursor
            // instead of the JetStream durable consumer. Default stays
            // jetstream until the cutover is observed on the
            // playground; the flip is one systemd drop-in, the
            // rollback is deleting it.
            let rules_source =
                std::env::var("BOSS_RULES_SOURCE").unwrap_or_else(|_| "jetstream".into());
            let fp = rules_fingerprint(&pool).await.unwrap_or_else(|e| {
                warn!(error = %e, "initial rules fingerprint failed; first poll will reload");
                String::new()
            });
            let js_for_rules = jetstream.clone();
            let clock_url = cfg.clock_api_url.clone();
            let calendar = Arc::new(ReqwestCalendarClient::new(cfg.calendar_api_url.clone()));
            let live_rules = live.clone();
            let pool_rules = pool.clone();
            let dead_letters: Arc<dyn DeadLetterSink> =
                JobsApiDeadLetters::new(cfg.jobs_api_url.clone());
            // Every rule firing is recorded (backlog b14afc48), through
            // the dispatcher's own pool — the same one the log tail and
            // the schedule cursor use. Until this landed the reactive
            // layer was the one machine on the IT world map that could
            // not say when it last fired, so the hop it moves could not
            // be told stopped from quiet.
            let firings: Arc<dyn boss_dispatcher::rules::firings::FiringSink> = Arc::new(
                boss_dispatcher::rules::firings::PgFirings::new(pool.clone()),
            );
            tokio::spawn(async move {
                let mut registry = registry;
                let mut fp = fp;
                loop {
                    use boss_dispatcher::rules::delivery;
                    let cutovers = if rules_source == "log"
                        && !delivery::lane_rules(&registry).is_empty()
                    {
                        Err("independent delivery lanes require JetStream; log transport is unsupported".to_string())
                    } else {
                        delivery::bind_lanes(&pool_rules, &js_for_rules, &registry).await
                    };
                    let cutovers = match cutovers {
                        Ok(value) => value,
                        Err(error) => {
                            tracing::error!(%error, "rules delivery cutover unavailable; consumers remain stopped, no fallback");
                            live_rules.mark_rules_stopped();
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                            if let Ok(next) = load_active_rules(&pool_rules)
                                .await
                                .and_then(RuleRegistry::from_raw)
                            {
                                registry = next;
                            }
                            continue;
                        }
                    };
                    live_rules.configure_delivery_lanes(&cutovers.ready);
                    live_rules.configure_delivery_lane_refusals(&cutovers.refused);
                    for (lane, error) in &cutovers.refused {
                        tracing::error!(%lane, %error, "delivery lane binding refused; other consumers and schedules continue; reconciliation retries on registry reload");
                    }
                    let cutovers = cutovers.ready;
                    // Each rule's firings name its station's dispatcher
                    // row (design 3d91184f D2), read afresh at every
                    // rebind. Attribution only: the writes still sign
                    // rule:<name> (D3).
                    let running = attributed(&pool_rules, registry.clone()).await;
                    let runner = Arc::new(RulesRunner {
                        delivery_routes: Some(delivery::pg_routes(pool_rules.clone())),
                        registry: running.clone(),
                        handlers: handlers.clone(),
                        helpers: helpers.clone(),
                        // A dead-letter lands on its packet (`a9c498eb`):
                        // a step a machine owed and did not deliver is
                        // annotated with the rule, handler, attempt count
                        // and error, so it stops looking like a step whose
                        // turn has not come — and so the record outlives
                        // this pod's log. Best-effort; see
                        // boss_dispatcher::rules::dead_letter.
                        dead_letters: Some(dead_letters.clone()),
                        // Counted on the liveness surface whether or not
                        // the annotation could land (8834804a): the six
                        // packet-less topics and a failed write both
                        // leave a number at /api/dispatcher/health.
                        live: Some(live_rules.clone()),
                        // Best-effort and after the settle: a firing
                        // row that cannot be written never redelivers a
                        // side effect that landed.
                        firings: Some(firings.clone()),
                    });
                    let mut ev = tokio::task::JoinSet::new();
                    {
                        let live = live_rules.clone();
                        let runner = runner.clone();
                        if rules_source == "log" {
                            let pool = pool_rules.clone();
                            ev.spawn(async move {
                                if let Err(e) = runner.run_log_tail(pool, live).await {
                                    tracing::error!(error = %e, "rules log tail exited with error");
                                }
                            });
                        } else {
                            let js = js_for_rules.clone();
                            ev.spawn(async move {
                                if let Err(e) = runner.run(js, live).await {
                                    tracing::error!(error = %e, "rules runner exited with error");
                                }
                            });
                        }
                    }
                    for lane in cutovers {
                        let runner = runner.clone();
                        let js = js_for_rules.clone();
                        let live = live_rules.clone();
                        ev.spawn(async move {
                            let name = lane.lane.clone();
                            if let Err(error) = runner.run_delivery(js, live.clone(), Some(lane)).await {
                                live.mark_delivery_lane(&name, false);
                                tracing::error!(%error, lane = %name, "independent rules consumer exited");
                            }
                        });
                    }
                    // Clock-driven schedule runner: fires schedule-triggered
                    // rules on sim-day boundaries off the clock SSE feed.
                    // No-op (returns immediately) when the registry has no
                    // schedule rules.
                    let schedule_runner = Arc::new(ScheduleRunner {
                        registry: running,
                        handlers: handlers.clone(),
                        helpers: helpers.clone(),
                        clock_url: clock_url.clone(),
                        pool: pool_rules.clone(),
                        calendar: calendar.clone(),
                        catchup_cap: DEFAULT_CATCHUP_CAP,
                        // The same record the event runner writes
                        // (4b175523): until this the rules list could
                        // only say "not recorded" of a scheduled rule.
                        firings: Some(firings.clone()),
                        owed: Arc::new(boss_dispatcher::rules::owed_firings::PgOwedFirings::new(
                            pool_rules.clone(),
                        )),
                    });
                    let sched = {
                        let live = live_rules.clone();
                        tokio::spawn(async move {
                            if let Err(e) = schedule_runner.run(live).await {
                                tracing::error!(error = %e, "schedule runner exited with error");
                            }
                        })
                    };
                    fp = rules_changed(&pool_rules, &fp, std::time::Duration::from_secs(30)).await;
                    info!(
                        "dispatcher_rules changed — reloading the registry and rebinding runners"
                    );
                    ev.abort_all();
                    while ev.join_next().await.is_some() {}
                    live_rules.mark_rules_stopped();
                    live_rules.configure_delivery_lanes(&[]);
                    sched.abort();
                    let _ = sched.await;
                    match load_active_rules(&pool_rules)
                        .await
                        .and_then(RuleRegistry::from_raw)
                    {
                        Ok(next) => {
                            info!(rule_count = next.rules().len(), "rules registry reloaded");
                            registry = next;
                        }
                        Err(e) => {
                            // Keep the running registry; the fingerprint has
                            // advanced, so a corrective write re-triggers.
                            tracing::error!(
                                error = %e,
                                "reloaded dispatcher_rules failed to parse; keeping the running registry"
                            );
                        }
                    }
                }
            });
        }
        Some(Arc::new(handler_names))
    };

    // The authored registry directory travels into the read surface so
    // `GET /api/dispatcher/rules` can answer WHY each enforced rule
    // exists — the one field the `dispatcher_rules` row does not hold.
    let firings_reader: Arc<dyn boss_jobs::dispatcher_firings::DispatcherFiringsRepository> =
        Arc::new(boss_jobs::dispatcher_firings::PgDispatcherFirings::new(
            pool.clone(),
        ));
    let policy = boss_policy_client::SimBypassPolicyClient::from_env(Arc::new(
        boss_policy_client::ReqwestPolicyClient::new("dispatcher", cfg.policy_api_url.clone()),
    ));
    let roles = Arc::new(boss_policy_client::role_reader::SnapshotRoleReader::new(
        boss_policy_client::role_service::SNAPSHOT_MAX_AGE,
        Arc::new(boss_policy_client::role_reader::MonotonicRoleSnapshotClock),
    ));
    let mode = Arc::new(boss_policy_client::role_reader::MountedReportMode::mount());
    let source = Arc::new(boss_policy_client::role_reader::HttpRoleReader::new(
        cfg.jobs_api_url.clone(),
        cfg.people_api_url.clone(),
        boss_policy_client::User::service("dispatcher"),
    )?);
    let wiring = boss_policy_client::role_service::assemble(
        "dispatcher",
        "/api/dispatcher/actor-role-reports",
        policy,
        roles.clone(),
        mode.clone(),
        boss_events::role_tally::durable("dispatcher", mode.clone(), Some(&pool)),
    );
    let policy = wiring.policy;

    let app = router(HttpState {
        live,
        pool: pool.clone(),
        authored_rules_dir: cfg.authored_rules_dir.clone(),
        // What the handlers registered above emit — declared beside their
        // code, not in core (backlog ec40e269).
        cascade: Arc::new(boss_dispatcher_handlers::cascade::cascade()),
        handler_names,
        // `GET /api/dispatcher/schedule` (design ea906603): its scope
        // gate, the clock and calendars the schedule runner fires by,
        // and the firing record's one reader.
        policy,
        clock: Arc::new(boss_clock_client::ReqwestClockClient::new(
            cfg.clock_api_url.clone(),
        )),
        calendar: Arc::new(ReqwestCalendarClient::new(cfg.calendar_api_url.clone())),
        firings: Some(firings_reader),
    })
    .merge(wiring.inventory);
    let bind: SocketAddr = cfg
        .http_bind
        .parse()
        .with_context(|| format!("invalid http_bind `{}`", cfg.http_bind))?;
    let listener = TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding HTTP listener on {bind}"))?;
    info!(addr = %bind, "boss-dispatcher HTTP listening (health-only surface)");
    // TWO exempt reads, the two boss-dispatcher's http.rs keeps open by
    // decision: `health`, and `readyz` — liveness numbers and flags, read
    // with no identity by the estate observer's dead-letter read, the OSS
    // quickstart's launch wait and a tenant sim's pre-Go gate. The gate
    // exempted `health` alone until backlog 37742794 (2026-10-06), so the
    // observer's read was a would-refuse fact every fifteen minutes and
    // enforce would have answered the alarm's own reader 401 — a watchdog
    // answered 401 goes blind (design 6805c764 choice 5). GET only, the
    // exact path; `readyz_answers_anyone_and_names_no_rule` holds what it
    // may say, and every_service_mounts_the_machine_gate.rs holds this
    // list to the observer's read.
    let app = boss_core::machine_gate::mount(
        app,
        "dispatcher",
        &["/api/dispatcher/health", "/api/dispatcher/readyz"],
        Some(boss_events::outbox::PgOutboxRecorder::shared(&pool)),
    );
    boss_policy_client::role_service::serve_with_refresh(
        listener,
        app,
        roles,
        source,
        mode,
        boss_policy_client::role_service::REFRESH_CADENCE,
        boss_policy_client::role_service::shutdown_signal(),
    )
    .await?;
    Ok(())
}
