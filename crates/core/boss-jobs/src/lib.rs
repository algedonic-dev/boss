//! Boss jobs domain — universal coordination primitive.
//!
//! A Job is a bounded unit of coordinated work that crosses team
//! boundaries: device refurb, field service, procurement, sales,
//! marketing campaigns, employee onboarding. Each Job decomposes
//! into Steps — typed units of work owned by different people, with
//! optional sign-off gates and cross-job dependency tracking.
//!
//! Hexagonal: the domain defines a `JobsRepository` port (trait).
//! Postgres, in-memory, and other adapters implement the same trait.

pub mod active_holder;
pub mod actor_requirements;
pub mod admission_record;
pub mod agent_budget;
pub mod agent_runs;
pub mod agent_spec;
pub mod agents;
pub mod alarm_items;
pub mod audience;
pub mod backend_condition;
pub mod block;
pub mod board_decision;
pub mod bootstrap;
pub mod borders;
pub mod bound_audience;
pub mod build_pool_draw;
pub mod build_pool_launcher;
pub mod build_pool_limit;
pub mod build_pool_observe;
pub mod build_pool_pass;
pub mod build_pool_pause;
pub mod build_pool_plan;
pub mod build_pool_records;
pub mod build_pool_reservation;
pub mod build_pool_run;
pub mod build_pool_runner;
pub mod build_pool_settle;
pub mod build_pool_store;
pub mod build_pool_supervisor;
pub mod bundle_seed;
pub mod cadence;
pub mod cadence_seed;
pub mod calendar_hook;
pub mod car;
pub mod car_disprove;
pub mod car_editor;
pub mod car_fold;
pub mod car_qualification;
pub mod car_refresh;
pub mod car_release;
pub mod car_retire;
pub mod car_supersede;
pub mod car_unland;
pub mod changes_alarm_retirement;
pub mod channels;
pub mod check_request;
pub mod claims_console;
mod company_outcome;
pub use company_outcome::{
    KEY as COMPANY_OUTCOME_KEY, OutcomeBuild, OutcomeRow, OutcomeShareChoice, OutcomeShareSnapshot,
    OutcomeStatus, UPKEEP as COMPANY_OUTCOME_UPKEEP, choose_outcome_share,
    compiled as compiled_company_outcomes, effective as effective_company_outcome,
};
pub mod conditional_metadata;
pub mod corrections;
pub mod credential_executor;
pub mod credential_shape;
pub mod credentials;
pub mod decision_record;
pub mod declared_version;
pub mod delivery;
pub mod delivery_policy_seed;
pub mod department;
pub mod design_answer;
pub mod detached_verdict;
pub mod dispatcher_firings;
pub mod dock_red;
pub mod duplicate_fold;
pub mod eligibility;
pub mod escalation;
pub mod estate_seed;
pub mod events;
pub mod execution_inputs;
pub mod executor_attestation;
pub mod experiments;
pub mod externalise;
pub mod factory_seats;
pub mod failure_facts;
pub mod field_writer;
pub mod filer_never_signs;
pub mod first_record;
#[cfg(feature = "postgres")]
mod open_population;
pub mod packet_translation;
// The fold fixtures' one budget and stall (backlog ebbf38c6).
#[cfg(any(test, feature = "test-support"))]
mod fixture_budget;
pub mod flag_desk;
pub mod flags;
pub mod flake;
pub mod flights;
pub mod flow_resources;
mod flow_resources_memory;
#[cfg(feature = "postgres")]
mod flow_resources_pg;
#[cfg(feature = "postgres")]
mod flow_resources_replay;
pub mod fulfils;
pub mod full_gate_on_main;
pub mod gate_admission;
pub mod gate_answers;
pub mod gate_handoff;
pub mod gate_move;
pub mod gate_queue_observation;
pub mod gate_reservation;
pub mod guarded_admission;
pub mod held_for_resources;
pub mod host_platform;
pub mod http;
pub mod human_only;
pub mod human_presentation;
pub mod in_memory;
pub mod item_bundle;
pub mod job_edges;
pub mod job_outcome;
pub mod jobs_config;
pub mod kind_ledger;
pub mod landing;
pub mod launcher_credential;
pub mod lent_rank;
pub mod list_every;
pub mod lost_gate;
pub mod me;
pub mod memory_selection_store;
pub mod metadata_containment;
pub mod metadata_immutability;
pub mod metadata_key;
pub mod moves;
#[cfg(feature = "postgres")]
pub mod native_selection_store;
pub mod next_up;
pub mod observer_credential;
pub mod open_authority;
pub mod open_subject;
pub mod opened_by;
pub mod operating_rule_seed;
pub mod operating_rules;
pub mod ops_execution;
pub mod ops_verbs;
pub mod origin;
pub mod orphan_steps;
pub mod outranks;
pub mod owned_wait_queue;
pub mod packet_budget;
pub mod passkey_approval;
pub mod pick;
pub mod plugin_version_repair;
pub mod policy_glue;
pub mod pools;
pub mod port;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod priority;
pub mod priority_bands;
pub mod probe;
pub mod protocol_conversion;
pub mod protocol_scope;
pub mod publish_passkey;
pub mod publish_source_gate;
pub mod qualified_slice;
pub mod read_in_place;
pub mod reading_cache;
#[cfg(feature = "postgres")]
pub mod rebuild;
pub mod records_before_claim;
pub mod recovery_hold;
pub mod refusals;
pub mod region_states;
pub mod regions;
pub mod registry;
pub mod registry_export;
pub mod release_reservation;
pub mod release_window;
pub mod repin;
pub mod required_observation;
pub mod rescope;
mod resource_history;
pub mod resource_leases;
#[cfg(feature = "postgres")]
mod resource_leases_pg;
pub mod resource_occupancy;
pub mod resources;
pub mod review_carry;
pub mod review_findings;
pub mod review_nominee;
pub mod role_standby;
pub mod root_invocation;
pub mod routes;
pub mod routes_every_stand;
pub mod rule_lineage;
pub mod run_progress;
pub mod runner_credential;
pub mod scheduling;
pub mod schema_level;
pub mod scratch;
pub mod selection_evidence;
pub mod selection_parts;
mod selection_phases;
pub mod selection_population;
mod selection_serialization;
pub mod signer_write;
pub mod station_claim;
pub mod station_feed;
pub mod station_flow;
pub mod station_frames;
pub mod station_lint;
pub mod station_projection;
pub mod station_quarantine;
pub mod station_queue;
pub mod station_reach;
pub mod station_returns;
pub mod station_route_release;
pub mod station_routes;
pub mod station_seed;
pub mod station_summary;
pub mod station_tree;
pub mod station_window;
pub mod stations;
pub mod step_executor;
pub mod step_metadata_write;
pub mod step_protocol;
pub mod step_release;
pub mod stranded;
pub mod thirds;
pub mod train_red_attribution;
pub mod train_stall;
pub mod trust;
pub mod trust_areas;
pub mod trust_mark;
pub mod urgent_first;
pub mod while_open;
pub mod while_packet_reads;
pub mod worker_teardown;
pub mod workflow_lint;
pub mod workflow_quarantine;
pub mod workflow_seed;
pub mod written_by;
pub mod yard;
// Platform Workflows live in `infra/platform/workflows/<kind>.toml`
// (`registry::platform_workflows()`, the Rust roster, is empty since
// 2026-09-11); tenant Workflows live in
// `examples/<tenant>/seeds/workflows.toml`. Both load via `seed_loader`.
// See docs/design/platform-vs-tenant-jobkinds.md.
pub mod owner_resolution;
pub mod seed_loader;
pub mod sensors;
pub mod step_plugin_seed;
pub mod step_plugins;
pub mod step_registry;
pub mod step_wait;
pub mod subject_existence;
pub mod superseded_area;
pub mod surface_opens;
pub mod tag_kinds;
pub mod tenant_publishes;
pub mod tenant_stations;
pub mod testing_frame;

pub use in_memory::InMemoryJobs;
pub use port::{Admission, JobFilter, JobsError, JobsRepository};
#[cfg(feature = "postgres")]
pub use postgres::PgJobs;
#[cfg(feature = "postgres")]
pub use rebuild::{
    RebuildError, RebuildReport, rebuild_jobs_and_steps, rebuild_jobs_and_steps_reading,
};
#[cfg(feature = "postgres")]
pub use registry::PgWorkflows;
pub use registry::{
    InMemoryWorkflows, StepSpec, Terminal, WorkflowError, WorkflowRegistry, WorkflowSpec,
    WorkflowStatus, materialize_steps, reevaluate,
};
pub use station_queue::{DisciplineKey, StationPredicate, StationQueue, evaluate_station};
#[cfg(feature = "postgres")]
pub use stations::PgStations;
pub use stations::{
    InMemoryStations, StationCapability, StationError, StationKind, StationLens, StationMode,
    StationRegistry, StationSpec,
};
#[cfg(feature = "postgres")]
pub use step_plugins::PgStepPlugins;
pub use step_plugins::{InMemoryStepPlugins, StepPluginError, StepPluginRegistry, StepPluginSpec};
pub mod conditional_completion;

pub mod state_receipt;

pub mod browser_qualification;
pub mod completion_contract;

mod backlog_draft_duplicate;
pub mod browser_qualification_adapter;
pub mod item_awaits_its_car;
pub mod service_accepts;
