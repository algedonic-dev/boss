//! The sensor registry answers the same on both `Sensors` adapters —
//! reliability mechanism C of design 3036296f, "adapters agree"
//! (`boss_testing::adapters_agree!`), on the next port in the census
//! order after the dispatcher's firing record (backlog be459ab9):
//! `Sensors`, which `InMemorySensors` and `PgSensors` implement.
//!
//! WHY THIS PORT. It is what the five-minute platform cadence polls
//! from, what a Stripe charge or a page view is recorded into, and what
//! a retro reads a sensor's window from. Every door test of those
//! surfaces (`sensors/http.rs`, the poller's tests) asks
//! `InMemorySensors`; production is answered by `PgSensors`. The two
//! stated their contract each in their own words — the double's own
//! module tests and the Postgres adapter's SQL — and nothing held one to
//! the other. This file is that statement, for every method of the port.
//!
//! The first run found the collation class the earlier suites found
//! (backlog 2987fb2d names `sensors (id, external_id)` among the tables
//! still disagreeing), fixed in this car in production code: three reads
//! promise an order over a text column and Postgres sorted each by the
//! database's locale, which ignores `-` at first level and folds case —
//! so `suite-ab` served before `suite-a-z` there and after it in memory.
//! `list` (by id), `unstamped` (a tie on `observed_at` broken by the
//! external id) and `window`'s `packets` (sorted and distinct) now sort
//! `COLLATE "C"`, byte order, the double's `Vec::sort` / `BTreeSet`
//! order. Cases `the_registry_is_listed_in_byte_order`,
//! `an_instant_tie_among_owed_readings_is_broken_in_byte_order` and
//! `a_windows_packets_are_distinct_and_in_byte_order`.
//!
//! THE SHAPE, the other suites': each case states its answer and each
//! adapter is held to that stated answer, not merely to the other one.
//! Instants are whole seconds, so Postgres's microseconds and the
//! double's nanoseconds compare equal. `published_at` is each adapter's
//! own clock (a column default, a wall read) and is the one field no
//! case compares. Every sensor this file declares starts `suite-`; the
//! migrations seed no sensor, and both adapters start empty.

use boss_jobs::sensors::{
    BatchOutcome, InMemorySensors, NewReading, PgSensors, PollRefusalClasses, PollRefusals,
    PollStamp, Reading, ReadingsWindow, RefusedMessage, SensorInput, SensorRow, Sensors,
    SensorsError,
};
use chrono::{DateTime, TimeZone, Utc};

boss_testing::adapters_agree! {
    adapters {
        in_memory => (InMemorySensors::new(), ()),
        postgres => {
            let db = boss_testing::TestDb::new().await;
            (PgSensors::new(db.pool.clone()), db)
        },
    }
    cases {
        an_empty_registry_answers_nothing_and_no_error,
        a_publish_is_insert_if_absent_and_keeps_the_held_row,
        the_registry_is_listed_in_byte_order,
        a_reading_is_insert_if_absent_per_sensor,
        a_reading_against_no_sensor_is_refused,
        owed_readings_are_oldest_first,
        an_instant_tie_among_owed_readings_is_broken_in_byte_order,
        the_first_stamp_wins_and_an_unknown_reading_is_refused,
        a_window_is_half_open_and_counts_what_arrived_and_what_was_stamped,
        a_windows_packets_are_distinct_and_in_byte_order,
        a_window_on_no_sensor_is_refused_not_zero,
        a_poll_stamp_moves_the_cursor_only_forward,
        a_poll_stamp_on_no_sensor_is_refused,
        poll_refusals_are_atomic_listed_and_concurrently_merged,
        processed_cursor_witnesses_merge_and_expire_only_behind_the_cursor,
        invalid_processed_witnesses_refuse_without_changing_the_poll,
        a_latched_poll_requires_explicit_measured_clearing,
        a_latched_poll_cannot_erase_a_witness_at_the_cursor,
        a_mixed_class_summary_round_trips_and_clears_without_erasing_permanent_keys,
        the_sweep_keeps_what_is_owed_and_ages_out_the_rest,
        the_latest_reading_is_the_newest_observation_and_none_before_any,
        a_latest_on_no_sensor_is_refused_not_none,
        a_gauges_readings_are_swept_by_age_alone,
    }
}

// ----- fixtures ------------------------------------------------------------

fn at(h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 29, h, m, 0).unwrap()
}

/// A polled sensor, valid by `validate_sensor`.
fn polled(id: &str) -> SensorInput {
    SensorInput {
        id: id.into(),
        source: "stripe".into(),
        credential: "stripe-restricted-read".into(),
        every_minutes: 15,
        opens: "receive-a-sponsorship".into(),
        subject_kind: "custom".into(),
        enabled: true,
        selector: None,
    }
}

/// A gauge (`GAUGE_SOURCES`, design 02894662): polled, opens nothing.
fn gauge(id: &str) -> SensorInput {
    SensorInput {
        source: "stripe-balance".into(),
        opens: String::new(),
        subject_kind: String::new(),
        ..polled(id)
    }
}

/// A push-only sensor (`PUSH_ONLY_SOURCES`): no credential, no period.
fn push_only(id: &str) -> SensorInput {
    SensorInput {
        source: "site".into(),
        credential: String::new(),
        every_minutes: 0,
        ..polled(id)
    }
}

fn reading(external_id: &str, observed_at: DateTime<Utc>) -> NewReading {
    NewReading {
        external_id: external_id.into(),
        observed_at,
        payload: serde_json::json!({ "id": external_id }),
    }
}

/// A row with the one field each adapter stamps from its own clock
/// fixed, so the rest compares whole.
fn unclocked(mut row: SensorRow) -> SensorRow {
    row.published_at = at(0, 0);
    row
}

async fn list<S: Sensors>(s: &S) -> Vec<SensorRow> {
    s.list()
        .await
        .expect("list answers")
        .into_iter()
        .map(unclocked)
        .collect()
}

async fn owed_ids<S: Sensors>(s: &S, sensor: &str) -> Vec<String> {
    s.unstamped(sensor)
        .await
        .expect("unstamped answers")
        .into_iter()
        .map(|r| r.external_id)
        .collect()
}

async fn declare<S: Sensors>(s: &S, sensors: &[SensorInput]) {
    s.publish("acme", sensors).await.expect("publish answers");
}

// ----- cases ---------------------------------------------------------------

/// Nothing declared: the list is empty and a sensor that does not exist
/// owes nothing — each an answer, never an error.
async fn an_empty_registry_answers_nothing_and_no_error<S: Sensors>(s: &S, adapter: &str) {
    assert!(list(s).await.is_empty(), "{adapter}");
    assert!(owed_ids(s, "suite-never").await.is_empty(), "{adapter}");
}

/// A publish inserts what is absent and nothing else: a second publish
/// naming a held id, even with a different declaration, keeps the held
/// row whole — its source, its tenant and the cursor its poller moved.
async fn a_publish_is_insert_if_absent_and_keeps_the_held_row<S: Sensors>(s: &S, adapter: &str) {
    let first = s
        .publish("acme", &[polled("suite-a")])
        .await
        .expect("first publish");
    assert_eq!(
        first,
        BatchOutcome {
            received: 1,
            inserted: 1
        },
        "{adapter}"
    );
    s.mark_polled(
        "suite-a",
        &PollStamp {
            polled_at: at(10, 0),
            cursor_at: Some(at(9, 0)),
            refused: None,
        },
    )
    .await
    .expect("mark_polled");
    let again = s
        .publish(
            "other",
            &[
                SensorInput {
                    every_minutes: 60,
                    enabled: false,
                    ..polled("suite-a")
                },
                push_only("suite-b"),
            ],
        )
        .await
        .expect("second publish");
    assert_eq!(
        again,
        BatchOutcome {
            received: 2,
            inserted: 1
        },
        "{adapter}"
    );
    assert_eq!(
        list(s).await,
        vec![
            SensorRow {
                id: "suite-a".into(),
                source: "stripe".into(),
                credential: "stripe-restricted-read".into(),
                every_minutes: 15,
                opens_kind: "receive-a-sponsorship".into(),
                subject_kind: "custom".into(),
                enabled: true,
                selector: None,
                tenant_id: "acme".into(),
                published_at: at(0, 0),
                last_polled_at: Some(at(10, 0)),
                cursor_at: Some(at(9, 0)),
                refused: None,
            },
            SensorRow {
                id: "suite-b".into(),
                source: "site".into(),
                credential: String::new(),
                every_minutes: 0,
                opens_kind: "receive-a-sponsorship".into(),
                subject_kind: "custom".into(),
                enabled: true,
                selector: None,
                tenant_id: "other".into(),
                published_at: at(0, 0),
                last_polled_at: None,
                cursor_at: None,
                refused: None,
            },
        ],
        "{adapter}"
    );
}

/// "Ordered by id" is BYTE order (`-` sorts before a letter) — the order
/// the double sorts by and the only one both adapters can hold.
async fn the_registry_is_listed_in_byte_order<S: Sensors>(s: &S, adapter: &str) {
    declare(
        s,
        &[polled("suite-b"), polled("suite-ab"), polled("suite-a-z")],
    )
    .await;
    let ids: Vec<String> = list(s).await.into_iter().map(|r| r.id).collect();
    assert_eq!(
        ids,
        vec!["suite-a-z", "suite-ab", "suite-b"],
        "{adapter}: every id byte for byte"
    );
}

/// A reading is new once per `(sensor, external id)`: a redelivered one
/// is counted received and not inserted, and keeps the first payload;
/// the same external id under another sensor is a different reading.
async fn a_reading_is_insert_if_absent_per_sensor<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[polled("suite-a"), polled("suite-b")]).await;
    let first = s
        .record(
            "suite-a",
            &[reading("ch_1", at(9, 0)), reading("ch_2", at(9, 1))],
        )
        .await
        .expect("record");
    assert_eq!((first.received, first.inserted), (2, 2), "{adapter}");
    let again = s
        .record(
            "suite-a",
            &[
                NewReading {
                    payload: serde_json::json!({ "id": "changed" }),
                    ..reading("ch_1", at(9, 5))
                },
                reading("ch_3", at(9, 2)),
            ],
        )
        .await
        .expect("record again");
    assert_eq!((again.received, again.inserted), (2, 1), "{adapter}");
    let other = s
        .record("suite-b", &[reading("ch_1", at(9, 0))])
        .await
        .expect("record under another sensor");
    assert_eq!(other.inserted, 1, "{adapter}: another sensor's ch_1");
    assert_eq!(
        s.unstamped("suite-a").await.expect("unstamped"),
        vec![
            Reading {
                sensor_id: "suite-a".into(),
                external_id: "ch_1".into(),
                observed_at: at(9, 0),
                payload: serde_json::json!({ "id": "ch_1" }),
                packet_id: None,
            },
            Reading {
                sensor_id: "suite-a".into(),
                external_id: "ch_2".into(),
                observed_at: at(9, 1),
                payload: serde_json::json!({ "id": "ch_2" }),
                packet_id: None,
            },
            Reading {
                sensor_id: "suite-a".into(),
                external_id: "ch_3".into(),
                observed_at: at(9, 2),
                payload: serde_json::json!({ "id": "ch_3" }),
                packet_id: None,
            },
        ],
        "{adapter}: the first delivery's instant and payload stand"
    );
}

/// A reading against a sensor the registry does not hold is
/// `UnknownSensor` — loud, never a silent insert of nothing.
async fn a_reading_against_no_sensor_is_refused<S: Sensors>(s: &S, adapter: &str) {
    let err = s
        .record("suite-none", &[reading("ch_1", at(9, 0))])
        .await
        .expect_err("a reading against nothing");
    assert!(
        matches!(err, SensorsError::UnknownSensor(ref id) if id == "suite-none"),
        "{adapter}: {err}"
    );
}

/// The owed readings are oldest OBSERVATION first, whatever order they
/// were recorded in, and a stamped reading owes nothing.
async fn owed_readings_are_oldest_first<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[polled("suite-a")]).await;
    s.record(
        "suite-a",
        &[
            reading("late", at(11, 0)),
            reading("early", at(9, 0)),
            reading("done", at(8, 0)),
            reading("mid", at(10, 0)),
        ],
    )
    .await
    .expect("record");
    s.stamp("suite-a", "done", "pkt-1").await.expect("stamp");
    assert_eq!(
        owed_ids(s, "suite-a").await,
        vec!["early", "mid", "late"],
        "{adapter}"
    );
}

/// Two owed readings observed at ONE instant are ordered by external id
/// in BYTE order — the poller opens packets in this order, so a locale
/// order would open them differently on the two adapters.
async fn an_instant_tie_among_owed_readings_is_broken_in_byte_order<S: Sensors>(
    s: &S,
    adapter: &str,
) {
    declare(s, &[polled("suite-a")]).await;
    s.record(
        "suite-a",
        &[
            reading("ch-b", at(9, 0)),
            reading("ch-ab", at(9, 0)),
            reading("ch-a-z", at(9, 0)),
            reading("ch-B", at(9, 0)),
        ],
    )
    .await
    .expect("record");
    // Byte order: 'B' (0x42) < 'a' (0x61); '-' (0x2d) < 'b'.
    assert_eq!(
        owed_ids(s, "suite-a").await,
        vec!["ch-B", "ch-a-z", "ch-ab", "ch-b"],
        "{adapter}: every external id byte for byte"
    );
}

/// A reading has one packet: the first stamp wins and a second is a
/// no-op, not an error. Stamping a reading that is not held is
/// `UnknownSensor`, naming the sensor and the external id.
async fn the_first_stamp_wins_and_an_unknown_reading_is_refused<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[polled("suite-a")]).await;
    s.record("suite-a", &[reading("ch_1", at(9, 0))])
        .await
        .expect("record");
    s.stamp("suite-a", "ch_1", "pkt-first")
        .await
        .expect("stamp");
    s.stamp("suite-a", "ch_1", "pkt-second")
        .await
        .expect("a second stamp is a no-op");
    let w = s
        .window("suite-a", at(0, 0), at(23, 0))
        .await
        .expect("window");
    assert_eq!(w.packets, vec!["pkt-first"], "{adapter}");
    let err = s
        .stamp("suite-a", "ch_404", "pkt-x")
        .await
        .expect_err("an unknown reading");
    assert!(
        matches!(err, SensorsError::UnknownSensor(ref id) if id == "suite-a/ch_404"),
        "{adapter}: {err}"
    );
}

/// The window is `[since, until)` over `observed_at` — the start
/// instant in, the end instant out — counts only its own sensor, and
/// splits what arrived into stamped and unstamped.
async fn a_window_is_half_open_and_counts_what_arrived_and_what_was_stamped<S: Sensors>(
    s: &S,
    adapter: &str,
) {
    declare(s, &[polled("suite-a"), polled("suite-b")]).await;
    s.record(
        "suite-a",
        &[
            reading("before", at(7, 59)),
            reading("start", at(8, 0)),
            reading("inside", at(9, 0)),
            reading("owed", at(9, 30)),
            reading("end", at(10, 0)),
        ],
    )
    .await
    .expect("record");
    s.record("suite-b", &[reading("elsewhere", at(9, 0))])
        .await
        .expect("record b");
    for (ext, pkt) in [("start", "pkt-1"), ("inside", "pkt-2"), ("end", "pkt-3")] {
        s.stamp("suite-a", ext, pkt).await.expect("stamp");
    }
    assert_eq!(
        s.window("suite-a", at(8, 0), at(10, 0))
            .await
            .expect("window"),
        ReadingsWindow {
            sensor_id: "suite-a".into(),
            since: at(8, 0),
            until: at(10, 0),
            arrived: 3,
            stamped: 2,
            unstamped: 1,
            packets: vec!["pkt-1".into(), "pkt-2".into()],
        },
        "{adapter}"
    );
}

/// A window's packets are sorted and DISTINCT, in byte order: two
/// readings stamped with one packet name it once.
async fn a_windows_packets_are_distinct_and_in_byte_order<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[polled("suite-a")]).await;
    s.record(
        "suite-a",
        &[
            reading("r1", at(9, 0)),
            reading("r2", at(9, 1)),
            reading("r3", at(9, 2)),
            reading("r4", at(9, 3)),
            reading("r5", at(9, 4)),
        ],
    )
    .await
    .expect("record");
    for (ext, pkt) in [
        ("r1", "pkt-b"),
        ("r2", "pkt-ab"),
        ("r3", "pkt-a-z"),
        ("r4", "pkt-B"),
        ("r5", "pkt-ab"),
    ] {
        s.stamp("suite-a", ext, pkt).await.expect("stamp");
    }
    let w = s
        .window("suite-a", at(0, 0), at(23, 0))
        .await
        .expect("window");
    assert_eq!((w.arrived, w.stamped), (5, 5), "{adapter}");
    assert_eq!(
        w.packets,
        vec!["pkt-B", "pkt-a-z", "pkt-ab", "pkt-b"],
        "{adapter}: distinct, every packet byte for byte"
    );
}

/// A window on a sensor the registry does not hold is `UnknownSensor`,
/// never a count of zero — a retro reading zero would read a quiet
/// week off a misspelling.
async fn a_window_on_no_sensor_is_refused_not_zero<S: Sensors>(s: &S, adapter: &str) {
    let err = s
        .window("suite-none", at(0, 0), at(23, 0))
        .await
        .expect_err("a window on nothing");
    assert!(
        matches!(err, SensorsError::UnknownSensor(ref id) if id == "suite-none"),
        "{adapter}: {err}"
    );
}

/// A poll stamp always takes its `polled_at`, moves the cursor only
/// FORWARD, and leaves it where it is when the poll saw nothing.
async fn a_poll_stamp_moves_the_cursor_only_forward<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[polled("suite-a")]).await;
    let stamps = [
        (at(10, 0), None, None),
        (at(10, 15), Some(at(10, 5)), Some(at(10, 5))),
        (at(10, 30), Some(at(9, 0)), Some(at(10, 5))),
        (at(10, 45), None, Some(at(10, 5))),
        (at(11, 0), Some(at(10, 50)), Some(at(10, 50))),
    ];
    for (polled_at, cursor_at, want) in stamps {
        s.mark_polled(
            "suite-a",
            &PollStamp {
                polled_at,
                cursor_at,
                refused: None,
            },
        )
        .await
        .expect("mark_polled");
        let row = &list(s).await[0];
        assert_eq!(
            (row.last_polled_at, row.cursor_at),
            (Some(polled_at), want),
            "{adapter}: after the stamp at {polled_at}"
        );
    }
}

fn refusal(key: &str) -> RefusedMessage {
    RefusedMessage {
        message_key: key.into(),
        size_bytes: 42,
        limit: boss_jobs::sensors::RefusalLimit::bytes(20, 42),
        reason: "readings_post_413".into(),
        at: at(10, 0),
    }
}

async fn processed_cursor_witnesses_merge_and_expire_only_behind_the_cursor<S: Sensors>(
    s: &S,
    adapter: &str,
) {
    use boss_jobs::sensors::CursorWitness;
    declare(s, &[polled("suite-processed")]).await;
    let stamp = |key: &str, instant| PollStamp {
        polled_at: at(11, 0),
        cursor_at: Some(instant),
        refused: Some(PollRefusals {
            processed: vec![CursorWitness {
                message_key: key.into(),
                at: instant,
            }],
            entries: vec![],
            truncated: 0,
            cleared: None,
            classes: None,
        }),
    };
    s.mark_polled("suite-processed", &stamp("a", at(10, 0)))
        .await
        .unwrap();
    assert_eq!(
        list(s).await[0].refused.as_ref().unwrap().processed,
        vec![CursorWitness {
            message_key: "a".into(),
            at: at(10, 0)
        }],
        "{adapter}"
    );
    let a = stamp("b", at(10, 0));
    let b = stamp("c", at(10, 0));
    let (a, b) = tokio::join!(
        s.mark_polled("suite-processed", &a),
        s.mark_polled("suite-processed", &b)
    );
    a.unwrap();
    b.unwrap();
    let keys = list(s).await[0]
        .refused
        .as_ref()
        .unwrap()
        .processed
        .iter()
        .map(|w| w.message_key.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        vec!["a", "b", "c"],
        "{adapter}: concurrent marks conserve both witness sets"
    );
    s.mark_polled(
        "suite-processed",
        &PollStamp {
            polled_at: at(11, 1),
            cursor_at: Some(at(10, 0)),
            refused: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        list(s).await[0].refused.as_ref().unwrap().processed.len(),
        3,
        "{adapter}"
    );
    s.mark_polled("suite-processed", &stamp("new", at(10, 1)))
        .await
        .unwrap();
    assert_eq!(
        list(s).await[0].refused.as_ref().unwrap().processed,
        vec![CursorWitness {
            message_key: "new".into(),
            at: at(10, 1)
        }],
        "{adapter}: only strictly older cursor keys expire"
    );
}

async fn invalid_processed_witnesses_refuse_without_changing_the_poll<S: Sensors>(
    s: &S,
    adapter: &str,
) {
    use boss_jobs::sensors::CursorWitness;
    declare(s, &[polled("suite-invalid-processed")]).await;
    let before = list(s).await;
    for processed in [
        (0..65)
            .map(|i| CursorWitness {
                message_key: i.to_string(),
                at: at(10, 0),
            })
            .collect(),
        vec![
            CursorWitness {
                message_key: "a".into(),
                at: at(10, 0)
            };
            2
        ],
        vec![CursorWitness {
            message_key: "bad\0".into(),
            at: at(10, 0),
        }],
        vec![CursorWitness {
            message_key: "future".into(),
            at: at(10, 1),
        }],
    ] {
        let result = s
            .mark_polled(
                "suite-invalid-processed",
                &PollStamp {
                    polled_at: at(11, 0),
                    cursor_at: Some(at(10, 0)),
                    refused: Some(PollRefusals {
                        processed,
                        entries: vec![],
                        truncated: 0,
                        cleared: None,
                        classes: None,
                    }),
                },
            )
            .await;
        assert!(
            matches!(result, Err(SensorsError::BadRequest(_))),
            "{adapter}: {result:?}"
        );
        assert_eq!(
            list(s).await,
            before,
            "{adapter}: clock/cursor/witness remain atomic"
        );
    }
}

async fn a_latched_poll_cannot_erase_a_witness_at_the_cursor<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[polled("suite-kept-witness")]).await;
    s.mark_polled(
        "suite-kept-witness",
        &PollStamp {
            polled_at: at(10, 0),
            cursor_at: Some(at(10, 0)),
            refused: Some(PollRefusals {
                processed: Vec::new(),
                entries: vec![refusal("old")],
                truncated: 0,
                cleared: None,
                classes: None,
            }),
        },
    )
    .await
    .unwrap();
    s.mark_polled(
        "suite-kept-witness",
        &PollStamp {
            polled_at: at(10, 15),
            cursor_at: None,
            refused: Some(PollRefusals {
                processed: Vec::new(),
                entries: vec![refusal("new")],
                truncated: 1,
                cleared: None,
                classes: None,
            }),
        },
    )
    .await
    .unwrap();
    let row = list(s)
        .await
        .into_iter()
        .find(|r| r.id == "suite-kept-witness")
        .unwrap();
    assert!(
        row.refused
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .any(|e| e.message_key == "old"),
        "{adapter}: a latch cannot erase a previously witnessed cursor key"
    );
    s.mark_polled(
        "suite-kept-witness",
        &PollStamp {
            polled_at: at(10, 30),
            cursor_at: None,
            refused: Some(PollRefusals {
                processed: Vec::new(),
                entries: vec![],
                truncated: 0,
                cleared: Some("remeasured: source window empty".into()),
                classes: None,
            }),
        },
    )
    .await
    .unwrap();
    let row = list(s)
        .await
        .into_iter()
        .find(|r| r.id == "suite-kept-witness")
        .unwrap();
    assert!(
        row.refused
            .unwrap()
            .entries
            .iter()
            .any(|e| e.message_key == "old"),
        "{adapter}: source absence at the cursor cannot erase a witnessed refusal"
    );
    s.mark_polled(
        "suite-kept-witness",
        &PollStamp {
            polled_at: at(10, 45),
            cursor_at: Some(at(10, 1)),
            refused: None,
        },
    )
    .await
    .unwrap();
    let row = list(s)
        .await
        .into_iter()
        .find(|r| r.id == "suite-kept-witness")
        .unwrap();
    assert!(
        row.refused.is_none_or(|w| w.entries.is_empty()),
        "{adapter}: only strictly behind the cursor may be evicted"
    );
}

async fn a_mixed_class_summary_round_trips_and_clears_without_erasing_permanent_keys<S: Sensors>(
    s: &S,
    adapter: &str,
) {
    declare(s, &[polled("suite-mixed-wrapper")]).await;
    let permanent = refusal("permanent");
    let summary = PollRefusalClasses {
        source_count: 257,
        permanent_413_count: 1,
        union_count: None,
    };
    s.mark_polled(
        "suite-mixed-wrapper",
        &PollStamp {
            polled_at: at(10, 0),
            cursor_at: Some(at(10, 0)),
            refused: Some(PollRefusals {
                processed: Vec::new(),
                entries: vec![permanent.clone()],
                truncated: 0,
                cleared: None,
                classes: Some(summary.clone()),
            }),
        },
    )
    .await
    .unwrap();
    let before = list(s)
        .await
        .into_iter()
        .find(|r| r.id == "suite-mixed-wrapper")
        .unwrap();
    assert_eq!(
        before.refused.as_ref().unwrap().classes,
        Some(summary),
        "{adapter}: preserve exact class counts and UNKNOWN union"
    );
    assert!(
        before.refused.as_ref().unwrap().is_latched(),
        "{adapter}: UNKNOWN is not a measured zero"
    );
    s.mark_polled(
        "suite-mixed-wrapper",
        &PollStamp {
            polled_at: at(10, 15),
            cursor_at: None,
            refused: Some(PollRefusals {
                processed: Vec::new(),
                entries: vec![permanent.clone()],
                truncated: 0,
                cleared: Some("source certified readable; permanent key remains witnessed".into()),
                classes: None,
            }),
        },
    )
    .await
    .unwrap();
    let row = list(s)
        .await
        .into_iter()
        .find(|r| r.id == "suite-mixed-wrapper")
        .unwrap();
    assert_eq!(row.cursor_at, before.cursor_at, "{adapter}");
    let witness = row.refused.unwrap();
    assert_eq!(
        witness.entries,
        vec![permanent],
        "{adapter}: measured source clearing retains permanent boundary keys"
    );
    assert!(
        witness.classes.is_none() && !witness.is_latched(),
        "{adapter}"
    );
}

async fn poll_refusals_are_atomic_listed_and_concurrently_merged<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[polled("suite-refused")]).await;
    let stamp = |key: &str| PollStamp {
        polled_at: at(10, 15),
        cursor_at: Some(at(10, 0)),
        refused: Some(PollRefusals {
            processed: Vec::new(),
            classes: None,
            entries: vec![refusal(key)],
            truncated: 0,
            cleared: None,
        }),
    };
    let a = stamp("a");
    let b = stamp("b");
    let (a, b) = tokio::join!(
        s.mark_polled("suite-refused", &a),
        s.mark_polled("suite-refused", &b)
    );
    a.unwrap();
    b.unwrap();
    let before = list(s)
        .await
        .into_iter()
        .find(|r| r.id == "suite-refused")
        .unwrap();
    assert_eq!(
        before
            .refused
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .map(|e| e.message_key.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"],
        "{adapter}"
    );
    let mut conflict = stamp("a");
    conflict.polled_at = at(11, 0);
    conflict.cursor_at = Some(at(11, 0));
    // Conflicting same-boundary evidence must fail atomically, rather than
    // merely failing after moving the poll clock or source cursor.
    conflict.cursor_at = Some(at(10, 0));
    conflict.refused.as_mut().unwrap().entries[0].size_bytes = 99;
    assert!(
        s.mark_polled("suite-refused", &conflict).await.is_err(),
        "{adapter}"
    );
    assert_eq!(
        list(s)
            .await
            .into_iter()
            .find(|r| r.id == "suite-refused")
            .unwrap(),
        before,
        "{adapter}"
    );
    let mut invalid = stamp("c");
    invalid.refused.as_mut().unwrap().entries =
        (0..65).map(|i| refusal(&format!("key{i}"))).collect();
    assert!(
        s.mark_polled("suite-refused", &invalid).await.is_err(),
        "{adapter}"
    );
    assert_eq!(
        list(s)
            .await
            .into_iter()
            .find(|r| r.id == "suite-refused")
            .unwrap(),
        before,
        "{adapter}"
    );
    s.mark_polled(
        "suite-refused",
        &PollStamp {
            polled_at: at(10, 30),
            cursor_at: Some(at(10, 0)),
            refused: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        list(s)
            .await
            .into_iter()
            .find(|r| r.id == "suite-refused")
            .unwrap()
            .refused,
        before.refused,
        "{adapter}"
    );
}

async fn a_latched_poll_requires_explicit_measured_clearing<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[polled("suite-latched")]).await;
    let latch = PollRefusals {
        processed: Vec::new(),
        classes: None,
        entries: vec![refusal("a")],
        truncated: 3,
        cleared: None,
    };
    s.mark_polled(
        "suite-latched",
        &PollStamp {
            polled_at: at(10, 0),
            cursor_at: None,
            refused: Some(latch.clone()),
        },
    )
    .await
    .unwrap();
    s.mark_polled(
        "suite-latched",
        &PollStamp {
            polled_at: at(10, 15),
            cursor_at: None,
            refused: None,
        },
    )
    .await
    .unwrap();
    let before = list(s)
        .await
        .into_iter()
        .find(|r| r.id == "suite-latched")
        .unwrap();
    assert_eq!(before.refused, Some(latch), "{adapter}");
    let mut clear = PollStamp {
        polled_at: at(10, 30),
        cursor_at: None,
        refused: Some(PollRefusals {
            processed: Vec::new(),
            classes: None,
            entries: vec![],
            truncated: 0,
            cleared: None,
        }),
    };
    assert!(
        s.mark_polled("suite-latched", &clear).await.is_err(),
        "{adapter}"
    );
    assert_eq!(
        list(s)
            .await
            .into_iter()
            .find(|r| r.id == "suite-latched")
            .unwrap(),
        before,
        "{adapter}"
    );
    clear.refused.as_mut().unwrap().cleared = Some("remeasured: no refused keys remain".into());
    s.mark_polled("suite-latched", &clear).await.unwrap();
    let row = list(s)
        .await
        .into_iter()
        .find(|r| r.id == "suite-latched")
        .unwrap();
    assert_eq!(row.cursor_at, None, "{adapter}");
    assert!(row.refused.unwrap().cleared.is_some(), "{adapter}");
}

/// A poll stamp on a sensor the registry does not hold is
/// `UnknownSensor`, not an update of nothing.
async fn a_poll_stamp_on_no_sensor_is_refused<S: Sensors>(s: &S, adapter: &str) {
    let err = s
        .mark_polled(
            "suite-none",
            &PollStamp {
                polled_at: at(10, 0),
                cursor_at: None,
                refused: None,
            },
        )
        .await
        .expect_err("a stamp on nothing");
    assert!(
        matches!(err, SensorsError::UnknownSensor(ref id) if id == "suite-none"),
        "{adapter}: {err}"
    );
}

/// The sweep deletes readings observed strictly BEFORE the cutoff that
/// owe nothing: a polled sensor's once stamped, a push-only sensor's by
/// age alone. A polled sensor's reading still owed a packet is kept at
/// any age, and the cutoff instant itself is kept. Answers how many.
async fn the_sweep_keeps_what_is_owed_and_ages_out_the_rest<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[polled("suite-a"), push_only("suite-site")]).await;
    s.record(
        "suite-a",
        &[
            reading("old-stamped", at(7, 0)),
            reading("old-owed", at(7, 0)),
            reading("edge-stamped", at(8, 0)),
            reading("new-stamped", at(9, 0)),
        ],
    )
    .await
    .expect("record a");
    s.record(
        "suite-site",
        &[
            reading("view-old", at(7, 0)),
            reading("view-edge", at(8, 0)),
        ],
    )
    .await
    .expect("record site");
    for ext in ["old-stamped", "edge-stamped", "new-stamped"] {
        s.stamp("suite-a", ext, "pkt-1").await.expect("stamp");
    }
    assert_eq!(
        s.sweep(at(8, 0)).await.expect("sweep"),
        2,
        "{adapter}: old-stamped and view-old"
    );
    assert_eq!(owed_ids(s, "suite-a").await, vec!["old-owed"], "{adapter}");
    let a = s
        .window("suite-a", at(0, 0), at(23, 0))
        .await
        .expect("window a");
    assert_eq!((a.arrived, a.stamped), (3, 2), "{adapter}");
    let site = s
        .window("suite-site", at(0, 0), at(23, 0))
        .await
        .expect("window site");
    assert_eq!(site.arrived, 1, "{adapter}: view-edge stays");
}

/// The gauge's reader (design 02894662): the one reading observed
/// LATEST, whole — a projection's input, not a count — and `None` for a
/// declared sensor that has read nothing yet. A tie on the instant is
/// broken by the external id in byte order, the later one winning, so
/// both adapters name the same row.
async fn the_latest_reading_is_the_newest_observation_and_none_before_any<S: Sensors>(
    s: &S,
    adapter: &str,
) {
    declare(s, &[gauge("suite-g"), polled("suite-a")]).await;
    assert_eq!(
        s.latest("suite-g").await.expect("latest"),
        None,
        "{adapter}"
    );
    s.record(
        "suite-g",
        &[
            reading("balance@b", at(10, 0)),
            reading("balance@c", at(9, 0)),
            reading("balance@a", at(10, 0)),
        ],
    )
    .await
    .expect("record g");
    s.record("suite-a", &[reading("ch_later", at(11, 0))])
        .await
        .expect("record a");
    assert_eq!(
        s.latest("suite-g").await.expect("latest"),
        Some(Reading {
            sensor_id: "suite-g".into(),
            external_id: "balance@b".into(),
            observed_at: at(10, 0),
            payload: serde_json::json!({ "id": "balance@b" }),
            packet_id: None,
        }),
        "{adapter}: the newest of THIS sensor, the byte-later id on a tie"
    );
}

/// A latest read of a sensor the registry does not hold is named, never
/// `None` — "no reading yet" and "no such sensor" are different answers.
async fn a_latest_on_no_sensor_is_refused_not_none<S: Sensors>(s: &S, adapter: &str) {
    let err = s.latest("suite-none").await.expect_err("latest on nothing");
    assert!(
        matches!(err, SensorsError::UnknownSensor(ref id) if id == "suite-none"),
        "{adapter}: {err}"
    );
}

/// A gauge's reading owes no packet, so the sweep takes it by age alone,
/// as it takes a push-only one.
async fn a_gauges_readings_are_swept_by_age_alone<S: Sensors>(s: &S, adapter: &str) {
    declare(s, &[gauge("suite-g")]).await;
    s.record(
        "suite-g",
        &[
            reading("balance@old", at(7, 0)),
            reading("balance@new", at(9, 0)),
        ],
    )
    .await
    .expect("record g");
    assert_eq!(s.sweep(at(8, 0)).await.expect("sweep"), 1, "{adapter}");
    assert_eq!(
        s.latest("suite-g")
            .await
            .expect("latest")
            .map(|r| r.external_id),
        Some("balance@new".to_string()),
        "{adapter}"
    );
}
