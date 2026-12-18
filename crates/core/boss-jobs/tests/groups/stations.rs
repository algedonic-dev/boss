// Stations, the yard, pools and the estate: station_*, yard_*, pools_*,
// estate_*, build_pool_* and their kin, one test file a module.
// Membership is the module declaration itself; infra/gate-runner/test-targets.py
// reads these same paths (backlog 0ce148fc: one program per file relinked
// 285 programs on every boss-jobs source edit).
#[path = "../admission_tag_kinds_http.rs"]
mod admission_tag_kinds_http;
#[path = "../build_pool_account_row.rs"]
mod build_pool_account_row;
#[path = "../build_pool_launcher.rs"]
mod build_pool_launcher;
#[path = "../build_pool_planner.rs"]
mod build_pool_planner;
#[path = "../build_pool_runner.rs"]
mod build_pool_runner;
#[path = "../build_pool_supervisor.rs"]
mod build_pool_supervisor;
#[path = "../claims_console_http.rs"]
mod claims_console_http;
#[path = "../estate_declaration_http.rs"]
mod estate_declaration_http;
#[path = "../estate_readers_http.rs"]
mod estate_readers_http;
#[path = "../every_station_answers_its_admission_queue.rs"]
mod every_station_answers_its_admission_queue;
#[path = "../factory_seat_revision.rs"]
mod factory_seat_revision;
#[path = "../flow_resource_planning.rs"]
mod flow_resource_planning;
#[path = "../flow_resource_quantities.rs"]
mod flow_resource_quantities;
#[path = "../gate_supervision_history.rs"]
mod gate_supervision_history;
#[path = "../network_census_http.rs"]
mod network_census_http;
#[path = "../pools_http.rs"]
mod pools_http;
#[path = "../queue_age_http.rs"]
mod queue_age_http;
#[path = "../resource_capacity_read.rs"]
mod resource_capacity_read;
#[path = "../roster_capacity.rs"]
mod roster_capacity;
#[path = "../sensors_station_http.rs"]
mod sensors_station_http;
#[path = "../split_admission.rs"]
mod split_admission;
#[path = "../station_claim_native_memory.rs"]
mod station_claim_native_memory;
#[path = "../station_claim_next_memory.rs"]
mod station_claim_next_memory;
#[path = "../station_flow_http.rs"]
mod station_flow_http;
#[path = "../station_projection_http.rs"]
mod station_projection_http;
#[path = "../station_selection_receipt_bound.rs"]
mod station_selection_receipt_bound;
#[path = "../station_tree.rs"]
mod station_tree;
#[path = "../stations_authoring.rs"]
mod stations_authoring;
#[path = "../stations_http.rs"]
mod stations_http;
#[path = "../worker_teardown_return.rs"]
mod worker_teardown_return;
#[path = "../yard_borders_http.rs"]
mod yard_borders_http;
#[path = "../yard_moves_http.rs"]
mod yard_moves_http;
#[path = "../yard_regions_http.rs"]
mod yard_regions_http;
#[path = "../yard_regions_next_up_http.rs"]
mod yard_regions_next_up_http;
#[path = "../yard_rule_firings_http.rs"]
mod yard_rule_firings_http;
#[path = "../yard_status_is_a_read_a_live_surface_can_poll.rs"]
mod yard_status_is_a_read_a_live_surface_can_poll;
