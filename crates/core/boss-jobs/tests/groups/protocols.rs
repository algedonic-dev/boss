// The protocol rows and their bundles: platform_*, backlog_item_*, workflow_*,
// ship_a_change_* and their kin, one test file a module.
// Membership is the module declaration itself; infra/gate-runner/test-targets.py
// reads these same paths (backlog 0ce148fc: one program per file relinked
// 285 programs on every boss-jobs source edit).
#[path = "../backlog_item_build_can_close_as_delivered.rs"]
mod backlog_item_build_can_close_as_delivered;
#[path = "../backlog_item_build_can_refute.rs"]
mod backlog_item_build_can_refute;
#[path = "../backlog_item_build_waits_for_its_cars_proof.rs"]
mod backlog_item_build_waits_for_its_cars_proof;
#[path = "../backlog_item_design_routes_onward.rs"]
mod backlog_item_design_routes_onward;
#[path = "../backlog_item_draft_can_close_stale_or_declined.rs"]
mod backlog_item_draft_can_close_stale_or_declined;
#[path = "../backlog_item_draft_can_name_an_answered_design.rs"]
mod backlog_item_draft_can_name_an_answered_design;
#[path = "../backlog_item_measure_can_refute.rs"]
mod backlog_item_measure_can_refute;
#[path = "../backlog_item_observes_when_its_window_ends.rs"]
mod backlog_item_observes_when_its_window_ends;
#[path = "../backlog_item_triage_and_measure_are_an_analysts.rs"]
mod backlog_item_triage_and_measure_are_an_analysts;
#[path = "../backlog_item_triage_reproduces_from_the_named_file.rs"]
mod backlog_item_triage_reproduces_from_the_named_file;
#[path = "../conditional_completion.rs"]
mod conditional_completion;
#[path = "../convert_re_pins_a_packet_on_the_record.rs"]
mod convert_re_pins_a_packet_on_the_record;
#[path = "../evidence_json_v1_contract.rs"]
mod evidence_json_v1_contract;
#[path = "../platform_bundle.rs"]
mod platform_bundle;
#[path = "../platform_bundle_agent_blocks.rs"]
mod platform_bundle_agent_blocks;
#[path = "../platform_bundle_agent_cli_version_review.rs"]
mod platform_bundle_agent_cli_version_review;
#[path = "../platform_bundle_agent_run.rs"]
mod platform_bundle_agent_run;
#[path = "../platform_bundle_break_glass_enrolment.rs"]
mod platform_bundle_break_glass_enrolment;
#[path = "../platform_bundle_capacity_review.rs"]
mod platform_bundle_capacity_review;
#[path = "../platform_bundle_car_qualification.rs"]
mod platform_bundle_car_qualification;
#[path = "../platform_bundle_confirm_recovery_sheet_kept.rs"]
mod platform_bundle_confirm_recovery_sheet_kept;
#[path = "../platform_bundle_correct_the_record.rs"]
mod platform_bundle_correct_the_record;
#[path = "../platform_bundle_delayed_admission.rs"]
mod platform_bundle_delayed_admission;
#[path = "../platform_bundle_department_retro.rs"]
mod platform_bundle_department_retro;
#[path = "../platform_bundle_design_doc.rs"]
mod platform_bundle_design_doc;
#[path = "../platform_bundle_dns_zone_observation.rs"]
mod platform_bundle_dns_zone_observation;
#[path = "../platform_bundle_emergency_merge.rs"]
mod platform_bundle_emergency_merge;
#[path = "../platform_bundle_equipment_executors.rs"]
mod platform_bundle_equipment_executors;
#[path = "../platform_bundle_flight_a_change.rs"]
mod platform_bundle_flight_a_change;
#[path = "../platform_bundle_incident.rs"]
mod platform_bundle_incident;
#[path = "../platform_bundle_list_groups.rs"]
mod platform_bundle_list_groups;
#[path = "../platform_bundle_maintenance.rs"]
mod platform_bundle_maintenance;
#[path = "../platform_bundle_maintenance_cluster_converge.rs"]
mod platform_bundle_maintenance_cluster_converge;
#[path = "../platform_bundle_maintenance_sweep.rs"]
mod platform_bundle_maintenance_sweep;
#[path = "../platform_bundle_model_executors.rs"]
mod platform_bundle_model_executors;
#[path = "../platform_bundle_page_audit.rs"]
mod platform_bundle_page_audit;
#[path = "../platform_bundle_passkey_promotion.rs"]
mod platform_bundle_passkey_promotion;
#[path = "../platform_bundle_pr_train.rs"]
mod platform_bundle_pr_train;
#[path = "../platform_bundle_protocol_experiment.rs"]
mod platform_bundle_protocol_experiment;
#[path = "../platform_bundle_protocol_retro.rs"]
mod platform_bundle_protocol_retro;
#[path = "../platform_bundle_publish_a_protocol.rs"]
mod platform_bundle_publish_a_protocol;
#[path = "../platform_bundle_publish_to_github.rs"]
mod platform_bundle_publish_to_github;
#[path = "../platform_bundle_release_milestone.rs"]
mod platform_bundle_release_milestone;
#[path = "../platform_bundle_reprint_recovery_sheet.rs"]
mod platform_bundle_reprint_recovery_sheet;
#[path = "../platform_bundle_rerail_a_car.rs"]
mod platform_bundle_rerail_a_car;
#[path = "../platform_bundle_roll_the_dev_pod.rs"]
mod platform_bundle_roll_the_dev_pod;
#[path = "../platform_bundle_rotate_a_credential.rs"]
mod platform_bundle_rotate_a_credential;
#[path = "../platform_bundle_ship_a_change_attended.rs"]
mod platform_bundle_ship_a_change_attended;
#[path = "../platform_bundle_station_hold.rs"]
mod platform_bundle_station_hold;
#[path = "../platform_bundle_work_session.rs"]
mod platform_bundle_work_session;
#[path = "../platform_cadence_bundle.rs"]
mod platform_cadence_bundle;
#[path = "../platform_delivery_policy_bundle.rs"]
mod platform_delivery_policy_bundle;
#[path = "../platform_stations_bundle.rs"]
mod platform_stations_bundle;
#[path = "../ship_a_change_disproved.rs"]
mod ship_a_change_disproved;
#[path = "../ship_a_change_landed_twin.rs"]
mod ship_a_change_landed_twin;
#[path = "../ship_a_change_unlanded.rs"]
mod ship_a_change_unlanded;
#[path = "../user_feedback_build_can_refute.rs"]
mod user_feedback_build_can_refute;
#[path = "../workflow_boot_quarantine.rs"]
mod workflow_boot_quarantine;
#[path = "../workflow_design_rejection_has_a_terminal.rs"]
mod workflow_design_rejection_has_a_terminal;
#[path = "../workflow_publish_dispatch.rs"]
mod workflow_publish_dispatch;
#[path = "../workflow_publish_gate.rs"]
mod workflow_publish_gate;
#[path = "../workflow_registry.rs"]
mod workflow_registry;
#[path = "../workflow_resources.rs"]
mod workflow_resources;
