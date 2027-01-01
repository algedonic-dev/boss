//! Axum HTTP handlers for the jobs API.
//!
//! Handlers are grouped by concern into submodules; this module owns
//! the shared `JobsApiState`, the router that wires every route, and
//! the helpers used across more than one concern.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Extension, Json, Router};
use boss_core::job::{Job, JobStatus, Step, StepStatus};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_policy_client::{Action, Decision, Pair, Resource, controls};

use boss_policy_client::{CurrentUser, PolicyClient};
use serde::{Deserialize, Serialize};

use crate::events;
use crate::in_memory::compute_job_status;
use crate::policy_glue::scope_matches;
use crate::port::{DepartmentFilter, JobFilter, JobScope, JobsRepository};
use crate::registry::{WorkflowError, WorkflowRegistry, WorkflowSpec};
use crate::step_plugins::{StepPluginError, StepPluginRegistry, StepPluginSpec};
use crate::step_registry::StepRegistry;

mod borders;
mod car_editor;
mod car_stop;
mod census;
mod claims_console;
mod delivery_evidence;
mod evidence_receipt;
mod externalise;
mod factory_seats;
mod file_an_ops_request;
mod file_the_request;
mod flags;
mod flights;
mod jobs;
mod kinds;
mod lease_sweep;
mod moves;
mod operating_rules;
mod plugins;
mod pools;
mod presence;
mod priority_bands;
mod priority_limit;
mod queue_age;
mod readiness;
mod refusals;
mod regions;
mod release;
mod reservation;
mod retire_twin;
mod routes;
mod rule_firings;
mod run_closure;
mod run_progress;
mod sensor_regions;
#[path = "operating_rule_show.rs"]
mod show_operating_rule;
mod signer;
mod sim_clock;
mod stations;
mod steps;
mod stock_return;
pub mod tenant;
mod terminal_report;
mod unfold;
mod yard;

use borders::*;
use census::*;
use flags::*;
use flights::*;
use jobs::*;
use kinds::*;
use moves::*;
use plugins::*;
use queue_age::*;
use refusals::*;
use regions::*;
use release::*;
use routes::*;
use rule_firings::*;
use sim_clock::*;
use stations::*;
use steps::*;
use terminal_report::*;
use yard::*;

pub use jobs::{ESTATE_PAGE_CEILING, ESTATE_PAGE_DEFAULT, FAILED_VERB_KEYS};
pub use moves::{MOVER_ACTOR, run_mover};
#[cfg(test)]
mod flow_gate;
mod map_warmer;
#[cfg(feature = "test-support")]
pub use boss_core::gateway_verifier::FixtureGatewayVerifier;
pub use map_warmer::{MapReadings, run_map_warmer};
pub use regions::MapReading;

const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 1000;
/// Cap for the sim workforce's bulk assigned-backlog pull — higher than
/// the My-Day `MAX_LIMIT` because the workforce legitimately wants the
/// whole assigned backlog in one round-trip, not a page.
const BULK_ASSIGNED_LIMIT: i64 = 50_000;

/// Shared state for jobs API handlers.
pub struct JobsApiState<R: JobsRepository, B: EventBus> {
    pub jobs: Arc<R>,
    pub claims_history: Option<Arc<dyn crate::claims_console::ClaimsHistory>>,
    /// Record-time retention is operational, independent of tenant business time.
    pub claims_history_clock: Arc<dyn boss_clock_client::ClockClient>,
    /// Evidence adapters selected only by declarations on the pinned protocol.
    /// The ones this API carries itself are added by
    /// [`JobsApiState::contracts_in_force`]; judge through that, never this.
    pub completion_contracts: crate::completion_contract::Contracts,
    pub bus: Arc<B>,
    pub publisher: DomainPublisher,
    pub step_registry: Arc<StepRegistry>,
    /// Cross-service client for row-level authorization. Plumb in a
    /// `ReqwestPolicyClient` in prod, `FakePolicyClient` in tests.
    pub policy: Arc<dyn PolicyClient>,
    /// Report-only comparisons of pure direct guards. Absent preserves the
    /// original predicates; presence never changes their returned answers.
    pub role_guards: Option<Arc<boss_policy_client::role_guard::RoleGuardReporter>>,
    /// Fresh registry roles for the write that reserves an immutable
    /// parent routing draft version.
    pub routing_draft_roles: Option<Arc<dyn boss_core::role_of_record::RoleOfRecord>>,
    /// Workflow registry — authored via /api/workflows. None until a
    /// caller wires the adapter in; endpoints respond with 503 in that
    /// case to keep the seam explicit.
    pub kind_registry: Option<Arc<dyn WorkflowRegistry>>,
    /// The live dispatcher rule registry, read by the workflow publish
    /// to draw the admission edges of the passkey rule
    /// ([`crate::publish_passkey`], backlog a4b57aca). None is a
    /// deployment that runs no dispatcher, where no rule admits anything,
    /// so only a row's own presence steps and `on_complete_create` count.
    pub publish_rules: Option<Arc<dyn crate::department::rules::DispatcherRules>>,
    /// The agents registry, read by two doors: the release door's native
    /// identity aliases (missing refuses aliases; an exact named releaser
    /// remains independent of this registry), and the tree read's
    /// machines, the automation rows that name each station (missing is
    /// the read's named gap `machines_unavailable`, backlog 096a4354).
    pub agents: Option<Arc<dyn crate::agents::AgentsRegistry>>,
    /// Step UX plugin registry — authored via /api/jobs/step-plugins.
    /// Same optionality semantics as `kind_registry`.
    pub plugin_registry: Option<Arc<dyn StepPluginRegistry>>,
    /// The job_edges registry (read-only; edges are declared in
    /// migrations). None → 503 on the read route.
    pub job_edges: Option<Arc<dyn crate::job_edges::JobEdgesRegistry>>,
    /// Station registry (station-tree.md) — the data-defined priority
    /// queues over packets. Same optionality semantics as
    /// `kind_registry`: None → 503 on the /api/stations routes and
    /// the claim path's station gate.
    pub stations: Option<Arc<dyn crate::stations::StationRegistry>>,
    /// Resource-pool registry — the live pools door (`/api/pools`,
    /// backlog f399458f). Same optionality as `stations`: None → 503 on
    /// the /api/pools routes, after policy has answered.
    pub pools: Option<Arc<dyn crate::pools::PoolRegistry>>,
    /// Cross-service client for the global calendar primitive
    /// (`docs/architecture-decisions.md` §Calendar). When set, scheduling
    /// steps that transition `ready → active` with full
    /// metadata (`scheduled_at`, `duration_minutes`, `assignee_id`)
    /// reserve the assignee's time; conflicts surface as 409.
    /// `None` keeps every existing test path working — the
    /// reservation hook is purely additive.
    pub calendar: Option<Arc<dyn boss_calendar_client::CalendarClient>>,
    /// SubjectKind registry client. When set, Job creates / updates
    /// with `subject = Subject::Custom { custom_kind }` validate
    /// `custom_kind` against the registry on writes. `None` skips the
    /// check — same opt-in shape as the calendar client; lets
    /// boss-jobs-api deploy independently of the subject-kinds rollout.
    pub subject_kinds: Option<Arc<dyn boss_subject_kinds_client::SubjectKindsClient>>,
    /// Subject-existence validator. When set, Job creates check the
    /// Subject's id against the relevant upstream service (people,
    /// assets, locations, inventory). `None` skips the check — same
    /// opt-in shape as the registry clients above; preserves the
    /// in-memory test path.
    pub subject_existence: Option<Arc<dyn crate::subject_existence::SubjectExistenceCheck>>,
    /// Human job-owner resolution (Q7). `None` skips — the
    /// in-memory test paths without an upstream roster.
    pub roster: Option<Arc<dyn crate::owner_resolution::RosterLookup>>,
    /// Authoritative clock. See `boss-clock-client`.
    pub clock: Arc<dyn boss_clock_client::ClockClient>,
    /// Cadence registry (read-only here). Wired so the yard-status
    /// read-model can render the boarding predicate from the same rows
    /// the conductor boards on — computed server-side, because the
    /// `/api/cadence/*` door is operator-only and a browser cannot reach
    /// it. `None` skips the predicate (tests / in-memory spike).
    pub cadence: Option<Arc<dyn crate::cadence::CadenceRepository>>,
    /// The dispatcher's firing record (read-only here, backlog
    /// b14afc48). The world map's borders name the machine that moves
    /// each hop and say when it last fired; for the one hop a
    /// dispatcher rule moves there was no record to read at all, so
    /// the most automated border on the map could not prove it ran.
    /// `None` → every dispatcher machine says the record could not be
    /// read, which is the honest answer and never a quiet rail.
    pub dispatcher_firings: Option<Arc<dyn crate::dispatcher_firings::DispatcherFiringsRepository>>,
    /// Delivery-policy registry (read-only here). Same reason as
    /// `cadence`: the yard status names the stall / red-train thresholds
    /// the conductor enforces, read from the live policy row rather than
    /// a constant.
    pub delivery: Option<Arc<dyn crate::delivery::DeliveryPolicyRepository>>,
    /// THE CLAIM DOOR'S BUDGET GATE (design c87fb59b car 3, backlog
    /// cb78818d): the agents registry and the run log, read together
    /// when a step with an agent block is claimed — the claimant's row
    /// (its cap, and the model a station capability compares) and its
    /// hour-window spend. `None` is a deployment without the two
    /// registries, where every claim is admitted exactly as before.
    pub agent_budget: Option<Arc<crate::agent_budget::BudgetDoor>>,
    /// The `schema_migrations` ledger, read on every `/api/jobs/health`
    /// so `capabilities.schema` says whether the database has been
    /// migrated to THIS build (design a5323701, backlog 7c298c34).
    /// `None` is a wiring without a database, where health reports no
    /// schema at all — absent, not `null`: nothing was tried.
    pub schema_ledger: Option<Arc<dyn crate::schema_level::SchemaLedger>>,
    /// How long health waits for that ledger before answering `null`.
    /// Every wiring sets [`crate::schema_level::READ_TIMEOUT`]; it is a
    /// field only so a test whose subject is the ledger's ANSWER can
    /// hand a backstop instead, and stop measuring the gate's database
    /// load (f10419f9).
    pub schema_read_timeout: std::time::Duration,
    /// The authority that verifies session cookies and presence tickets.
    /// A missing verifier refuses either credential (design 556ed190).
    pub gateway_verifier: Option<Arc<dyn boss_core::gateway_verifier::GatewayVerifier>>,
    /// THE MOVES RECORD (design e765b3fc §3, car M1): every packet whose
    /// place on the IT map changed, and the event that moved it — the
    /// store, the frames this replica's mover publishes to open streams,
    /// and the mover's status. `None` → 503 on `/api/yard/moves` and its
    /// stream, and the regions read's `undeclared` stays null.
    pub yard_moves: Option<Arc<crate::moves::MovesFeed>>,
    /// NEXT UP's credential rotations (design ea906603 Q3): the
    /// credentials registry, read-only here. `None` → the regions read's
    /// `next_up` says the registry could not be read, never that no
    /// rotation is coming.
    pub credentials: Option<Arc<dyn crate::credentials::CredentialsRegistry>>,
    /// The same telemetry port the existing sensor doors serve. Reads preserve
    /// their Operator/Auditor boundary; absent data is an unread map station.
    pub sensors: Option<Arc<dyn crate::sensors::Sensors>>,
    pub map_readings: Arc<MapReadings>,
}

impl<R: JobsRepository + 'static, B: EventBus> JobsApiState<R, B> {
    /// The completion contracts every completion door judges: the
    /// binary's adapters, plus the ones this API carries itself because
    /// they read nothing but its own repository — so no deployment, and
    /// no test state built on [`JobsApiState::minimal`], can serve a row
    /// that declares one while lacking its adapter (backlog 81dc0c39:
    /// `item-awaits-its-car-v1`, declared by `backlog-item`'s `build`).
    ///
    /// Only beside a protocol reader, as the binary's own adapters are:
    /// without one no declaration can be read, and a non-empty set with
    /// no reader refuses every completion (`completion_contract::validate`).
    pub(crate) fn contracts_in_force(&self) -> crate::completion_contract::Contracts {
        let mut contracts = self.completion_contracts.clone();
        if self.kind_registry.is_some() {
            use crate::agent_runs::evidence_only::{ACCEPTANCE_CONTRACT, EvidenceAcceptance};

            // Lost, every agent-run `building` completion is refused once
            // the row declaring it is published, not just evidence-only
            // (review a4bd0c01 F1; pinned by
            // tests/the_evidence_only_completion_is_refused_at_the_door.rs).
            contracts
                .entry(ACCEPTANCE_CONTRACT.into())
                .or_insert_with(|| Arc::new(EvidenceAcceptance));
            contracts
                .entry(crate::item_awaits_its_car::NAME.into())
                .or_insert_with(|| {
                    Arc::new(crate::item_awaits_its_car::ItemAwaitsItsCar {
                        jobs: self.jobs.clone(),
                    })
                });
            contracts
                .entry(crate::item_awaits_its_car::BUILD_EVIDENCE.into())
                .or_insert_with(|| {
                    Arc::new(crate::item_awaits_its_car::BuildEvidence {
                        cars: crate::item_awaits_its_car::ItemAwaitsItsCar {
                            jobs: self.jobs.clone(),
                        },
                        clock: self.clock.clone(),
                    })
                });
            contracts
                .entry(crate::required_observation::OBSERVE.into())
                .or_insert_with(|| {
                    Arc::new(crate::required_observation::Observe {
                        jobs: self.jobs.clone(),
                        clock: self.clock.clone(),
                    })
                });
            contracts
                .entry(crate::required_observation::REPAIR.into())
                .or_insert_with(|| {
                    Arc::new(crate::required_observation::Repair(
                        crate::item_awaits_its_car::ItemAwaitsItsCar {
                            jobs: self.jobs.clone(),
                        },
                    ))
                });
            contracts
                .entry(crate::backlog_draft_duplicate::NAME.into())
                .or_insert_with(|| {
                    Arc::new(crate::backlog_draft_duplicate::DraftDuplicate {
                        jobs: self.jobs.clone(),
                    })
                });
        }
        contracts
    }
}

impl<R: JobsRepository, B: EventBus> JobsApiState<R, B> {
    /// The required ports wired, every optional one absent — the base
    /// a test builds on (backlog 26a856d4).
    ///
    /// Use it as the tail of a functional-update literal and name only
    /// the ports the test actually exercises:
    ///
    /// ```ignore
    /// let state = JobsApiState {
    ///     kind_registry: Some(kinds),
    ///     ..JobsApiState::minimal(jobs, bus, publisher, policy, clock)
    /// };
    /// ```
    ///
    /// Why it exists: every optional dependency added to this struct
    /// cost ~65 struct-literal edits, because each test spelled every
    /// field. Car b14afc48 added one port and shipped 73 files, 63 of
    /// them the one line `dispatcher_firings: None,` — which buried
    /// the ten files that mattered. The next optional port is one line
    /// here instead.
    ///
    /// The five parameters are the ports with no sensible absence:
    /// without them the router cannot answer anything. `clock` is
    /// among them deliberately — a defaulted wall clock would make a
    /// test's time source implicit, and determinism is one of the five
    /// correctness properties, not a convenience.
    pub fn minimal(
        jobs: Arc<R>,
        bus: Arc<B>,
        publisher: DomainPublisher,
        policy: Arc<dyn PolicyClient>,
        clock: Arc<dyn boss_clock_client::ClockClient>,
    ) -> Self {
        Self {
            jobs,
            claims_history: None,
            claims_history_clock: clock.clone(),
            completion_contracts: Default::default(),
            bus,
            publisher,
            step_registry: Arc::new(crate::step_registry::StepRegistry::v1()),
            policy,
            role_guards: None,
            routing_draft_roles: None,
            clock,
            kind_registry: None,
            publish_rules: None,
            agents: None,
            plugin_registry: None,
            job_edges: None,
            stations: None,
            pools: None,
            calendar: None,
            subject_kinds: None,
            subject_existence: None,
            roster: None,
            cadence: None,
            dispatcher_firings: None,
            delivery: None,
            agent_budget: None,
            schema_ledger: None,
            schema_read_timeout: crate::schema_level::READ_TIMEOUT,
            gateway_verifier: None,
            yard_moves: None,
            credentials: None,
            sensors: None,
            map_readings: Arc::new(MapReadings::new()),
        }
    }
}

/// `GET /api/jobs/job-edges` — the declared job-to-job link fields.
/// Read-only: authoring an edge is a migration (it changes what the
/// write path refuses).
async fn list_job_edges<R: JobsRepository, B: EventBus>(
    State(state): State<Arc<JobsApiState<R, B>>>,
) -> Response {
    let Some(reg) = state.job_edges.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "job_edges registry not configured",
        )
            .into_response();
    };
    match reg.list().await {
        Ok(edges) => Json(edges).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

/// Build the jobs API router.
pub fn router<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: JobsApiState<R, B>,
) -> Router {
    router_shared(Arc::new(state))
}

/// The router over state already shared — so the binary can hand the
/// same state to the loops that run beside the routes ([`run_mover`]).
pub fn router_shared<R: JobsRepository + 'static, B: EventBus + 'static>(
    shared: Arc<JobsApiState<R, B>>,
) -> Router {
    // One layer over the whole router rather than a call at each of
    // `steps.rs`'s ~15 refusal sites, so a refusal added later cannot
    // silently go uncounted. It passes everything that is not a step
    // WRITE straight through without buffering. See http/refusals.rs.
    let refusals =
        axum::middleware::from_fn_with_state(shared.clone(), record_step_write_refusals::<R, B>);
    let tag_kinds = Extension(Arc::new(crate::tag_kinds::Registry::read()));
    Router::new()
        .route("/api/claims", get(claims_console::read::<R, B>))
        .route(
            "/api/claims/capacity",
            get(claims_console::capacity::<R, B>),
        )
        .route("/api/claims/waiting", get(claims_console::waiting::<R, B>))
        .route(
            "/api/claims/room",
            get(claims_console::dispatch_room::<R, B>),
        )
        .route(
            "/api/claims/{acquisition}/return",
            post(stock_return::return_stock::<R, B>),
        )
        .route("/api/jobs/health", get(health::<R, B>))
        .route(
            "/api/jobs/step-write-refusals",
            get(list_step_write_refusals::<R, B>),
        )
        .route("/api/jobs/summary", get(jobs_summary::<R, B>))
        .route("/api/jobs/daily-flow", get(jobs_daily_flow::<R, B>))
        .route(
            "/api/jobs/readiness",
            get(readiness::audit::<R, B>).post(readiness::reconcile::<R, B>),
        )
        // The clock rule's door to car 2b's lease sweep (backlog
        // 3aeaf08c): a lapsed lease releases FLOW and leaves STOCK as an
        // obligation. See http/lease_sweep.rs.
        .route(
            "/api/jobs/resource-leases/sweep",
            post(lease_sweep::sweep::<R, B>),
        )
        .route("/api/jobs/live", get(jobs_live::<R, B>))
        // Per kind: packets ever, open by version, newest terminal —
        // scoped to the caller, and never a stranger's to read
        // (backlogs 112c0535, 5eacf6db).
        .route("/api/jobs/kinds", get(jobs_kinds::<R, B>))
        .route("/api/jobs/tag-kinds", get(jobs_tag_kinds::<R, B>))
        .route("/api/jobs/sim-clock/pause", post(sim_clock_pause::<R, B>))
        .route("/api/jobs/sim-clock/resume", post(sim_clock_resume::<R, B>))
        .route(
            "/api/jobs/sim-clock/restart-epoch",
            post(sim_clock_restart_epoch::<R, B>),
        )
        .route("/api/jobs/sim-clock/stream", get(sim_clock_stream::<R, B>))
        .route("/api/jobs/assignments", get(list_assignments::<R, B>))
        // The flights read (design c4c2a607, backlog 73c31776): the
        // codes on for the CALLER, judged from the open packets that
        // carry a `flight` block against their pinned protocol rows. A
        // code it does not list is off.
        .route("/api/flights/mine", get(flights_mine::<R, B>))
        // A decision a job owes a person (design 59728673 car 1, backlog
        // 274148b2): the one writer of the job's reserved `flags` list,
        // and the read of the open ones the caller's scope reads.
        .route("/api/jobs/{id}/flags", post(post_job_flag::<R, B>))
        // Car 3: the person's answer, signed in as themselves (D6).
        .route(
            "/api/jobs/{id}/flags/{flag}/answer",
            post(post_flag_answer::<R, B>),
        )
        .route("/api/flags", get(list_flags::<R, B>))
        // Car 2: the open flags that reach one person's desk, walked up
        // the station line to the first seated person on every read.
        .route("/api/flags/desk/{person}", get(desk_flags::<R, B>))
        // The queue-age lens (2a0b034e): how long every outstanding
        // obligation — ready/active step on an open packet — has
        // waited. Read-only, own row shape; Job and Step untouched.
        .route("/api/jobs/queue-age", get(list_queue_age::<R, B>))
        // The yard status read-model (phase 0 of "Three planes: the
        // cluster is the system", docs/architecture-decisions.md): "what is the yard doing, and why?" answered from the
        // SoR in one payload — in-flight trains and their block reasons,
        // the dock, the boarding predicate computed from the live cadence
        // rows, recent arrivals. Read-only, own row shape; Job and Step
        // untouched, `terminal-report` and `queue-age` the precedents.
        .route("/api/yard/status", get(yard_status::<R, B>))
        // The IT system map's KPI read (design 0524fc95, car 1): eight
        // regions with count / state / trend, computed from the SAME
        // pass as the status above so the map, the yard and `boss
        // orient` cannot disagree.
        .route("/api/yard/regions", get(yard_regions::<R, B>))
        // The map's RAILS (design d2154293, car 2): one row per border
        // between two regions — what crosses it and how fast, what is
        // waiting to cross with each hold's reason, and the machine that
        // moves it with its last-fired time. Same pass as the regions
        // above; a border whose flow cannot be computed answers unknown,
        // never zero.
        .route("/api/yard/borders", get(yard_borders::<R, B>))
        // Every dispatcher rule's newest firing and its dead-letters —
        // the rules list's second reading of the record the borders
        // read, so a stalled rule no longer paints like an idle one
        // (backlog 43c4451a).
        .route("/api/yard/rule-firings", get(yard_rule_firings::<R, B>))
        // THE MOVES RECORD (design e765b3fc §3, car M1): every packet
        // whose place on the map changed and the event that moved it,
        // as a page after a seq and as a stream that resumes from one.
        .route("/api/yard/moves", get(yard_moves::<R, B>))
        .route("/api/yard/moves/stream", get(yard_moves_stream::<R, B>))
        // THE ROUTES (design e765b3fc §2b, car R2): every line the map
        // may draw, derived from the protocols, the declared hand-offs
        // and the moves record — each with the sources that support it.
        .route("/api/yard/routes", get(yard_routes::<R, B>))
        // The priority band registry (backlog 9ca42fe5, design 67f17da0
        // D5): the rows `boss_core::priority` holds, each with its range,
        // for the surfaces that explain a priority.
        .route(
            "/api/priority-bands",
            get(priority_bands::list_priority_bands::<R, B>),
        )
        .route("/api/jobs", get(list_jobs::<R, B>))
        .route("/api/jobs", post(create_job::<R, B>))
        .route("/api/jobs/steps/{step_id}", get(get_step_reference::<R, B>))
        .route("/api/jobs/{id}", get(get_job::<R, B>))
        .route(
            "/api/agent-runs/{id}/delivery-evidence",
            get(delivery_evidence::get::<R, B>),
        )
        // The run's own agent ends it on recorded evidence, with no car
        // or gate (design a0951d90 Q1, backlog dd49f300).
        .route(
            "/api/agent-runs/{id}/evidence-receipt",
            post(evidence_receipt::accept::<R, B>),
        )
        // When the run entered the closed interval it is in now, from the
        // audit log (design c70e1f02 Q1, backlog 76754cd7).
        .route(
            "/api/agent-runs/{id}/closure",
            get(run_closure::get::<R, B>),
        )
        // What the run says while it works: it sends its lines out, and a
        // browser follows them (feedback a4e440f3, design 5763e2ca).
        .route(
            "/api/agent-runs/{id}/progress",
            post(run_progress::post::<R, B>).layer(axum::extract::DefaultBodyLimit::max(
                run_progress::MAX_BODY_BYTES,
            )),
        )
        .route(
            "/api/agent-runs/{id}/stream",
            get(run_progress::stream::<R, B>),
        )
        .route("/api/jobs/{id}", put(update_job::<R, B>))
        // The packet's own slice of the audit log — who flipped each
        // step and when, one read from the step (c17871fe).
        .route("/api/jobs/{id}/events", get(list_job_events::<R, B>))
        // Top-level metadata merge — the atomic alternative to the
        // GET → spread → full PUT read-modify-write. `null` removes.
        .route("/api/jobs/{id}/metadata", patch(patch_job_metadata::<R, B>))
        // Move ONE envelope field, with a reason, on the record — the
        // narrow alternative to a full-body PUT (backlog eb26059d).
        .route("/api/jobs/{id}/priority", put(set_job_priority::<R, B>))
        .route(
            "/api/jobs/{id}/metadata/conditional",
            post(conditional_job_metadata::<R, B>),
        )
        .route(
            "/api/jobs/{id}/metadata/conditional/{command}",
            get(read_conditional_metadata_receipt::<R, B>),
        )
        .route(
            "/api/jobs/metadata/conditional-capability",
            get(conditional_metadata_capability::<R, B>),
        )
        // Move a packet to another version of its protocol (POST), or
        // preview the move without writing (GET) — design 7cf202a9.
        .route(
            "/api/jobs/{id}/convert",
            get(preview_convert_job::<R, B>).post(convert_job::<R, B>),
        )
        // The evidence repair door: what a packet past its budget can
        // move to the file store (GET), and the move (POST) (backlog
        // 4f8783fb, `crate::externalise`).
        .route(
            "/api/jobs/{id}/externalise",
            get(externalise::survey_externalisation::<R, B>)
                .post(externalise::externalise_job::<R, B>),
        )
        // Release a car held for its review, on that review's verdict —
        // the one door `boss release --review` and the yard's Release
        // control share (backlog ed8e5c85, `car_release`).
        .route("/api/jobs/{id}/release", post(release_car::<R, B>))
        .route(
            "/api/jobs/{id}/operator-stop",
            post(car_stop::write::<R, B>),
        )
        .route(
            "/api/jobs/{id}/review-transfer",
            post(release::transfer_review::<R, B>),
        )
        // One legacy alias reservation, corrected once on the founder's
        // approval of exactly that (c3e83668). See http/reservation.rs.
        .route(
            "/api/jobs/{id}/release-reservation/corrections",
            post(reservation::correct::<R, B>),
        )
        // Undo a car's fold into its carrier, on the record, leaving the
        // car held — the one door `boss car fold --undo` and the yard
        // share (backlog 6e6ab9ac, design 2f75d67d Q1, `car_fold`).
        .route("/api/jobs/{id}/unfold", post(unfold::unfold_car::<R, B>))
        // End a held car whose work landed inside another car, as the
        // person its hold is reserved for (backlog 36845335).
        .route(
            "/api/jobs/{id}/retire-twin",
            post(retire_twin::retire_twin::<R, B>),
        )
        .route(
            "/api/jobs/{id}/review-history",
            get(release::get_review_history::<R, B>),
        )
        // Supply a car's missing editor from its own gate-run's
        // authenticated opener — the one audited door for a car filed
        // before the auto-park recorded it (backlog fd463d62).
        .route(
            "/api/jobs/{id}/editor-from-gate",
            post(car_editor::editor_from_gate::<R, B>),
        )
        // A rendered plan files its mutating request, read off the plan
        // packet, as the caller (POST); or says what it would file (GET)
        // — backlog 7aef2405, the website's filing half of every
        // passkey-approved ops verb.
        .route(
            "/api/jobs/{id}/file-the-request",
            get(file_the_request::preview_file_the_request::<R, B>)
                .post(file_the_request::file_the_request::<R, B>),
        )
        // …and a person files any allowlisted verb from the verb list —
        // the reshape's other half (backlog 7aef2405, 2026-11-07): the
        // allowlist as a filer fills it in (GET), and the filing (POST).
        .route(
            "/api/jobs/ops-verbs",
            get(file_an_ops_request::list_ops_verbs::<R, B>),
        )
        .route(
            "/api/jobs/file-an-ops-request",
            post(file_an_ops_request::file_an_ops_request::<R, B>),
        )
        .route("/api/estate/nodes", get(list_estate_nodes::<R, B>))
        // The instance's hosting edit level, off the tenant manifest
        // (a479faf7): the word the dispatch door and the gate's
        // a-car-stays-under-the-edit-level lint judge a change against.
        .route("/api/tenant/edit-level", get(tenant::edit_level))
        // The tree's estate declaration (backlog ee368d0c): the
        // launcher publishes infra/estate/estate.toml on every start.
        .route(
            "/api/estate/nodes/batch",
            post(declare_estate_nodes::<R, B>),
        )
        .route(
            "/api/estate/observations",
            get(list_estate_observations::<R, B>),
        )
        .route(
            "/api/estate/comparisons",
            get(list_estate_comparisons::<R, B>),
        )
        .route(
            "/api/estate/observation",
            post(record_estate_observation::<R, B>),
        )
        .route(
            "/api/estate/comparison",
            post(record_estate_comparison::<R, B>),
        )
        .route("/api/jobs/{id}/stream", get(job_stream::<R, B>))
        .route("/api/jobs/step-types", get(list_step_types::<R, B>))
        // Station registry — data-defined priority queues over
        // packets (docs/design/station-tree.md). Append-only and
        // versioned like the Workflow registry, and editable at run
        // time: a queue is redrawn by publishing a new version, never
        // by a deploy.
        .route(
            "/api/stations",
            get(list_stations::<R, B>).post(create_station::<R, B>),
        )
        // The packet-loss census door (packet-loss.md Q3): the
        // dispatcher's `network.census` handler measures over the
        // read surfaces above and lands its counts here, one
        // `jobs.network.census` event per firing.
        .route("/api/network/census", post(record_network_census::<R, B>))
        .route("/api/stations/load", get(stations_load::<R, B>))
        // Every station's queue at once; static, so before `/{name}`.
        .route("/api/stations/queues", get(stations_queues::<R, B>))
        // The drain rate `load` says it is missing: arrivals and
        // departures per station over a window, counted from the
        // steps' own ready and completion stamps (design 7b8ed079).
        .route("/api/stations/flow", get(stations_flow::<R, B>))
        // Author-time dry run: lint a spec without persisting, so the
        // editor surfaces the same `stations::gate_publish` the
        // publish path enforces.
        .route("/api/stations/_validate", post(validate_station::<R, B>))
        .route(
            "/api/stations/routing-drafts",
            post(stage_station_routing_draft::<R, B>),
        )
        .route(
            "/api/stations/routing-drafts/{parent}/{version}/hold",
            post(hold_station_routing_publication::<R, B>),
        )
        .route(
            "/api/stations/routing-drafts/{parent}/{version}/publish",
            post(publish_station_routing::<R, B>),
        )
        .route(
            "/api/stations/routing-drafts/{parent}/{version}/release",
            post(release_station_routing_publication::<R, B>),
        )
        .route(
            "/api/stations/{name}/routes",
            get(live_station_routes::<R, B>),
        )
        .route("/api/stations/{name}/queue", get(station_queue::<R, B>))
        // `urgent_first::STATION_CANDIDATES_PATH`, spelled out because the
        // route-policy pin reads each path from this source; the read's
        // own test in stations_http.rs asks it by the constant.
        .route(
            "/api/stations/urgent-work",
            get(urgent_station_work::<R, B>),
        )
        // `lent_rank::LENT_RANKS_PATH`, spelled out for the same pin.
        .route("/api/stations/lent-ranks", get(lent_ranks::<R, B>))
        .route(
            "/api/stations/{name}/queue/summary",
            get(station_queue_summary::<R, B>),
        )
        .route(
            "/api/stations/{name}/claim-next",
            post(claim_next_at_station::<R, B>),
        )
        // What the store holds for one pull's request id — the read a
        // refused claim-next cannot make past its own ingress cut
        // (backlog 614c2bb7).
        .route(
            "/api/stations/claims/{request_id}",
            get(station_claim_receipt_read::<R, B>),
        )
        .route(
            "/api/stations/{name}/versions",
            get(list_station_versions::<R, B>),
        )
        .route(
            "/api/stations/{name}/versions/{version}",
            get(get_station_version::<R, B>),
        )
        .route(
            "/api/stations/{name}/versions/{version}/publish",
            post(publish_station_version::<R, B>),
        )
        .route("/api/stations/{name}/retire", post(retire_station::<R, B>))
        // The live pools door (backlog f399458f): a pool row changes
        // through a publish, never a code car — append-only, versioned,
        // every write one fact, gated on `pool`.
        .route("/api/pools", get(pools::list_pools::<R, B>))
        .route("/api/pools/_validate", post(pools::validate_pool::<R, B>))
        .route(
            "/api/pools/{name}/versions",
            get(pools::list_pool_versions::<R, B>),
        )
        .route(
            "/api/pools/{name}/publish",
            post(pools::publish_pool::<R, B>),
        )
        .route("/api/pools/{name}/retire", post(pools::retire_pool::<R, B>))
        .route(
            "/api/factory-seats/drafts",
            post(factory_seats::save_draft::<R, B>).layer(axum::extract::DefaultBodyLimit::max(
                crate::factory_seats::MAX_DOCUMENT_BYTES,
            )),
        )
        .route(
            "/api/factory-seats/published",
            get(factory_seats::read_newest::<R, B>),
        )
        .route(
            "/api/factory-seats/published/{revision}",
            get(factory_seats::read_revision::<R, B>),
        )
        .route(
            "/api/factory-seats/drafts/{revision}/{digest}",
            get(factory_seats::read_draft::<R, B>),
        )
        .route(
            "/api/factory-seats/drafts/{revision}/{digest}/publish",
            post(factory_seats::publish_draft::<R, B>),
        )
        .route(
            "/api/rules/_validate",
            post(operating_rules::validate_operating_rule::<R, B>).layer(
                axum::extract::DefaultBodyLimit::max(operating_rules::MAX_BODY_BYTES),
            ),
        )
        .route(
            "/api/rules/{name}/publish",
            post(operating_rules::publish_operating_rule::<R, B>).layer(
                axum::extract::DefaultBodyLimit::max(operating_rules::MAX_BODY_BYTES),
            ),
        )
        .route(
            "/api/rules/{name}/revert",
            post(operating_rules::revert_operating_rule::<R, B>).layer(
                axum::extract::DefaultBodyLimit::max(operating_rules::MAX_BODY_BYTES),
            ),
        )
        .route("/api/jobs/{id}/steps", get(list_steps::<R, B>))
        .route("/api/jobs/{id}/steps", post(add_step::<R, B>))
        .route("/api/jobs/{id}/steps/{step_id}", put(update_step::<R, B>))
        .route(
            "/api/jobs/{id}/steps/{step_id}/records/{key}",
            get(get_first_step_record::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/admit",
            post(hand_off_to_station::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/complete-if",
            post(complete_step_if::<R, B>)
                .layer(axum::middleware::from_fn(without_persisted_refusal)),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/retire-changes-alarm",
            post(retire_changes_alarm::<R, B>)
                .layer(axum::middleware::from_fn(without_persisted_refusal)),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/nominate-if-unassigned",
            post(nominate_if_unassigned::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/return-claim",
            post(return_claim::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/version",
            get(get_step_version::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/completion-check",
            get(step_completion_check::<R, B>),
        )
        // Top-level metadata merge — the step-side twin of the job
        // route above, and the same contract: `null` removes; status
        // and assignee are untouchable through it.
        .route(
            "/api/jobs/{id}/steps/{step_id}/metadata",
            patch(patch_step_metadata::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/metadata/records",
            post(record_step_metadata::<R, B>)
                .layer(axum::middleware::from_fn(without_persisted_refusal)),
        )
        // A correction beside a completed step — the one writer of the
        // job's append-only `corrections` list (design 4105b020).
        .route(
            "/api/jobs/{id}/steps/{step_id}/corrections",
            post(post_step_correction::<R, B>),
        )
        // A classification of one frozen value for an executor's START —
        // the one writer of `input_classifications` (design e72dc7c9).
        .route(
            "/api/jobs/{id}/input-classifications",
            post(post_input_classification::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/claim",
            post(claim_step::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/claim/resume-recovery",
            post(claim_step_resuming_recovery::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/resource-identity",
            post(bind_step_resource_identity::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/sign-offs",
            post(post_step_sign_off::<R, B>),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/sign-offs/withdrawals",
            post(withdraw_step_sign_off::<R, B>),
        )
        // Workflow registry — see docs/architecture-decisions.md
        // §Jobs, Workflows, Steps
        .route(
            "/api/workflows",
            get(list_kinds::<R, B>).post(create_kind::<R, B>),
        )
        // Author-time dry run: lint a draft spec without persisting,
        // so the editor surfaces the same `workflow_lint::gate_active`
        // the publish path enforces (live, on the graph). See
        // architecture-decisions.md §Jobs, Workflows, Steps.
        .route("/api/workflows/_validate", post(validate_kind::<R, B>))
        .route(
            "/api/workflows/{kind}",
            get(get_kind::<R, B>).put(update_kind::<R, B>),
        )
        .route(
            "/api/workflows/{kind}/versions",
            get(list_kind_versions::<R, B>),
        )
        .route(
            "/api/workflows/{kind}/versions/{version}",
            get(get_kind_version::<R, B>).delete(discard_kind_version::<R, B>),
        )
        // A draft that met traffic and lost (backlog 50ded63d).
        .route(
            "/api/workflows/{kind}/versions/{version}/reject",
            post(reject_kind_version::<R, B>),
        )
        // Experiments Tier 1 (the network-experiments decision in docs/architecture-decisions.md):
        // the per-version terminal report — measurement of what
        // version pinning already records.
        .route(
            "/api/workflows/{kind}/terminal-report",
            get(workflow_terminal_report::<R, B>),
        )
        .route("/api/workflows/{kind}/publish", post(publish_kind::<R, B>))
        // Whether an unsigned publish would be refused for a passkey —
        // the publish judge's rule, read ahead of it (backlog 5af64799).
        .route("/api/workflows/{kind}/passkey", get(kind_passkey::<R, B>))
        .route("/api/workflows/{kind}/retire", post(retire_kind::<R, B>))
        .route("/api/rules/{name}", get(show_operating_rule::show::<R, B>))
        // Step UX plugin registry — see docs/architecture-decisions.md
        // §Step UX & frontend
        .route("/api/jobs/job-edges", get(list_job_edges))
        .route(
            "/api/jobs/step-plugins",
            get(list_plugins::<R, B>).post(create_plugin::<R, B>),
        )
        .route(
            "/api/jobs/step-plugins/{kind}",
            get(get_plugin::<R, B>).put(update_plugin::<R, B>),
        )
        .route(
            "/api/jobs/step-plugins/{kind}/versions",
            get(list_plugin_versions::<R, B>),
        )
        .route(
            "/api/jobs/step-plugins/{kind}/versions/{version}",
            get(get_plugin_version::<R, B>),
        )
        .route(
            "/api/jobs/step-plugins/{kind}/publish",
            post(publish_plugin::<R, B>),
        )
        .route(
            "/api/jobs/step-plugins/{kind}/retire",
            post(retire_plugin::<R, B>),
        )
        .route(
            "/api/jobs/step-plugins/{kind}/in-flight-count",
            get(in_flight_plugin_count::<R, B>),
        )
        // The one-time repair for steps whose STEP_CREATED said plugin
        // version 0 under a stamped row (backlog 5a670a71): GET is the
        // dry run, POST appends one correcting STEP_UPDATED per step.
        .route(
            "/api/jobs/repairs/step-plugin-version",
            get(preview_plugin_version_repair::<R, B>).post(run_plugin_version_repair::<R, B>),
        )
        .with_state(shared)
        .layer(tag_kinds)
        .layer(Extension(crate::agent_runs::progress::ProgressBoard::new(
            boss_clock_client::wall_now(),
        )))
        .layer(refusals)
}

// ---------------------------------------------------------------------------
// Health
// ---------------------------------------------------------------------------

#[cfg(feature = "postgres")]
const STORAGE: &str = "postgres";
#[cfg(not(feature = "postgres"))]
const STORAGE: &str = "in-memory";

/// `GET /api/jobs/health` — the standard payload, plus the schema
/// reading when a ledger is wired. The ledger is read on THIS request,
/// never cached: a startup read goes stale the moment the database is
/// repointed or restored (design a5323701 D2). A failed or slow read is
/// `schema: null` and the answer is still 200 — the process IS serving;
/// what it could not do is vouch for its database.
async fn health<R: JobsRepository, B: EventBus>(
    State(state): State<Arc<JobsApiState<R, B>>>,
) -> Json<boss_core::startup::HealthResponse> {
    let response =
        boss_core::startup::health_response("boss-jobs-api", env!("CARGO_PKG_VERSION"), STORAGE);
    let capabilities = match state.schema_ledger.as_ref() {
        Some(ledger) => response
            .capabilities
            .with_schema(crate::schema_level::read_within(ledger, state.schema_read_timeout).await),
        None => response.capabilities,
    };
    Json(boss_core::startup::HealthResponse {
        capabilities,
        ..response
    })
}

// ---------------------------------------------------------------------------
// Step plugin stamp (shared by create_job and add_step)
// ---------------------------------------------------------------------------

/// Stamp `step` with the plugin version its row will be stored at,
/// BEFORE its STEP_CREATED is built, so the event carries what the row
/// stores and a replay rebuilds it (backlog aba364fe, determinism). A
/// non-zero version the caller supplied is kept, as the insert keeps
/// it; a zero asks the port the same question the insert would.
pub(super) async fn stamp_step_plugin_version<R: JobsRepository>(
    jobs: &R,
    step: &mut Step,
) -> Result<(), crate::port::JobsError> {
    if step.step_plugin_version == 0 {
        step.step_plugin_version = jobs.active_step_plugin_version(&step.kind).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Subject validation (shared by create_job / update_job and the kinds path)
// ---------------------------------------------------------------------------

/// SubjectKind validator. The SubjectKind registry is the **single
/// source of truth** for the noun vocabulary — core enumerates no
/// kinds itself. When the registry is wired, every kind is validated
/// against it (the platform specializations — `asset`, `account`,
/// `purchase_order`, … — are seeded rows, so they pass; an unknown
/// kind 400s). When it isn't wired (tests) the check is a no-op and
/// all kinds pass.
///
/// 502 on registry-call failure rather than dropping the write
/// silently — a misconfigured registry is loud, not a silent
/// always-pass.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
pub(super) async fn check_custom_subject(
    registry: Option<&Arc<dyn boss_subject_kinds_client::SubjectKindsClient>>,
    subject: &boss_core::job::Subject,
) -> Result<(), Response> {
    let Some(reg) = registry else {
        return Ok(());
    };
    let kind = subject.kind.as_str();
    match reg.subject_kind_exists(kind).await {
        Ok(true) => Ok(()),
        Ok(false) => Err((
            StatusCode::BAD_REQUEST,
            format!(
                "unknown subject kind `{kind}` — register it in the subject_kinds registry first",
            ),
        )
            .into_response()),
        Err(e) => Err((
            StatusCode::BAD_GATEWAY,
            format!("subject-kinds registry unreachable: {e}"),
        )
            .into_response()),
    }
}

/// Adapter so handlers stay terse. Pulls the registry off
/// `JobsApiState` and delegates to `check_custom_subject`.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
pub(super) async fn validate_custom_subject<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    subject: &boss_core::job::Subject,
) -> Result<(), Response> {
    check_custom_subject(state.subject_kinds.as_ref(), subject).await
}

/// The scope within which this caller may READ packets: policy Read on
/// `job`, the same question the list's `scope_predicate` asks, answered
/// as a `Scope` so a single row can be judged by [`scope_matches`] the
/// way every job write judges its row.
///
/// WHY EVERY PACKET READ ASKS IT (backlog 046832d3, found by the triage
/// of e5f7b51e). The list scoped its rows and every write checked its
/// row, but the detail, its events, its stream, its steps, the
/// assignments queue and the refusal table took no caller at all — so
/// an anonymous request read every packet it could name. A caller the
/// policy DENIES is refused here, 403, before any id is looked up, so
/// the refusal is the same for a real packet and an absent one. That
/// includes a request with no `x-boss-user`: the extractor makes it
/// `guest`, which the platform grants only `workflow` Read — the same
/// caller the list hands nothing. Whether a headerless sibling should
/// be trusted instead is e84de48e's decision, not this door's.
///
/// A policy service that could not be ASKED is not a denial: it
/// answers 503 + Retry-After through `PolicyClientError`'s one
/// rendering, as every policy error arm in this crate does (backlog
/// 45553536 — it was a 403 "reading packets is refused:
/// policy-unreachable" for a minute of the #689 rollout).
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
pub(super) async fn job_read_scope<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
) -> Result<boss_policy_client::Scope, Response> {
    match state.policy.ask(user, controls::READ_JOB).await {
        Ok(Decision::Allow { scope }) => Ok(scope),
        Ok(Decision::Deny { reason }) => Err((
            StatusCode::FORBIDDEN,
            format!("reading packets is refused: {reason}"),
        )
            .into_response()),
        Err(e) => Err(e.into_response()),
    }
}

/// The 404 a packet read answers both for a packet that does not exist
/// and for one outside the caller's scope — ONE value, so the two can
/// never drift into telling a scoped caller which ids are real.
pub(super) fn packet_not_found() -> Response {
    (StatusCode::NOT_FOUND, "job not found").into_response()
}

/// Whether `step` is the caller's own work: handed to them, or
/// claimable by the role they HOLD — the same rule the assignments
/// queue's `roles=` selector applies (unassigned, or already Active, and
/// workable), keyed on `user.role` rather than on a role the request
/// names. Only an identified caller has work of its own.
///
/// WHY A PACKET READ ASKS IT (review of 0c0405ac, 2026-09-25). A
/// `self`- or territory-scoped role works steps on packets it does not
/// own: a role's claimable steps sit on packets its manager owns. The first cut of 046832d3 kept only assigned rows in the queue
/// and admitted no such packet to the single reads, so My Day's
/// claimable pool vanished and the rows it kept named a packet that
/// answered 404 — the web opens a step THROUGH the packet read. One
/// predicate for both, so the queue never shows a row the caller then
/// cannot open.
///
/// A step handed to the caller counts at any status, so the packet
/// still opens after the caller completes it (the page re-reads it);
/// a role's claim counts only while the step is workable AND its packet
/// is open (`packet_open`).
///
/// WHY THE PACKET'S STATUS (backlog aba2bb26, the re-review of car
/// 94469495). The queue's SQL asks for an open packet and this did not,
/// so a role-claimable Ready step left behind on a closed or cancelled
/// packet opened that packet to every holder of the role, forever. A
/// closed packet is nobody's pool; what the caller was handed stays
/// theirs.
pub(super) fn step_is_callers(
    user: &boss_policy_client::User,
    packet_open: bool,
    step: &Step,
) -> bool {
    crate::policy_glue::step_is_callers(user, packet_open, step)
}

/// Whether `user` may read this packet: it is inside `scope`, or one of
/// its steps is the caller's own work ([`step_is_callers`]).
pub(super) fn packet_readable(
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    job: &Job,
    steps: &[Step],
) -> bool {
    let open = job.status == JobStatus::Open;
    scope_matches(user, scope, job) || steps.iter().any(|s| step_is_callers(user, open, s))
}

/// Observe the role-dependent work exception under the grant already read.
/// This is visibility within that captured grant, not a second policy verdict.
/// Candidate evaluation reuses stored rows and performs no repository reads.
pub(super) fn packet_readable_reported<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    job: &Job,
    steps: &[Step],
) -> bool {
    let predicate =
        |candidate: &boss_policy_client::User| packet_readable(candidate, scope, job, steps);
    match &state.role_guards {
        Some(report) => report.evaluate(
            "packet-read-under-granted-scope",
            "visibility",
            user,
            predicate,
        ),
        None => predicate(user),
    }
}

/// Whether `user` may write `step` — whose packet is `job` — under the
/// `scope` its `(Update, step)` grant carries: the packet is inside that
/// scope, or the step AS STORED is already the caller's own work
/// ([`step_is_callers`]). A step whose packet did not read (`None`) is
/// writable only under an unrestricted grant or by the one it was handed
/// to.
///
/// WHY EVERY STEP WRITE ASKS IT (backlog 0a8a2463, the re-review of car
/// 94469495). The step write doors checked only `(Update, step)` and
/// dropped the scope that grant carries, so a `self`-scoped caller who
/// knew a job id (the live board lists them) and a step id could PUT
/// `assignee_id` to itself on another owner's Ready step, or release an
/// Active one and claim it — and the step, now the caller's, opened the
/// whole packet through [`packet_readable`]. A write may not make
/// readable what the caller could not already read, so it is judged on
/// the STORED step, before any body is laid over it.
pub(super) fn step_writable(
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    job: Option<&Job>,
    step: &Step,
) -> bool {
    match job {
        Some(job) => {
            scope_matches(user, scope, job)
                || step_is_callers(user, job.status == JobStatus::Open, step)
        }
        None => {
            matches!(scope, boss_policy_client::Scope::All) || step_is_callers(user, false, step)
        }
    }
}

/// Compare the stored-row scope/holder predicate under the captured grant.
/// This neither changes the grant nor observes later completion checks.
pub(super) fn step_writable_reported<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    job: Option<&Job>,
    step: &Step,
) -> bool {
    let predicate =
        |candidate: &boss_policy_client::User| step_writable(candidate, scope, job, step);
    match &state.role_guards {
        Some(report) => report.evaluate(
            "step-write-under-granted-scope",
            "admission",
            user,
            predicate,
        ),
        None => predicate(user),
    }
}

/// The answer a step write outside the caller's reach gets: exactly the
/// one a step that does not exist gets, so the refusal cannot be used to
/// tell which step ids are real — the step-write twin of
/// [`packet_not_found`].
pub(super) fn step_not_found() -> Response {
    (StatusCode::NOT_FOUND, "step not found").into_response()
}

/// The packet `job_id` names, if `user` may read it under `scope`
/// ([`packet_readable`]); otherwise [`packet_not_found`], exactly as if
/// it did not exist. The steps are read only when the scope alone does
/// not admit the packet.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
pub(super) async fn readable_job<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    job_id: &boss_core::job::JobId,
) -> Result<Job, Response> {
    let job = match state.jobs.get_job(job_id).await {
        Ok(Some(job)) => job,
        Ok(None) => return Err(packet_not_found()),
        Err(e) => return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
    };
    if scope_matches(user, scope, &job) {
        return Ok(job);
    }
    if self_id(user).is_none() {
        return Err(packet_not_found());
    }
    match state.jobs.list_steps(job_id).await {
        Ok(steps) if packet_readable_reported(state, user, scope, &job, &steps) => Ok(job),
        Ok(_) => Err(packet_not_found()),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
    }
}

/// Which of these packets `user` may read under `scope` — the per-row
/// filter a collection read applies (the assignments queue, the refusal
/// table), judged by the same [`scope_matches`] as a single row.
/// `Scope::All` reads none; otherwise the whole set is read at once
/// (`JobsRepository::get_jobs`), because `all_assigned` answers up to
/// 50,000 rows and the first cut read each packet separately (review
/// of 0c0405ac, finding #6).
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
pub(super) async fn readable_job_ids<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    ids: impl IntoIterator<Item = boss_core::job::JobId>,
) -> Result<std::collections::HashSet<boss_core::job::JobId>, Response> {
    let ids: std::collections::HashSet<_> = ids.into_iter().collect();
    if matches!(scope, boss_policy_client::Scope::All) {
        return Ok(ids);
    }
    if ids.is_empty() {
        return Ok(ids);
    }
    let ids: Vec<_> = ids.into_iter().collect();
    match state.jobs.get_jobs(&ids).await {
        Ok(jobs) => Ok(jobs
            .iter()
            .filter(|job| scope_matches(user, scope, job))
            .map(|job| job.id)
            .collect()),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
    }
}

/// The id a station predicate's [`crate::station_queue::SELF`]
/// placeholder binds to for this request, or `None` when the caller is
/// not an identified actor.
///
/// `ambient_actor()` is already the platform's answer to "is there
/// somebody behind this request" — it returns `None` for an anonymous
/// caller — so the guest case is settled by the existing identity rule
/// rather than by a second hardcoded sentinel here. The id itself is
/// `user.id`, because that is what a packet records when it names who
/// filed it.
///
/// Shared by the station queue read and the claim gate: both ask a
/// per-actor station the same question, so both must bind the same id.
pub(super) fn self_id(user: &boss_policy_client::User) -> Option<&str> {
    user.ambient_actor().is_some().then_some(user.id.as_str())
}

/// The precise close instant beside the one-day-resolution
/// `closed_on`: `metadata.closed_at`, which the terminal report prefers
/// over date arithmetic (`cycle_days_sample`, port.rs). First close
/// wins — a Job closes once — and a non-object metadata is replaced by
/// the one-key object rather than skipped.
///
/// ONE write for the three close sites (the declared-terminal hook and
/// the all-steps-terminal catch-all in steps.rs, the status PUT in
/// jobs.rs). Until 2026-09-15 each hook carried its own copy of this
/// and the PUT had none, so a packet the operator closed by hand read
/// as "no cycle time" beside its stamped neighbours (backlog
/// a7a07ffb). A fact that lives three times gets one definition.
///
/// BOTH TIMING FACTS, since 2026-09-21, because collapsing `closed_at`
/// left the column beside it un-collapsed at the very same three
/// sites: the step-driven hooks set `closed_on` from the clock, and
/// the status PUT took it FROM THE WIRE. A caller round-tripping a Job
/// body — GET it, flip `status`, PUT it back — sends back the
/// `closed_on: null` the GET handed them, and the server stored it.
/// Measured: backlog-item ef74fc12 sat `closed` with no closing date
/// from 2026-09-20T17:50:50Z, and the nightly conservation sweep
/// failed on property C ("Closed jobs have closed_on") every run
/// until it was corrected. One row in 157 closes that window, because
/// it takes a full-body PUT — and permanent, because nothing
/// re-derives the date afterwards.
///
/// The date is a BACKSTOP here, not an override: the step-driven sites
/// anchor `closed_on` to the closing step's `completed_on` on purpose,
/// so that a Job closed on the sim calendar dates by that calendar
/// rather than by wall-clock. This fills the gap only when nobody
/// upstream had a better answer, which is exactly the PUT's case.
pub(super) fn stamp_close_instant(job: &mut Job, now: &chrono::DateTime<chrono::Utc>) {
    if job.closed_on.is_none() {
        job.closed_on = Some(now.date_naive());
    }
    if let serde_json::Value::Object(map) = &mut job.metadata {
        map.entry("closed_at")
            .or_insert_with(|| serde_json::json!(now.to_rfc3339()));
    } else {
        job.metadata = serde_json::json!({ "closed_at": now.to_rfc3339() });
    }
}

/// The answer to a steps read that failed: a 500 NAMING THE PACKET.
///
/// Every handler that reads a packet's steps used to answer this with
/// `list_steps(..).unwrap_or_default()`, and an empty step list is a
/// well-formed, confident claim — "this packet has no steps" — so the
/// failure shrank whatever the handler counted or listed and the 200
/// said nothing (backlog f6c97006, after c11e9d3c found the shape in
/// the station queue). The lint `a-steps-read-failure-is-not-empty`
/// refuses the shape under `http/`; this is what a handler returns in
/// its place. The adapter's own error rides along, but the packet id is
/// written here because the Postgres error does not carry it.
pub(super) fn steps_unreadable(
    job_id: &boss_core::job::JobId,
    e: &crate::port::JobsError,
) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("the steps of packet {job_id} could not be read: {e}"),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Shared id parsers
// ---------------------------------------------------------------------------

pub(super) fn parse_job_id(s: &str) -> Option<boss_core::job::JobId> {
    let uuid = uuid::Uuid::parse_str(s).ok()?;
    Some(boss_core::job::JobId::from_uuid(uuid))
}

pub(super) fn parse_step_id(s: &str) -> Option<boss_core::job::StepId> {
    let uuid = uuid::Uuid::parse_str(s).ok()?;
    Some(boss_core::job::StepId::from_uuid(uuid))
}
