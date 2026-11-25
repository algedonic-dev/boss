//! The placement-model generation boundary (design e5cfd464, car 1;
//! backlog e8eed4ac). Every fixture places packets with a toy evaluator
//! that reads ONLY the model, so a registry change and a work change are
//! two separate inputs and each test can hold one still.

use super::*;
use crate::moves::{Baseline, Cause, Facts, Reading, Snapshot, Tick, advance};

const EVALUATOR: &str = "toy-evaluator-v1";

fn t(s: &str) -> crate::moves::Instant {
    chrono::DateTime::parse_from_rfc3339(s)
        .unwrap()
        .with_timezone(&chrono::Utc)
}

fn cause(seq: i64, packet: &str, kind: &str) -> Cause {
    Cause {
        seq,
        event_id: Uuid::from_u128(seq as u128),
        at: t("2026-11-24T03:18:00Z") + chrono::Duration::seconds(seq),
        kind: kind.into(),
        packet: packet.into(),
    }
}

/// One packet of work: its id, its kind and the steps it has completed.
/// Nothing about the registry rides here.
type Work = Vec<(&'static str, &'static str, Vec<&'static str>)>;

/// THE TOY EVALUATOR — a stand-in for the partition with the one shape
/// that matters here: placement is a function of (model, work). A packet
/// of a kind the model declares inbound is in receiving until its pinned
/// protocol's intake step completes; every other packet is in
/// marshalling. A packet the model binds to no protocol has no intake,
/// so it is never in receiving (e37f5f51: no declaration, no phase).
fn place(model: &PlacementModel, work: &Work) -> Snapshot {
    let inbound = |kind: &str| {
        model
            .manifest()
            .declarations
            .get("inbound-kinds")
            .and_then(Value::as_array)
            .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some(kind)))
    };
    let mut snapshot = Snapshot::default();
    for (packet, kind, done) in work {
        let intake = model
            .protocol(packet)
            .and_then(|spec| spec.get("intake"))
            .and_then(Value::as_str);
        let receiving = inbound(kind) && intake.is_some_and(|step| !done.contains(&step));
        snapshot.places.insert(
            (*packet).to_string(),
            if receiving {
                "receiving"
            } else {
                "marshalling"
            },
        );
        snapshot.facts.insert(
            (*packet).to_string(),
            Facts {
                kind: (*kind).to_string(),
                label: (*packet).to_string(),
                ..Facts::default()
            },
        );
    }
    snapshot
}

/// A spec as the registry would serve it: only `intake` is read.
fn spec(intake: Option<&str>) -> Value {
    match intake {
        Some(step) => serde_json::json!({"intake": step}),
        None => serde_json::json!({}),
    }
}

type Pins<'a> = &'a [(&'a str, &'a str, i32)];
type Specs<'a> = &'a [(&'a str, i32, Option<&'a str>)];

fn inputs_for<'a>(
    inbound: &[&str],
    pins: Pins<'_>,
    pinned: &'a BTreeMap<(String, i32), Result<Value, String>>,
) -> ModelInputs<'a, Value> {
    ModelInputs {
        evaluator: EVALUATOR.to_string(),
        declarations: [("inbound-kinds".to_string(), Ok(serde_json::json!(inbound)))]
            .into_iter()
            .collect(),
        protocols: Some(pinned),
        bindings: Ok(pins
            .iter()
            .map(|(p, kind, version)| {
                (
                    (*p).to_string(),
                    Binding {
                        kind: (*kind).to_string(),
                        version: *version,
                    },
                )
            })
            .collect()),
    }
}

fn pinned(specs: Specs<'_>) -> BTreeMap<(String, i32), Result<Value, String>> {
    specs
        .iter()
        .map(|(kind, v, intake)| (((*kind).to_string(), *v), Ok(spec(*intake))))
        .collect()
}

fn model(inbound: &[&str], pins: Pins<'_>, specs: Specs<'_>) -> PlacementModel {
    let pinned = pinned(specs);
    resolve(&inputs_for(inbound, pins, &pinned)).unwrap()
}

const SPECS: Specs<'static> = &[
    ("backlog-item", 1, Some("triage")),
    ("backlog-item", 2, Some("build")),
    ("approval", 1, Some("decide")),
];

/// Model A: backlog items are inbound; approvals are not.
fn model_a() -> PlacementModel {
    model(
        &["backlog-item"],
        &[("p1", "backlog-item", 1), ("p3", "approval", 1)],
        SPECS,
    )
}

/// Model B: a REGISTRY-ONLY change — approvals become inbound too. No
/// packet is repinned and no work moves.
fn model_b() -> PlacementModel {
    model(
        &["backlog-item", "approval"],
        &[("p1", "backlog-item", 1), ("p3", "approval", 1)],
        SPECS,
    )
}

fn old_work() -> Work {
    vec![("p1", "backlog-item", vec![]), ("p3", "approval", vec![])]
}

fn tick(head: i64, causes: Vec<Cause>, model: PlacementModel, work: Work) -> ModelTick<Work> {
    ModelTick {
        head,
        causes,
        truncated: false,
        model: Ok(model),
        work,
    }
}

/// The checkpoint every test starts from: model A over the old work at
/// log position 10.
fn checkpoint() -> Checkpoint {
    let (cp, seen) = observe(
        None,
        tick(10, vec![], model_a(), old_work()),
        EVALUATOR,
        place,
    );
    assert!(matches!(seen, Observation::Initial { .. }), "{seen:?}");
    cp.unwrap()
}

fn routes(moves: &[crate::moves::Move]) -> Vec<(&str, Option<&str>, Option<&str>)> {
    moves
        .iter()
        .map(|m| (m.packet.as_str(), m.from.as_deref(), m.to.as_deref()))
        .collect()
}

fn reclassified(t: &Transition) -> Vec<(&str, Option<&str>, Option<&str>)> {
    t.reclassified
        .iter()
        .map(|r| (r.packet.as_str(), r.from.as_deref(), r.to.as_deref()))
        .collect()
}

fn advanced(seen: &Observation) -> (&[crate::moves::Move], Option<&Transition>) {
    match seen {
        Observation::Advanced { moves, transition } => (moves, transition.as_ref()),
        other => panic!("expected an advanced observation: {other:?}"),
    }
}

/// THE ITEM'S FIRST CASE: a live registry-only change, with unchanged
/// work evidence. An event names p3 (a metadata patch, say) but its work
/// is what it was, so nothing CROSSED: the change is a reclassification
/// under model B, recorded with both identities and both cuts, and
/// carrying no instant at all — no triage, no crossing time invented.
#[test]
fn a_registry_only_change_records_a_transition_and_no_crossing() {
    let cp = checkpoint();
    let (next, seen) = observe(
        Some(&cp),
        tick(
            12,
            vec![cause(11, "p3", "jobs.job.updated")],
            model_b(),
            old_work(),
        ),
        EVALUATOR,
        place,
    );
    let (moves, transition) = advanced(&seen);
    assert!(
        moves.is_empty(),
        "a model change is not a crossing: {moves:#?}"
    );
    let transition = transition.expect("a model change is recorded");
    assert_eq!(
        reclassified(transition),
        vec![("p3", Some("marshalling"), Some("receiving"))]
    );
    assert_eq!(transition.previous, *model_a().id());
    assert_eq!(transition.next, *model_b().id());
    assert_eq!((transition.from_cursor, transition.to_cursor), (10, 12));
    let pin = Some(Binding {
        kind: "approval".into(),
        version: 1,
    });
    assert_eq!(transition.reclassified[0].pinned_before, pin);
    assert_eq!(transition.reclassified[0].pinned_after, pin);
    // No instant rides a reclassification: its keys are exactly these.
    let row = serde_json::to_value(&transition.reclassified[0]).unwrap();
    let keys: BTreeSet<&str> = row
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "from",
            "kind",
            "packet",
            "pinned_after",
            "pinned_before",
            "to"
        ]
        .into_iter()
        .collect()
    );
    let next = next.unwrap();
    assert_eq!(next.cursor, 12);
    assert_eq!(next.model.id(), model_b().id());
    assert_eq!(next.snapshot.places.get("p3"), Some(&"receiving"));
}

/// THE ITEM'S SECOND CASE: the same batch carries a real packet change
/// (p1's triage completed) AND the registry change. The real crossing is
/// kept with its actual cause; the reclassification is kept beside it;
/// neither swallows the other.
#[test]
fn a_same_batch_real_crossing_is_kept_beside_the_reclassification() {
    let cp = checkpoint();
    let triage = cause(11, "p1", "jobs.step.completed");
    let (_, seen) = observe(
        Some(&cp),
        tick(
            13,
            vec![triage.clone(), cause(12, "p3", "jobs.job.updated")],
            model_b(),
            vec![
                ("p1", "backlog-item", vec!["triage"]),
                ("p3", "approval", vec![]),
            ],
        ),
        EVALUATOR,
        place,
    );
    let (moves, transition) = advanced(&seen);
    assert_eq!(
        routes(moves),
        vec![("p1", Some("receiving"), Some("marshalling"))]
    );
    assert_eq!(moves[0].cause_event_id, triage.event_id);
    assert_eq!(moves[0].cause_seq, 11);
    assert_eq!(moves[0].at, triage.at);
    assert_eq!(
        reclassified(transition.expect("the model changed")),
        vec![("p3", Some("marshalling"), Some("receiving"))]
    );
}

/// A NET-ZERO FINAL POSITION MAY HOLD A REAL CROSSING. p1's triage
/// completes under its v1 pin (intake = triage), and in the same batch
/// p1 is repinned to v2 (intake = build), which puts it back in
/// receiving. The fold the moves machine runs today compares only the two end
/// readings, so it records nothing at all for p1; the generation
/// boundary keeps the crossing AND the reclassification, naming the
/// repin as the second's evidence.
#[test]
fn a_net_zero_packet_keeps_its_crossing_and_its_reclassification() {
    let cp = checkpoint();
    let repinned = model(
        &["backlog-item"],
        &[("p1", "backlog-item", 2), ("p3", "approval", 1)],
        SPECS,
    );
    let new_work = vec![
        ("p1", "backlog-item", vec!["triage"]),
        ("p3", "approval", vec![]),
    ];
    let triage = cause(11, "p1", "jobs.step.completed");

    // Today's fold, for the record: both ends read receiving, so the
    // real crossing is lost.
    let (_, today) = advance(
        Some(&Baseline {
            cursor: cp.cursor,
            snapshot: cp.snapshot.clone(),
        }),
        Tick {
            head: 12,
            causes: vec![triage.clone()],
            truncated: false,
            snapshot: place(&repinned, &new_work),
        },
    );
    assert_eq!(today, Reading::Moves(vec![]));

    let (next, seen) = observe(
        Some(&cp),
        tick(12, vec![triage.clone()], repinned.clone(), new_work),
        EVALUATOR,
        place,
    );
    let (moves, transition) = advanced(&seen);
    assert_eq!(
        routes(moves),
        vec![("p1", Some("receiving"), Some("marshalling"))]
    );
    assert_eq!(moves[0].cause_event_id, triage.event_id);
    let transition = transition.expect("the repin is a model change");
    assert_eq!(
        reclassified(transition),
        vec![("p1", Some("marshalling"), Some("receiving"))]
    );
    assert_eq!(
        transition.reclassified[0]
            .pinned_before
            .as_ref()
            .map(|b| b.version),
        Some(1)
    );
    assert_eq!(
        transition.reclassified[0]
            .pinned_after
            .as_ref()
            .map(|b| b.version),
        Some(2)
    );
    assert_eq!(
        next.unwrap().snapshot.places.get("p1"),
        cp.snapshot.places.get("p1"),
        "the final position is where it started"
    );
}

/// A NEW PACKET IS ORDINARY ADMISSION. Its binding grows the manifest,
/// and so the identity, but the old model places it exactly as the new
/// one does, so it files onto the map as an ordinary move and no
/// transition is recorded.
#[test]
fn an_admission_is_ordinary_not_a_model_transition() {
    let cp = checkpoint();
    let admitted = model(
        &["backlog-item"],
        &[
            ("p1", "backlog-item", 1),
            ("p3", "approval", 1),
            ("p4", "backlog-item", 1),
        ],
        SPECS,
    );
    let mut work = old_work();
    work.push(("p4", "backlog-item", vec![]));
    let (next, seen) = observe(
        Some(&cp),
        tick(
            11,
            vec![cause(11, "p4", "jobs.job.created")],
            admitted.clone(),
            work,
        ),
        EVALUATOR,
        place,
    );
    let (moves, transition) = advanced(&seen);
    assert_eq!(routes(moves), vec![("p4", None, Some("receiving"))]);
    assert_eq!(transition, None);
    assert_eq!(next.unwrap().model.id(), admitted.id());
}

/// Unread, partial or malformed inputs are NOT a model: the resolver
/// names every one, and the fold returns the last checkpoint intact
/// rather than an empty registry or a fresh checkpoint.
#[test]
fn an_unread_or_partial_registry_leaves_the_checkpoint_intact() {
    let pins: Pins<'_> = &[("p1", "backlog-item", 9)];
    let mut specs = pinned(SPECS);
    specs.insert(("approval".into(), 1), Err("bad toml".into()));
    let partial = resolve(&inputs_for(&["backlog-item"], pins, &specs)).unwrap_err();
    assert_eq!(
        partial.reasons,
        vec!["p1 binds backlog-item@v9, which was not read".to_string()]
    );

    let malformed = resolve(&inputs_for(
        &["backlog-item"],
        &[("p3", "approval", 1)],
        &specs,
    ))
    .unwrap_err();
    assert_eq!(
        malformed.reasons,
        vec!["approval@v1 could not be read: bad toml".to_string()]
    );

    let mut dark = inputs_for(&["backlog-item"], &[("p1", "backlog-item", 1)], &specs);
    dark.protocols = None;
    dark.declarations
        .insert("stations".into(), Err("HTTP 503".into()));
    dark.bindings = Err("timeout".into());
    let unread = resolve(&dark).unwrap_err();
    assert_eq!(
        unread.reasons,
        vec![
            "declaration stations could not be read: HTTP 503".to_string(),
            "the pinned protocols could not be read".to_string(),
            "the packet bindings could not be read: timeout".to_string(),
        ]
    );

    let cp = checkpoint();
    let (kept, seen) = observe(
        Some(&cp),
        ModelTick {
            head: 12,
            causes: vec![cause(11, "p1", "jobs.step.completed")],
            truncated: false,
            model: Err(unread.clone()),
            work: vec![("p1", "backlog-item", vec!["triage"])],
        },
        EVALUATOR,
        place,
    );
    assert_eq!(seen, Observation::Unavailable(unread));
    assert_eq!(kept, Some(cp), "the last durable checkpoint stands");
}

/// RESTART AND REPLAY: the same checkpoint and the same tick conclude the
/// same rows and the same transition identity, every time; a different
/// cut is a different transition. A first reading says what it does
/// not cover.
#[test]
fn restart_and_replay_are_deterministic() {
    let cp = checkpoint();
    let run = |head: i64| {
        observe(
            Some(&cp),
            tick(
                head,
                vec![cause(11, "p1", "jobs.step.completed")],
                model_b(),
                vec![
                    ("p1", "backlog-item", vec!["triage"]),
                    ("p3", "approval", vec![]),
                ],
            ),
            EVALUATOR,
            place,
        )
    };
    let (first, second) = (run(12), run(12));
    assert_eq!(first, second);
    let id = |seen: &Observation| advanced(seen).1.map(|t| t.id);
    assert!(id(&first.1).is_some());
    assert_ne!(id(&first.1), id(&run(13).1));

    let (_, initial) = observe(
        None,
        tick(10, vec![], model_a(), old_work()),
        EVALUATOR,
        place,
    );
    match initial {
        Observation::Initial { coverage } => assert!(
            coverage.contains("nothing before log position 10 is covered"),
            "{coverage}"
        ),
        other => panic!("{other:?}"),
    }
}

/// A gap is named, never resynced as if it preserved real crossings: an
/// old evaluator this machine does not retain, a log that moved back, and a
/// batch past the bound each record neither crossings nor a transition.
#[test]
fn an_unretained_evaluator_or_a_log_gap_is_named_not_resynced() {
    let cp = checkpoint();
    let gap = |seen: &Observation| match seen {
        Observation::Gap {
            reason,
            previous,
            next,
            from_cursor,
            ..
        } => {
            assert_eq!(previous, model_a().id());
            assert_eq!(*from_cursor, 10);
            (reason.clone(), next.clone())
        }
        other => panic!("expected a gap: {other:?}"),
    };

    let upgraded = {
        let specs = pinned(SPECS);
        let mut inputs = inputs_for(
            &["backlog-item"],
            &[("p1", "backlog-item", 1), ("p3", "approval", 1)],
            &specs,
        );
        inputs.evaluator = "toy-evaluator-v2".into();
        resolve(&inputs).unwrap()
    };
    let (next, seen) = observe(
        Some(&cp),
        tick(
            12,
            vec![cause(11, "p1", "jobs.step.completed")],
            upgraded.clone(),
            old_work(),
        ),
        "toy-evaluator-v2",
        place,
    );
    let (reason, named) = gap(&seen);
    assert!(reason.contains("toy-evaluator-v1"), "{reason}");
    assert_eq!(named, *upgraded.id());
    assert_eq!(next.unwrap().model.id(), upgraded.id());

    let mut back = tick(5, vec![], model_b(), old_work());
    back.head = 5;
    let (reason, _) = gap(&observe(Some(&cp), back, EVALUATOR, place).1);
    assert!(reason.contains("moved back from 10 to 5"), "{reason}");

    let mut flood = tick(9_000, vec![], model_b(), old_work());
    flood.truncated = true;
    let (reason, _) = gap(&observe(Some(&cp), flood, EVALUATOR, place).1);
    assert!(reason.contains("more than 5000 events"), "{reason}");
}

/// THE IDENTITY IS THE CANONICAL MANIFEST: the same inputs read in any
/// order are one model, and any change to a retained input is another.
#[test]
fn model_identity_is_the_canonical_manifest() {
    let a = model_a();
    assert!(a.id().0.starts_with("placement-model-v1:"), "{}", a.id().0);
    let mut reordered = a.manifest().clone();
    reordered.declarations.insert(
        "stations".into(),
        serde_json::json!({"z": 1, "a": {"y": 2, "b": 3}}),
    );
    let mut again = a.manifest().clone();
    again.declarations.insert(
        "stations".into(),
        serde_json::json!({"a": {"b": 3, "y": 2}, "z": 1}),
    );
    assert_eq!(
        PlacementModel::of(reordered.clone()).id(),
        PlacementModel::of(again).id()
    );
    assert_ne!(PlacementModel::of(reordered).id(), a.id());
    assert_eq!(model_a().id(), a.id());
    assert_ne!(model_b().id(), a.id());
}

/// THE PORT: one commit holds the moves, the transition and the next
/// checkpoint. A duplicate replay writes nothing twice; a competing machine
/// that read an older checkpoint is fenced; a crash before commit
/// re-derives the identical commit from the checkpoint it reloads; and
/// both generations' manifests stay retained.
#[tokio::test]
async fn a_commit_lands_once_replays_idempotently_and_fences_a_competitor() {
    let store = InMemoryCheckpoints::default();
    let (first, seen) = observe(
        None,
        tick(10, vec![], model_a(), old_work()),
        EVALUATOR,
        place,
    );
    let initial = Commit::of(None, first, &seen).unwrap();
    assert_eq!(store.commit(&initial).await.unwrap(), Committed::Applied);
    let cp = store.load().await.unwrap().unwrap();

    let mixed = |cp: &Checkpoint, head: i64| {
        let (next, seen) = observe(
            Some(cp),
            tick(
                head,
                vec![cause(11, "p1", "jobs.step.completed")],
                model_b(),
                vec![
                    ("p1", "backlog-item", vec!["triage"]),
                    ("p3", "approval", vec![]),
                ],
            ),
            EVALUATOR,
            place,
        );
        Commit::of(Some(cp), next, &seen).unwrap()
    };
    // A crash before the commit loses nothing: the reloaded checkpoint
    // concludes the identical commit.
    let commit = mixed(&cp, 12);
    assert_eq!(commit, mixed(&store.load().await.unwrap().unwrap(), 12));

    assert_eq!(store.commit(&commit).await.unwrap(), Committed::Applied);
    assert_eq!(store.commit(&commit).await.unwrap(), Committed::Replayed);
    assert_eq!(store.moves().len(), 1);
    assert_eq!(store.transitions().len(), 1);

    let competitor = mixed(&cp, 14);
    assert_eq!(
        store.commit(&competitor).await.unwrap(),
        Committed::Fenced {
            holder: Some((12, model_b().id().clone()))
        }
    );
    assert_eq!(store.load().await.unwrap().unwrap().cursor, 12);
    assert_eq!(store.transitions().len(), 1);

    assert_eq!(
        store.manifest(model_a().id()).as_ref(),
        Some(model_a().manifest())
    );
    assert_eq!(
        store.manifest(model_b().id()).as_ref(),
        Some(model_b().manifest())
    );

    // An unavailable observation commits nothing.
    let unavailable = Observation::Unavailable(Unavailable {
        reasons: vec!["the pinned protocols could not be read".into()],
    });
    assert_eq!(Commit::of(Some(&cp), Some(cp.clone()), &unavailable), None);
}

fn unread_receiving(model: &PlacementModel, work: &Work) -> Snapshot {
    let mut snapshot = place(model, work);
    snapshot.places.retain(|_, region| *region != "receiving");
    snapshot.unread.push("receiving");
    snapshot
}

// A carried placement still belongs to the old model (87807962). Moving
// the checkpoint to the new model makes recovery look like packet work.
#[test]
fn an_unread_model_change_keeps_its_original_checkpoint() {
    let cp = checkpoint();
    let (kept, seen) = observe(
        Some(&cp),
        tick(
            12,
            vec![cause(11, "p3", "jobs.job.updated")],
            model_b(),
            old_work(),
        ),
        EVALUATOR,
        unread_receiving,
    );
    assert_eq!(kept, Some(cp));
    let Observation::Unavailable(why) = seen else {
        panic!("the model change cannot be judged: {seen:?}");
    };
    assert!(why.reasons.iter().any(|r| r.contains("p3")), "{why}");
    assert!(why.to_string().contains(&model_a().id().0), "{why}");
    assert!(why.to_string().contains(&model_b().id().0), "{why}");
}

#[test]
fn recovery_of_an_unread_model_change_is_not_a_work_crossing() {
    let cp = checkpoint();
    let (held, _) = observe(
        Some(&cp),
        tick(
            12,
            vec![cause(11, "p3", "jobs.job.updated")],
            model_b(),
            old_work(),
        ),
        EVALUATOR,
        unread_receiving,
    );
    let (next, seen) = observe(
        held.as_ref(),
        tick(
            13,
            vec![
                cause(11, "p3", "jobs.job.updated"),
                cause(13, "p3", "jobs.job.updated"),
            ],
            model_b(),
            old_work(),
        ),
        EVALUATOR,
        place,
    );
    let (moves, transition) = advanced(&seen);
    assert!(moves.is_empty(), "unchanged work: {moves:#?}");
    let transition = transition.expect("the recovered model change is named");
    assert_eq!(
        reclassified(transition),
        vec![("p3", Some("marshalling"), Some("receiving"))]
    );
    assert_eq!(transition.previous, *model_a().id());
    assert_eq!(transition.next, *model_b().id());
    assert_eq!((transition.from_cursor, transition.to_cursor), (10, 13));
    assert_eq!(next.unwrap().cursor, 13);
}

#[test]
fn a_real_crossing_survives_an_unread_model_change() {
    let cp = checkpoint();
    let work = vec![
        ("p1", "backlog-item", vec!["triage"]),
        ("p3", "approval", vec![]),
    ];
    let triage = cause(11, "p1", "jobs.step.completed");
    let (held, _) = observe(
        Some(&cp),
        tick(
            12,
            vec![triage.clone(), cause(12, "p3", "jobs.job.updated")],
            model_b(),
            work.clone(),
        ),
        EVALUATOR,
        unread_receiving,
    );
    let (_, seen) = observe(
        held.as_ref(),
        tick(
            13,
            vec![
                triage.clone(),
                cause(12, "p3", "jobs.job.updated"),
                cause(13, "p3", "jobs.job.updated"),
            ],
            model_b(),
            work,
        ),
        EVALUATOR,
        place,
    );
    let (moves, transition) = advanced(&seen);
    assert_eq!(
        routes(moves),
        vec![("p1", Some("receiving"), Some("marshalling"))]
    );
    assert_eq!(moves[0].cause_event_id, triage.event_id);
    assert_eq!(moves[0].at, triage.at);
    assert_eq!(
        reclassified(transition.expect("the reclassification survives")),
        vec![("p3", Some("marshalling"), Some("receiving"))]
    );
}

#[test]
fn an_unrelated_unread_region_does_not_block_known_reclassification() {
    let cp = checkpoint();
    let (next, seen) = observe(
        Some(&cp),
        tick(12, vec![], model_b(), old_work()),
        EVALUATOR,
        |m, work| {
            let mut snapshot = place(m, work);
            snapshot.unread.push("gating");
            snapshot
        },
    );
    let (moves, transition) = advanced(&seen);
    assert!(moves.is_empty());
    assert_eq!(
        reclassified(transition.expect("the known model change is judged")),
        vec![("p3", Some("marshalling"), Some("receiving"))]
    );
    assert_eq!(next.unwrap().model.id(), model_b().id());
}

#[test]
fn a_readable_new_model_cannot_replace_an_unread_old_placement() {
    let cp = checkpoint();
    let next_model = model(
        &[],
        &[("p1", "backlog-item", 1), ("p3", "approval", 1)],
        SPECS,
    );
    let (kept, seen) = observe(
        Some(&cp),
        tick(12, vec![], next_model, old_work()),
        EVALUATOR,
        unread_receiving,
    );
    assert_eq!(kept, Some(cp));
    assert!(matches!(seen, Observation::Unavailable(_)), "{seen:?}");
}
