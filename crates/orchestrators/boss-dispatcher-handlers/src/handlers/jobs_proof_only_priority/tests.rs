use super::super::listing_stub;
use super::*;

const RULE: &str = "an-urgent-item-owing-only-its-proof-is-lowered";
const ITEM: &str = "item-1";
const ITEMS: &str = "/api/jobs?kind=backlog-item&status=open";
const CARS: &str = "/api/jobs?kind=ship-a-change&status=open";
const RUNS: &str = "/api/jobs?kind=agent-run&status=open";

fn args() -> Vec<(String, Value)> {
    vec![
        (
            "priorities".into(),
            Value::String("urgent,emergency".into()),
        ),
        ("to".into(), Value::Int(200)),
    ]
}

fn item(priority: i64, step: &str) -> Json {
    json!({
        "id": ITEM, "kind": "backlog-item", "status": "open", "priority": priority, "metadata": {},
        "steps": [
            {"spec_slug": "triage", "status": "completed"},
            {"spec_slug": step, "status": "ready"},
            {"spec_slug": "closed", "status": "pending"},
        ],
    })
}

/// A landed car at its proof, naming the item under `key`, its last
/// attempt as `attempt` says.
fn car(key: &str, attempt: Json) -> Json {
    json!({
        "id": "car-1", "kind": "ship-a-change", "status": "open",
        "metadata": {key: ITEM, "merged": "true", "proof_probe": "echo ok", "proof_attempt": attempt},
        "steps": [{"spec_slug": "merged", "status": "completed"},
                  {"spec_slug": "proven", "status": "ready"}],
    })
}

fn not_yet() -> Json {
    json!({"exit": 75, "why": "not yet: the build has not lasted four hours"})
}

fn entry(by: &str, from: i64, to: i64) -> Json {
    json!({"from": from, "to": to, "by": by, "why": "w", "at": "2026-12-30T00:00:00Z"})
}

fn ours() -> String {
    format!("automation:rule:{RULE}")
}

fn listing(rows: Vec<Json>) -> Json {
    json!({"total": rows.len(), "data": rows})
}

async fn fire(items: Vec<Json>, cars: Vec<Json>, runs: Vec<Json>) -> Vec<(String, Json)> {
    let stub = listing_stub::serve(vec![
        (ITEMS, listing(items)),
        (CARS, listing(cars)),
        (RUNS, listing(runs)),
    ])
    .await;
    let ctx = InvocationContext {
        event_timestamp: None,
        rule_name: RULE.into(),
        triggering_event_id: "clock-tick:1".into(),
        triggering_topic: "clock.tick".into(),
        event_payload: json!({}),
    };
    JobsProofOnlyPriority::new(stub.base.clone())
        .invoke(&args(), &ctx)
        .await
        .unwrap();
    stub.sent()
}

#[test]
fn an_item_owes_only_its_proof_when_every_car_of_it_stands_there() {
    let at_build = item(800, "build");
    let closing = car("backlog_item", not_yet());
    let mut fresh = closing.clone();
    // A car nobody has tried to prove carries no attempt at all.
    fresh["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("proof_attempt");
    let mut also = car("x", not_yet());
    also["metadata"]["also_answers"] = json!(["other", ITEM]);
    let mut event = closing.clone();
    event["metadata"] = json!({"backlog_item": ITEM, "merged": "true", "proof_event": "a charge"});
    for cars in [
        vec![closing.clone()],
        vec![fresh],
        vec![also],
        vec![event],
        vec![closing.clone(), car("partial_item", not_yet())],
    ] {
        assert_eq!(owes(&at_build, &cars, false), Owes::ProofOnly, "{cars:?}");
    }
    assert_eq!(
        owes(&item(800, "prove-delivery"), &[], false),
        Owes::ProofOnly
    );
}

#[test]
fn an_item_with_work_left_keeps_its_priority() {
    let work = |it: &Json, cars: &[Json], building: bool| {
        assert!(
            matches!(owes(it, cars, building), Owes::Work(_)),
            "{it} {cars:?} {building}"
        );
    };
    let at_build = item(800, "build");
    let closing = car("backlog_item", not_yet());
    work(&at_build, &[], false);
    work(&at_build, &[car("partial_item", not_yet())], false);
    work(&at_build, std::slice::from_ref(&closing), true);
    work(
        &at_build,
        &[car("backlog_item", json!({"exit": 1, "why": "boom"}))],
        false,
    );
    let mut unproven = closing.clone();
    unproven["metadata"]["proof_probe"] = Json::Null;
    work(&at_build, &[unproven], false);
    let mut parked = car("partial_item", Json::Null);
    parked["metadata"]["merged"] = json!("false");
    work(&at_build, &[closing.clone(), parked], false);
    let mut elsewhere = closing.clone();
    elsewhere["steps"][1]["status"] = json!("pending");
    work(&at_build, &[elsewhere], false);
    // `observe` is a reading David keeps at the item's own priority, and
    // `rebuild` is the repair it can ask for (design 236e5c94).
    for step in [
        "triage",
        "measure",
        "draft-design",
        "design-review",
        "observe",
        "rebuild",
    ] {
        work(&item(800, step), std::slice::from_ref(&closing), false);
    }
    let mut waits = item(800, "prove-delivery");
    waits["metadata"]["waiting_on"] = json!("other-item");
    work(&waits, &[], false);
}

#[test]
fn an_unread_proof_and_a_stepless_item_move_nothing() {
    let unread = car(
        "backlog_item",
        json!({"environment": true, "why": "no answer"}),
    );
    assert!(matches!(
        owes(&item(800, "build"), &[unread], false),
        Owes::Unread(_)
    ));
    let mut stepless = item(800, "build");
    stepless["steps"] = json!([]);
    assert!(matches!(owes(&stepless, &[], false), Owes::Unread(_)));
}

#[tokio::test]
async fn an_urgent_item_owing_only_its_proof_is_lowered_with_what_was_judged() {
    let cars = vec![car("backlog_item", not_yet())];
    let sent = fire(vec![item(800, "build")], cars.clone(), vec![]).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "PUT /api/jobs/item-1/priority");
    let body = &sent[0].1;
    assert_eq!(body["priority"], 200);
    assert!(
        body["why"]
            .as_str()
            .unwrap()
            .contains("only its proof in production")
    );
    assert_eq!(
        body["expected"],
        json!({"priority": 800, "metadata": {"priority_changes": null}})
    );
    // The door reads the body this handler sends.
    serde_json::from_value::<boss_jobs::priority::PriorityAsk>(body.clone()).unwrap();

    for quiet in [200, 500] {
        assert!(
            fire(vec![item(quiet, "build")], cars.clone(), vec![])
                .await
                .is_empty()
        );
    }
    let run = json!({"id": "r", "kind": "agent-run", "status": "open",
                     "metadata": {"packet": ITEM, "step": "build"}});
    assert!(
        fire(vec![item(800, "build")], cars, vec![run])
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_failed_proof_gives_back_the_priority_it_had_once() {
    let failing = vec![car("backlog_item", json!({"exit": 1, "why": "boom"}))];
    let mut lowered = item(200, "build");
    lowered["metadata"]["priority_changes"] =
        json!([entry("emp-david", 200, 900), entry(&ours(), 900, 200)]);
    let sent = fire(vec![lowered.clone()], failing.clone(), vec![]).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].1["priority"], 900,
        "the priority it had, not a fixed one"
    );
    assert!(sent[0].1["why"].as_str().unwrap().contains("failing"));
    assert_eq!(
        sent[0].1["expected"]["metadata"]["priority_changes"],
        lowered["metadata"]["priority_changes"]
    );

    // Still only waiting, or unread: it stays down.
    for attempt in [not_yet(), json!({"environment": true})] {
        assert!(
            fire(
                vec![lowered.clone()],
                vec![car("backlog_item", attempt)],
                vec![]
            )
            .await
            .is_empty()
        );
    }
    // Given back once, it is not lowered again.
    let mut back = item(900, "build");
    back["metadata"]["priority_changes"] =
        json!([entry(&ours(), 900, 200), entry(&ours(), 200, 900)]);
    assert!(
        fire(vec![back], vec![car("backlog_item", not_yet())], vec![])
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_priority_someone_moved_since_is_theirs() {
    for (now, to) in [(800, 800), (100, 100)] {
        let mut it = item(now, "build");
        it["metadata"]["priority_changes"] =
            json!([entry(&ours(), 800, 200), entry("emp-david", 200, to)]);
        for attempt in [not_yet(), json!({"exit": 1, "why": "boom"})] {
            let sent = fire(vec![it.clone()], vec![car("backlog_item", attempt)], vec![]).await;
            assert!(sent.is_empty(), "{sent:?}");
        }
    }
}

#[test]
fn a_declaration_that_would_read_nothing_or_loop_is_refused() {
    let with = |k: &str, v: Value| {
        let mut a = args();
        a.retain(|(name, _)| name != k);
        a.push((k.into(), v));
        declared(&a)
    };
    assert!(declared(&args()).is_ok());
    assert!(declared(&[]).is_err());
    assert!(with("priorities", Value::String(" , ".into())).is_err());
    assert!(with("priorities", Value::String("pressing".into())).is_err());
    assert!(
        with("to", Value::Int(800)).is_err(),
        "it would lower into the band it reads"
    );
    assert!(with("to", Value::Int(1001)).is_err());
}

#[test]
fn the_shipped_rule_lowers_urgent_items_to_standard() {
    let raw =
        boss_dispatcher::rules::registry::parse_raw_path(boss_testing::dispatcher_rules_dir())
            .expect("parse the shipped rule registry");
    let rule = raw
        .rules
        .iter()
        .find(|r| r.name == RULE)
        .expect("the shipped rule");
    let step = &rule.do_steps[0];
    assert_eq!(step.handler, HANDLER);
    assert_eq!(
        step.args["priorities"].trim_matches('"'),
        "urgent,emergency"
    );
    assert_eq!(step.args["to"], "200");
    assert!(crate::cascade::handler_emits().contains_key(HANDLER));
}
