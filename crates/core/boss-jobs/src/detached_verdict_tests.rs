use super::*;

const CAR: &str = "c0ffee00-0000-4000-8000-000000000000";
const RUN: &str = "5eed5eed-0000-4000-8000-000000000000";
const H1: &str = "1111111111111111111111111111111111111111";
const H2: &str = "2222222222222222222222222222222222222222";

/// Car e854359c as it stood on 2026-12-17: an operator's hold that binds no
/// head, so the head is the one its green vouches for.
fn car() -> Value {
    json!({"id": CAR, "kind": "ship-a-change", "metadata": {"branch": "fix/x"}, "steps": [
        {"spec_slug": "gate", "status": "completed",
         "metadata": {"receipt": {"head": H1, "verdict": "green"}}},
        {"spec_slug": "review", "title": crate::car::REVIEW, "status": "active",
         "metadata": {"hold": "waits", "operator_stop": true, "agent_run": RUN}}]})
}

fn reviewed(verdict: &str, sha: &str) -> Value {
    json!({"id": RUN, "kind": "agent-run", "status": "closed",
           "metadata": {"review": {"car": CAR, "verdict": verdict, "reviewed_sha": sha}}})
}

fn step_release() -> Map<String, Value> {
    let patch = json!({"agent_run": null, "released": {"why": "Ready", "from_run": RUN}});
    patch.as_object().unwrap().clone()
}

fn asked(car: &Value, run: &Value, patch: &Map<String, Value>) -> Result<Option<Value>, String> {
    judge(car, Some(run), patch, "the-signer", "t")
}

#[test]
fn a_hold_that_binds_no_head_is_judged_at_the_greens() {
    let why = asked(&car(), &reviewed("release", H1), &step_release()).unwrap_err();
    assert!(why.starts_with(REFUSED), "{why}");
    assert!(why.contains("owes another review"), "{why}");
    assert_eq!(
        asked(&car(), &reviewed("release", H2), &step_release()),
        Ok(None),
        "a verdict at another head"
    );
    assert_eq!(judge(&car(), None, &step_release(), "d", "t"), Ok(None));
}

#[test]
fn a_changes_verdict_is_kept_and_promises_no_release() {
    let why = asked(&car(), &reviewed("changes", H1), &step_release()).unwrap_err();
    assert!(why.contains("CHANGES verdict"), "{why}");
    assert!(why.contains("owed its repair"), "{why}");
    assert!(!why.contains("boss release"), "{why}");
}

#[test]
fn a_spent_release_and_a_car_no_longer_held_lose_nothing() {
    let run = reviewed("release", H1);
    let mut spent = car();
    spent["steps"][1]["metadata"]["release"] = json!({"sha": H1, "review": RUN});
    assert_eq!(asked(&spent, &run, &step_release()), Ok(None));
    for (field, value) in [("status", "completed"), ("status", "skipped")] {
        let mut done = car();
        done["steps"][1][field] = json!(value);
        assert_eq!(asked(&done, &run, &step_release()), Ok(None));
    }
}

/// Review b10a6b8c F1: what a verdict's publication does on the step.
#[test]
fn a_verdict_is_marked_where_its_run_is_named_and_told_where_it_was_returned() {
    let review = |verdict: &str| reviewed(verdict, H1)["metadata"]["review"].clone();
    // A run filed by hand names no step it was opened on.
    let by_hand = json!({"id": RUN, "metadata": {}});
    let Marking::Mark { patch, expect, .. } = mark(&car(), &by_hand, &review("release")) else {
        panic!("a named run is marked");
    };
    assert_eq!(patch[MARK]["run"], json!(RUN));
    assert_eq!(expect, Map::from_iter([(EDGE_KEY.to_string(), json!(RUN))]));
    let mut freed = car();
    let md = &mut freed["steps"][1]["metadata"];
    md["agent_run"] = Value::Null;
    md["released"] = json!({"from_run": RUN});
    assert_eq!(
        mark(&freed, &by_hand, &review("release")),
        Marking::Returned
    );
    assert_eq!(mark(&freed, &by_hand, &review("changes")), Marking::Nothing);
    let mut never = car();
    never["steps"][1]["metadata"]["agent_run"] = Value::Null;
    assert_eq!(mark(&never, &by_hand, &review("release")), Marking::Nothing);
    let mut other = review("release");
    other["car"] = json!(RUN);
    assert_eq!(mark(&car(), &by_hand, &other), Marking::Nothing);
}

/// Review 571b7541 F5: the next review is attached before the returned
/// run's RELEASE is published. The step's own name for the next run hid
/// the return, and the old reviewer was told its verdict had landed.
#[test]
fn a_return_is_told_to_its_run_when_the_next_review_is_already_attached() {
    const NEXT: &str = "77777777-0000-4000-8000-000000000000";
    let review = |verdict: &str| reviewed(verdict, H1)["metadata"]["review"].clone();
    let by_hand = json!({"id": RUN, "metadata": {}});
    let dispatched = json!({"id": RUN, "metadata": {"packet": CAR, "step": "review"}});
    let mut next = car();
    let md = &mut next["steps"][1]["metadata"];
    md["agent_run"] = json!(NEXT);
    md["released"] = json!({"from_run": RUN});
    for run in [&by_hand, &dispatched] {
        assert_eq!(mark(&next, run, &review("release")), Marking::Returned);
        assert_eq!(mark(&next, run, &review("changes")), Marking::Nothing);
    }
    // The next run was returned too, and a step release replaces the record
    // whole: only the run's own dispatch still says it held this step.
    for named in [json!(NEXT), Value::Null] {
        let mut twice = next.clone();
        let md = &mut twice["steps"][1]["metadata"];
        md["agent_run"] = named;
        md["released"] = json!({"from_run": NEXT});
        let marked = |run: &Value| mark(&twice, run, &review("release"));
        assert_eq!(marked(&dispatched), Marking::Returned);
        assert_eq!(marked(&by_hand), Marking::Nothing);
        let mut elsewhere = dispatched.clone();
        elsewhere["metadata"]["step"] = json!("landed-review");
        assert_eq!(marked(&elsewhere), Marking::Nothing);
    }
}

#[test]
fn the_row_speaks_only_of_a_verdict_at_the_cars_head() {
    let mut freed = car();
    let review = &mut freed["steps"][1]["metadata"];
    review["agent_run"] = Value::Null;
    review["released"] = json!({"from_run": RUN});
    let said = said(&freed, Some(&reviewed("changes", H1))).unwrap();
    assert!(said.contains("verdict CHANGES by run"), "{said}");
    assert!(
        said.contains("by an unnamed actor at an unrecorded time"),
        "{said}"
    );
    assert!(said.ends_with("the car is owed its repair"), "{said}");
    let none = |run: Option<&Value>| assert_eq!(super::said(&freed, run), None);
    none(None);
    none(Some(&reviewed("release", H2)));
    none(Some(&reviewed("", H1)));
    let mut other = reviewed("release", H1);
    other["metadata"]["review"]["car"] = json!(RUN);
    none(Some(&other));
}
