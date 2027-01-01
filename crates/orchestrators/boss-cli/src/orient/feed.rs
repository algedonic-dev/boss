//! FEED: how much work stands in front of each station that limits it,
//! one line a constraint (backlog f8ae2894, design 09bf454d R2). Every
//! seat reads PIPELINE before every builder dispatch (David, 2026-12-01),
//! and until this each counted it by hand. The count, the room and the
//! verdict are the server's (`boss_jobs::station_feed`); this renders
//! them and adds nothing up.

use boss_jobs::station_feed::{FeedReading, OWED_PART, UrgentPass};
use serde_json::Value;

pub(crate) const PATH: &str = "/api/stations/load";

fn id8(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// The lines for what [`PATH`] answered. A read that cannot be used is a
/// line saying so, never a feed with room.
pub(super) fn lines(read: &anyhow::Result<Option<Value>>) -> Vec<String> {
    let rows = match read {
        Ok(Some(body)) => body.get("data").and_then(Value::as_array),
        Ok(None) => None,
        Err(e) => return vec![format!("  FEED — UNREAD: {e:#}")],
    };
    let Some(rows) = rows else {
        return vec![format!("  FEED — UNREAD: {PATH} answered no list")];
    };
    if rows.iter().all(|row| row.get("feed").is_none()) {
        return vec![format!(
            "  FEED — UNREAD: {PATH} serves no feed (a server older than f8ae2894)"
        )];
    }
    let feeds: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            let name = row.get("station").and_then(Value::as_str).unwrap_or("?");
            let feed = row.get("feed").filter(|feed| !feed.is_null())?;
            Some(match serde_json::from_value(feed.clone()) {
                Ok(reading) => line(name, &reading),
                Err(e) => format!("  FEED {name} — UNREAD: the feed served cannot be read: {e}"),
            })
        })
        .collect();
    if feeds.is_empty() {
        return vec!["  FEED — none: no station declares a feed_limit".into()];
    }
    feeds
}

/// Whether an urgent build would pass a full feed (09bf454d Q3), off the
/// holder the server names. A server that names none is unknown, which is
/// said, never read as a pass that is free.
fn urgent(feed: &FeedReading) -> String {
    // The door gives no pass at a limit of 0 (`judge_feed_claim`).
    if feed.limit <= 0 {
        return "nor an urgent one: the limit is 0".into();
    }
    match &feed.urgent_pass {
        Some(UrgentPass { held_by: None }) => "one urgent build may pass".into(),
        Some(UrgentPass { held_by: Some(run) }) => {
            format!("nor an urgent one: run {} holds the pass", id8(run))
        }
        None => "whether an urgent one may pass was not served".into(),
    }
}

fn line(name: &str, feed: &FeedReading) -> String {
    let (Some(count), Some(room), Some(may_start), Some(runs), Some(depth), true) = (
        feed.count,
        feed.room,
        feed.may_start,
        &feed.runs,
        feed.depth,
        feed.unread.is_empty(),
    ) else {
        let why = match feed.unread.is_empty() {
            true => "the server served no count".to_string(),
            false => feed.unread.join("; "),
        };
        return format!(
            "  FEED {name} — UNREAD, limit {}: {why} (no count and no room is known)",
            feed.limit,
        );
    };
    let at = |station: &String| {
        let ids: Vec<&str> = runs
            .iter()
            .filter(|r| r.station == *station)
            .map(|r| id8(&r.run))
            .collect();
        match ids.as_slice() {
            [] => format!("0 building at {station}"),
            ids => format!("{} building at {station} ({})", ids.len(), ids.join(", ")),
        }
    };
    let mut parts: Vec<String> = feed.fed_by.iter().map(at).collect();
    // A limit no station feeds counts no build (backlog 98a38ff6: the
    // review station's WIP target), so its depth is waiting and worked
    // rather than running, and its verdict names no builder.
    let fed = !feed.fed_by.is_empty();
    let depth_is = match fed {
        true => "running and waiting",
        false => "waiting and worked",
    };
    parts.push(format!("{depth} at {name} ({depth_is})"));
    // A fed limit is enforced: the claim door refuses a new builder claim
    // on a full feed (22d20e93; review 181512c5 F2). A limit no station
    // feeds has no claim to refuse, so it is only shown.
    let verdict = match (fed, may_start) {
        (true, true) => "OPEN: a builder may start".to_string(),
        (true, false) => format!(
            "FULL: no ordinary builder starts (the claim door refuses one); {}",
            urgent(feed)
        ),
        (false, true) => "OPEN: under its limit".to_string(),
        (false, false) => "FULL: at its limit (shown, not enforced)".to_string(),
    };
    // Held cars whose CHANGES stands at their held head hold no place
    // (6e5570d0, David's decision_20261207T1805Z): each is first in line
    // for the next build, so it is named after the verdict, never in the
    // count. A server that names none (older than f70c4726) shows none.
    let cars: Vec<&str> = feed
        .owed_repairs
        .iter()
        .flatten()
        .map(|o| id8(&o.car))
        .collect();
    let owed = match cars.as_slice() {
        [] => String::new(),
        cars => format!(
            " · {} {OWED_PART}, first in line, no place held ({})",
            cars.len(),
            cars.join(", ")
        ),
    };
    format!(
        "  FEED {name} — {count} of {}, room {room}: {} · {verdict}{owed} · read {}",
        feed.limit,
        parts.join(" + "),
        feed.read_at.format("%H:%M:%SZ")
    )
}

#[cfg(test)]
mod tests {
    use super::lines;
    use serde_json::{Value, json};

    fn feed() -> Value {
        json!({
            "limit": 6, "count": 5, "room": 1, "may_start": true,
            "fed_by": ["build", "repair"],
            "runs": [
                { "run": "5d25ccd7-9198-4d71-9aaa-43bacf28bddb", "station": "build" },
                { "run": "9078241f-157b-4bc3-89f8-46009e2efd25", "station": "build" },
            ],
            "depth": 3, "depth_read": "GET /api/stations/gates/queue", "unread": [],
            "owed_repairs": [],
            "read_at": "2026-12-01T13:51:19.100345Z",
        })
    }

    fn of(feed: Value) -> Vec<String> {
        lines(&Ok(Some(json!({ "data": [
            { "station": "build", "depth": 9, "feed": null },
            { "station": "gates", "depth": 3, "feed": feed },
        ] }))))
    }

    #[test]
    fn one_line_says_the_count_the_limit_the_room_and_what_was_counted() {
        assert_eq!(
            of(feed()),
            [
                "  FEED gates — 5 of 6, room 1: 2 building at build (5d25ccd7, 9078241f) \
                 + 0 building at repair + 3 at gates (running and waiting) · OPEN: a \
                 builder may start · read 13:51:19Z"
            ]
        );
    }

    /// Backlog 6e5570d0, David's decision_20261207T1805Z: the held cars
    /// owed a repair hold no place. They are named after the verdict, as
    /// first in line, never as a part of the count.
    #[test]
    fn the_cars_owed_a_repair_are_named_first_in_line_and_hold_no_place() {
        let mut open = feed();
        open["owed_repairs"] = json!([
            { "car": "be1c3c3d-3d56-460b-928b-a6cb4711b436", "item": null, "branch": null },
            { "car": "3c1420ad-0000-4000-8000-000000000000", "item": null, "branch": null },
        ]);
        assert_eq!(
            of(open),
            [
                "  FEED gates — 5 of 6, room 1: 2 building at build (5d25ccd7, 9078241f) \
                 + 0 building at repair + 3 at gates (running and waiting) · OPEN: a builder \
                 may start · 2 owed a repair, first in line, no place held (be1c3c3d, \
                 3c1420ad) · read 13:51:19Z"
            ]
        );
    }

    /// A server that names no held cars (older than f70c4726) counted
    /// none, which is the count now: its line reads, naming none.
    #[test]
    fn a_server_that_names_no_owed_repairs_still_reads_its_count() {
        let mut older = feed();
        older
            .as_object_mut()
            .expect("an object")
            .remove("owed_repairs");
        let [line] = &of(older)[..] else {
            panic!("one line")
        };
        assert!(
            !line.contains("UNREAD") && line.contains("room 1") && !line.contains("owed"),
            "{line}"
        );
    }

    /// The verdict is the server's: this verb never compares the numbers.
    #[test]
    fn a_full_feed_says_no_builder_starts_and_that_the_claim_door_refuses_one() {
        let mut full = feed();
        full["may_start"] = json!(false);
        let [line] = &of(full)[..] else {
            panic!("one line")
        };
        assert!(
            line.contains("FULL: no ordinary builder starts (the claim door refuses one)")
                && !line.contains("not enforced")
                && !line.contains("OPEN"),
            "{line}"
        );
    }

    /// Backlog f8ae2894, design 09bf454d Q3: a full feed still passes one
    /// urgent build, so the line says whether the next one would pass. A
    /// server that does not say who holds the pass is not a free one.
    #[test]
    fn a_full_feed_says_whether_an_urgent_build_would_pass() {
        let full = |pass: Option<Value>| {
            let mut full = feed();
            full["may_start"] = json!(false);
            if let Some(pass) = pass {
                full["urgent_pass"] = pass;
            }
            of(full).remove(0)
        };
        let free = full(Some(json!({ "held_by": null })));
        assert!(free.contains("; one urgent build may pass ·"), "{free}");
        let held = full(Some(
            json!({ "held_by": "9078241f-157b-4bc3-89f8-46009e2efd25" }),
        ));
        assert!(
            held.contains("; nor an urgent one: run 9078241f holds the pass ·"),
            "{held}"
        );
        let mut shut = feed();
        shut["limit"] = json!(0);
        shut["may_start"] = json!(false);
        shut["urgent_pass"] = json!({ "held_by": null });
        let shut = of(shut).remove(0);
        assert!(
            shut.contains("; nor an urgent one: the limit is 0 ·"),
            "{shut}"
        );
        let unsaid = full(None);
        assert!(
            unsaid.contains("; whether an urgent one may pass was not served ·"),
            "{unsaid}"
        );
    }

    /// Backlog 98a38ff6: a limit no station feeds — the review station's
    /// WIP target — is judged on the station's depth alone (a car owed a
    /// repair holds no place, 6e5570d0), and its verdict names no
    /// builder, since no build is counted against it.
    #[test]
    fn a_limit_no_station_feeds_judges_the_depth_and_names_no_builder() {
        let review = |depth: u64, owed: Value, may_start: bool| {
            let count = depth;
            let feed = json!({
                "limit": 6, "count": count, "room": 6_u64.saturating_sub(count),
                "may_start": may_start, "fed_by": [], "runs": [], "depth": depth,
                "depth_read": "GET /api/stations/review/queue", "unread": [],
                "owed_repairs": owed,
                "read_at": "2026-12-05T11:45:00.5Z",
            });
            lines(&Ok(Some(json!({ "data": [
                { "station": "review", "depth": depth, "feed": feed },
            ] }))))
        };
        assert_eq!(
            review(20, json!([]), false),
            [
                "  FEED review — 20 of 6, room 0: 20 at review (waiting and worked) · FULL: \
                 at its limit (shown, not enforced) · read 11:45:00Z"
            ]
        );
        assert_eq!(
            review(2, json!([]), true),
            [
                "  FEED review — 2 of 6, room 4: 2 at review (waiting and worked) · OPEN: \
                 under its limit · read 11:45:00Z"
            ]
        );
        let owed = json!([
            { "car": "be1c3c3d-3d56-460b-928b-a6cb4711b436", "item": null, "branch": null },
        ]);
        assert_eq!(
            review(5, owed, true),
            [
                "  FEED review — 5 of 6, room 1: 5 at review (waiting and worked) · OPEN: \
                 under its limit · 1 owed a repair, first in line, no place held (be1c3c3d) \
                 · read 11:45:00Z"
            ]
        );
    }

    #[test]
    fn an_unread_part_prints_no_count_and_no_room() {
        for key in [
            "count",
            "room",
            "may_start",
            "runs",
            "depth",
            "owed_repairs",
        ] {
            let mut unread = feed();
            unread[key] = Value::Null;
            unread["unread"] = json!(["run 5d25ccd7: its building step holds no claim", "more"]);
            assert_eq!(
                of(unread),
                [
                    "  FEED gates — UNREAD, limit 6: run 5d25ccd7: its building step holds no \
                     claim; more (no count and no room is known)"
                ],
                "{key}"
            );
        }
    }

    #[test]
    fn a_read_that_cannot_be_used_is_never_a_feed_with_room() {
        let unreadable = [
            (lines(&Err(anyhow::anyhow!("HTTP 503"))), "HTTP 503"),
            (lines(&Ok(None)), "answered no list"),
            (lines(&Ok(Some(json!({ "total": 0 })))), "answered no list"),
            (lines(&Ok(Some(json!({ "data": [] })))), "serves no feed"),
            (
                lines(&Ok(Some(json!({ "data": [{ "station": "gates" }] })))),
                "older than f8ae2894",
            ),
            (of(json!({ "limit": 6 })), "cannot be read"),
        ];
        for (got, says) in unreadable {
            let [line] = &got[..] else {
                panic!("{says}: {got:?}")
            };
            assert!(
                line.contains("UNREAD") && line.contains(says) && !line.contains("room"),
                "{says}: {line}"
            );
        }
        assert_eq!(
            of(Value::Null),
            ["  FEED — none: no station declares a feed_limit"]
        );
    }
}
