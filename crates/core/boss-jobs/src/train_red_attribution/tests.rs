use super::*;
use crate::failure_facts::recorded;
use serde_json::json;

const ASSEMBLED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BOARDED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "cccccccccccccccccccccccccccccccccccccccc";
const DIGEST: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

fn product_failure() -> FailureFacts {
    recorded(&json!({ "product_defect": {"checks": ["test"], "entries": 1, "why": "assertion"} }))
        .unwrap()
}

fn red(facts: &FailureFacts) -> FrozenRed<'_> {
    FrozenRed {
        train: JobId::new(),
        ci_step: StepId::new(),
        assembled_head: ASSEMBLED,
        gate: JobId::new(),
        verdict_step: StepId::new(),
        judged_head: ASSEMBLED,
        receipt_sha256: DIGEST,
        failure_facts: facts,
        forge_green: true,
        gate_settled_failed: true,
    }
}

#[test]
fn binds_the_frozen_verdict_to_the_exact_boarded_car() {
    let facts = product_failure();
    let red = red(&facts);
    let id = JobId::new();
    let other = JobId::new();
    let files = ["crates/ledger/src/lib.rs".into()];
    let other_files = ["crates/jobs/src/lib.rs".into()];
    let cars = [
        BoardedCar {
            id,
            train: red.train,
            head: BOARDED,
            changed_files: Some(&files),
        },
        BoardedCar {
            id: other,
            train: red.train,
            head: OTHER,
            changed_files: Some(&other_files),
        },
    ];
    let found = candidate(
        &red,
        &[id, other],
        &cars,
        &["/gate-target/repo/crates/ledger/src/lib.rs".into()],
    );
    assert_eq!(
        found,
        Some(Candidate {
            train: red.train,
            ci_step: red.ci_step,
            assembled_head: ASSEMBLED,
            gate: red.gate,
            verdict_step: red.verdict_step,
            receipt_sha256: DIGEST,
            car: id,
            boarded_head: BOARDED,
        })
    );
}

#[test]
fn refuses_unsettled_and_unbound_evidence() {
    let facts = product_failure();
    let empty = FailureFacts::default();
    let mixed = recorded(&json!({
        "product_defect": {"checks": ["test"], "entries": 1, "why": "assertion"},
        "equipment_fault": {"kind": "unjudged", "checks": [], "why": "unknown"}
    }))
    .unwrap();
    let malformed = recorded(&json!({"product_defect": "test failed"})).unwrap();
    let multiple = recorded(&json!({
        "product_defect": {"checks": ["test"], "entries": 2, "why": "assertions"}
    }))
    .unwrap();
    let frozen = red(&facts);
    let id = JobId::new();
    let files = ["src/lib.rs".into()];
    let cars = [BoardedCar {
        id,
        train: frozen.train,
        head: BOARDED,
        changed_files: Some(&files),
    }];
    assert!(candidate(&frozen, &[id], &cars, &files).is_some());
    for red in [
        FrozenRed {
            forge_green: false,
            ..frozen
        },
        FrozenRed {
            gate_settled_failed: false,
            ..frozen
        },
        FrozenRed {
            judged_head: OTHER,
            ..frozen
        },
        FrozenRed {
            assembled_head: "aaaaaaa",
            judged_head: "aaaaaaa",
            ..frozen
        },
        FrozenRed {
            receipt_sha256: "same test",
            ..frozen
        },
        FrozenRed {
            failure_facts: &empty,
            ..frozen
        },
        FrozenRed {
            failure_facts: &mixed,
            ..frozen
        },
        FrozenRed {
            failure_facts: &malformed,
            ..frozen
        },
        FrozenRed {
            failure_facts: &multiple,
            ..frozen
        },
    ] {
        assert!(candidate(&red, &[id], &cars, &files).is_none());
    }
}

#[test]
fn refuses_a_car_boarded_on_another_train() {
    let facts = product_failure();
    let red = red(&facts);
    let id = JobId::new();
    let files = ["src/lib.rs".into()];
    let car = BoardedCar {
        id,
        train: red.train,
        head: BOARDED,
        changed_files: Some(&files),
    };
    assert!(candidate(&red, &[id], &[car], &files).is_some());
    let foreign = BoardedCar {
        train: JobId::new(),
        ..car
    };
    assert!(candidate(&red, &[id], &[foreign], &files).is_none());
}

#[test]
fn refuses_a_car_without_a_full_boarded_head() {
    let facts = product_failure();
    let red = red(&facts);
    let id = JobId::new();
    let files = ["src/lib.rs".into()];
    let car = BoardedCar {
        id,
        train: red.train,
        head: BOARDED,
        changed_files: Some(&files),
    };
    assert!(candidate(&red, &[id], &[car], &files).is_some());
    let abbreviated = BoardedCar {
        head: "bbbbbbb",
        ..car
    };
    assert!(candidate(&red, &[id], &[abbreviated], &files).is_none());
}

#[test]
fn refuses_a_repeated_car_with_one_location_owner() {
    let facts = product_failure();
    let red = red(&facts);
    let id = JobId::new();
    let other = JobId::new();
    let first_files = ["src/lib.rs".into()];
    let located = ["src/main.rs".into()];
    let first = BoardedCar {
        id,
        train: red.train,
        head: BOARDED,
        changed_files: Some(&first_files),
    };
    let second = BoardedCar {
        id: other,
        train: red.train,
        head: OTHER,
        changed_files: Some(&located),
    };
    let found = candidate(&red, &[id, other], &[first, second], &located);
    assert_eq!(
        found.map(|found| (found.car, found.boarded_head)),
        Some((other, OTHER))
    );
    let repeated = BoardedCar { id, ..second };
    assert!(candidate(&red, &[id, id], &[first, repeated], &located).is_none());
}

#[test]
fn refuses_an_incomplete_or_ambiguous_consist_and_a_sole_car_without_a_location() {
    let facts = product_failure();
    let red = red(&facts);
    let id = JobId::new();
    let other = JobId::new();
    let files = ["src/lib.rs".into()];
    let distinct_files = ["src/main.rs".into()];
    let both_locations = ["src/lib.rs".into(), "src/main.rs".into()];
    let sole = BoardedCar {
        id,
        train: red.train,
        head: BOARDED,
        changed_files: Some(&files),
    };
    assert!(candidate(&red, &[id], &[sole], &[]).is_none());
    assert!(candidate(&red, &[id], &[sole], &distinct_files).is_none());
    assert!(candidate(&red, &[id, other], &[sole], &files).is_none());
    let second = BoardedCar {
        id: other,
        train: red.train,
        head: OTHER,
        changed_files: Some(&files),
    };
    assert!(candidate(&red, &[id, other], &[sole, second], &files).is_none());
    let distinct = BoardedCar {
        changed_files: Some(&distinct_files),
        ..second
    };
    assert!(candidate(&red, &[id, other], &[sole, distinct], &files).is_some());
    let wrong_id = BoardedCar {
        id: JobId::new(),
        ..distinct
    };
    assert!(candidate(&red, &[id, other], &[sole, wrong_id], &files).is_none());
    let unreadable = BoardedCar {
        changed_files: None,
        ..distinct
    };
    assert!(candidate(&red, &[id, other], &[sole, unreadable], &files).is_none());
    assert!(candidate(&red, &[id, other], &[sole, distinct], &both_locations).is_none());
}
