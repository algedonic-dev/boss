//! A design reaching its `fold` step files no backlog item (backlog
//! 84d94505; design 47c74967 Q1, decided by David 2026-11-28).
//!
//! The rule `file-a-fold-item-when-a-design-reaches-its-fold` filed one
//! per design from 2026-11-18, beside the design's own `fold` step: 57 in
//! 48 hours, 88 open and 2 ever closed on 2026-11-28. It is retired by
//! deleting its file — the seed retires a row no file names
//! (`dispatcher_rules_seed.rs`) — and what offers the ready folds instead
//! is a clock rule that files nothing. This drives the WHOLE authored
//! registry, so a second rule filing the same packet under another name is
//! refused too.

use boss_dispatcher::rules::expr::{EvalError, HelperResolver, Value};
use boss_dispatcher::rules::helpers_inventory::InventoryHelpers;
use boss_dispatcher::rules::registry::match_event;
use boss_jobs::registry::seedable_platform_workflows;

mod common;

const RETIRED: &str = "file-a-fold-item-when-a-design-reaches-its-fold";
const OFFER: &str = "ready-folds-are-offered-as-one-batch-hourly";

/// The text helpers are the real resolver's; every other answers false,
/// the answer under which a rule deduplicating by "none open yet" files.
struct NothingOpen(InventoryHelpers);

impl HelperResolver for NothingOpen {
    fn call(&self, name: &str, args: &[Value]) -> Result<Value, EvalError> {
        match name {
            "concat" | "left" => self.0.call(name, args),
            _ => Ok(Value::Bool(false)),
        }
    }
}

/// The marker `build_step_ready_event` emits for a design's fold.
fn fold_ready() -> serde_json::Value {
    serde_json::json!({
        "job_id": "02894662-99a0-4c1d-b194-933e0077e803",
        "step_id": "5f0d1b2c-0000-4000-8000-000000000001",
        "kind": "task",
        "subject_kind": "custom",
        "subject_id": "finance-stripe-balance",
        "workflow_kind": "design-doc",
        "spec_slug": "fold",
        "job_title": "Finance shows the live Stripe balance",
        "assignee_id": null,
        "metadata": { "procedure": "State what CURRENT TRUTH gains" },
    })
}

#[test]
fn a_design_reaching_its_fold_files_no_backlog_item() {
    let fold = seedable_platform_workflows()
        .into_iter()
        .find(|w| w.kind == "design-doc")
        .and_then(|w| w.steps.into_iter().find(|s| s.title == "fold"))
        .expect("design-doc has a `fold` step");
    let topic = format!("step.ready.{}", fold.kind);
    let helpers = NothingOpen(InventoryHelpers::new(
        "http://unused.invalid",
        "http://unused.invalid",
    ));
    let registry = common::authored_registry();
    let outcome = match_event(&registry, &topic, &fold_ready(), &helpers);
    let filed: Vec<String> = outcome
        .matched
        .iter()
        .flat_map(|m| m.invocations.iter().map(move |i| (m.rule_name.clone(), i)))
        .filter(|(_, i)| {
            i.handler == "jobs.spawn" || format!("{:?}", i.args).contains("backlog-item")
        })
        .map(|(rule, i)| format!("{rule} -> {}", i.handler))
        .collect();
    assert!(
        filed.is_empty(),
        "a design's fold going ready opens no packet: its own step is the record (design \
         47c74967 Q1): {filed:?}"
    );
    assert!(
        !outcome.matched.is_empty(),
        "control: the marker is heard by the rules on {topic}, so an empty answer above is \
         a filing not made and not a topic nobody listens to"
    );
}

/// The retirement is on the record a reader of the live registry gets:
/// the old name is authored nowhere, and the rule that replaced it says
/// in its `why` what it retired and who decided it.
#[test]
fn the_filing_rule_is_retired_and_its_replacement_says_why() {
    let why = boss_dispatcher::rules::registry::authored_why(&boss_testing::dispatcher_rules_dir())
        .expect("the authored whys");
    assert!(!why.contains_key(RETIRED), "{RETIRED} is still authored");
    let reason = why.get(OFFER).expect("the rule that replaced it");
    for must in [RETIRED, "47c74967"] {
        assert!(
            reason.contains(must),
            "{OFFER}'s why names {must}: {reason}"
        );
    }
}
