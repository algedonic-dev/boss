//! Step-completion side-effect handlers for the dispatcher.
//!
//! Each handler in this module is the dispatcher-native replacement
//! for one bridge in `crates/bridges/boss-*-sim-bridge`. The bridge
//! handlers live in the simulator process; the dispatcher handlers
//! live in the system. Same shape (read step metadata → build HTTP
//! body → POST/PUT) but the dispatcher handlers know nothing about
//! `SideEffectContext` or `SimOutput` — they make direct HTTP calls
//! to the public API surface, same as any real caller would.
//!
//! Migration scope per audit F15 (COMPLETE): all 13 step-completion
//! handlers live here, registered in main.rs, with matching rule
//! rows in `infra/dispatcher/rules/`. The boss-step-effects-runner
//! crate has been retired.

pub mod access_exception;
pub mod access_exception_act;
pub mod access_exception_read;
pub mod alarm_item;
mod answer_hold;
mod backstop_read;
pub mod bill_payment_batch;
pub mod board_lock_alarm;
pub mod broker_transport_key;
pub mod cadence_roster;
pub mod cadence_silence;
pub mod chore_file_reds;
pub mod claims_retention_watch;
pub mod commerce_invoice_issue;
pub mod common;
pub mod credential_installation_observe;
pub mod credential_issuer;
pub mod credential_rotate_cloudflare_tunnel;
pub mod credential_rotate_forgejo;
pub mod credential_rotate_github_app;
pub mod credential_rotate_launcher;
pub mod credential_rotate_lifecycle_observer;
pub mod credential_rotate_ops_runner;
pub mod credential_rotate_self_issued;
mod credential_subject;
mod credential_verification;
pub mod dispatch_refusal_rate;
pub mod dns_observe;
pub mod estate_alarm;
pub mod estate_compare;
pub mod estate_recover;
#[cfg(test)]
mod forge_stub;
pub mod gate_resolve;
mod gate_window_read;
#[cfg(test)]
mod github_stub;
pub mod inventory_bill_approve;
pub mod inventory_overhead_absorb;
pub mod inventory_parts_consume;
pub mod inventory_po_place;
pub mod inventory_receive;
pub mod jobs_age_out_step;
pub mod jobs_agent_step_overdue;
pub mod jobs_auto_park;
pub mod jobs_changes_alarm_retirement;
pub mod jobs_changes_repair_watch;
pub mod jobs_changes_return_the_build;
pub mod jobs_clear_waiting;
pub mod jobs_complete_linked_step;
pub mod jobs_complete_step;
pub mod jobs_complete_step_from_record;
pub mod jobs_complete_step_matching;
pub mod jobs_converge_trains_on_rolled;
pub mod jobs_dock_red_returns_the_build;
pub mod jobs_end_qualification_with_its_car;
pub mod jobs_end_unlaunched_car;
pub mod jobs_end_wait_on_flag;
pub mod jobs_factory_idle_watch;
pub mod jobs_flight_overdue;
pub mod jobs_hand_off_to_station;
pub mod jobs_held_review_age_watch;
pub mod jobs_idle_actor_watch;
pub mod jobs_nominate_car_reviewer;
pub mod jobs_nominate_station_seat;
pub mod jobs_nominate_untriaged_batch;
pub mod jobs_offer_ready_batch;
pub mod jobs_open_due_observations;
pub mod jobs_proof_only_priority;
pub mod jobs_receipt_overdue;
pub mod jobs_reclaim_abandoned_step;
pub mod jobs_reconcile_readiness;
pub mod jobs_refresh_source_gate;
pub mod jobs_release_executor_refused;
pub mod jobs_release_on_review;
pub mod jobs_reoffer_waiting;
pub mod jobs_retire_folded_cars;
pub mod jobs_retract_matching;
pub mod jobs_return_stranded_review;
pub mod jobs_run_car_probes;
pub mod jobs_silent_session_watch;
pub mod jobs_subjob_resolve;
pub mod jobs_supersede_by_next;
pub mod jobs_supersede_stale_unsigned;
pub mod jobs_sweep_resource_leases;
pub mod jobs_unheld_review_watch;
pub mod jobs_urgent_item_watch;
pub mod jobs_urgent_pin_watch;
pub mod ledger_bill_approve;
pub mod ledger_keg_deposit_settle;
pub mod ledger_payroll_run_submit;
pub mod ledger_tax_accrue;
pub mod ledger_tax_remit;
#[cfg(test)]
mod listing_stub;
pub mod machine_gate_asked_alarm;
pub mod managed_collector_tls;
pub mod messages_expire_for_job;
pub mod messages_expire_notices;
pub mod messages_notify;
pub mod messages_notify_job_terminal;
pub mod network_census;
mod open_work;
pub mod ops_discover_remedies;
pub mod ops_file_remedies;
pub mod ops_file_tag_release;
pub mod ops_judge;
pub mod ops_queue_alarm;
pub mod packaging_allocate;
pub mod packet_budget_cohort;
pub mod people_hire;
pub mod people_terminate;
pub mod policy_apply_signed_change;
pub mod policy_check_refusals_alarm;
pub mod policy_coverage_alarm;
pub mod pools_observe_rosters;
pub mod products_consume;
pub mod products_consume_from_invoice;
pub mod products_produce;
pub mod retro_cancel_absent;
pub mod retro_open;
pub mod rule_drift_alarm;
pub mod scheduling_alarm;
pub mod sensor_poll;
pub mod shipping_create;
pub mod spool;
pub mod station_dead_end_alarm;
pub mod station_feed_alarm;
pub mod station_queue_growth;
pub mod stripe_balance;
pub mod stripe_charges;
pub mod stripe_payouts;
pub mod sweep_deploy_convergence;
pub mod sweep_empty_decisions;
pub mod sweep_judge_report;
pub mod verdict_streak;
mod volume_intent;
pub mod webhook_notify;
