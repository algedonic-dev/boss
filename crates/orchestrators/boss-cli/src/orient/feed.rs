//! FEED: how much work stands in front of each station that limits it,
//! one line a constraint (backlog f8ae2894, design 09bf454d R2). Every
//! seat reads PIPELINE before every builder dispatch (David, 2026-12-01),
//! and until this each counted it by hand. The count, the room and the
//! verdict are the server's (`boss_jobs::station_feed`); this renders
//! them and adds nothing up.

use boss_jobs::station_feed::FeedReading;
use serde_json::Value;

pub(super) const PATH: &str = "/api/stations/load";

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

fn line(name: &str, feed: &FeedReading) -> String {
    let (Some(count), Some(room), Some(may_start), Some(runs), Some(depth)) = (
        feed.count,
        feed.room,
        feed.may_start,
        &feed.runs,
        feed.depth,
    ) else {
        return format!(
            "  FEED {name} — UNREAD, limit {}: {} (no count and no room is known)",
            feed.limit,
            feed.unread.join("; ")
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
    parts.push(format!("{depth} at {name} (running and waiting)"));
    let verdict = match may_start {
        true => "OPEN: a builder may start",
        false => "FULL: no builder starts (shown, not enforced)",
    };
    format!(
        "  FEED {name} — {count} of {}, room {room}: {} · {verdict} · read {}",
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
                 + 0 building at repair + 3 at gates (running and waiting) · \
                 OPEN: a builder may start · read 13:51:19Z"
            ]
        );
    }

    /// The verdict is the server's: this verb never compares the numbers.
    #[test]
    fn a_full_feed_says_no_builder_starts_and_that_nothing_enforces_it() {
        let mut full = feed();
        full["may_start"] = json!(false);
        let [line] = &of(full)[..] else {
            panic!("one line")
        };
        assert!(
            line.contains("FULL: no builder starts (shown, not enforced)")
                && !line.contains("OPEN"),
            "{line}"
        );
    }

    #[test]
    fn an_unread_part_prints_no_count_and_no_room() {
        for key in ["count", "room", "may_start", "runs", "depth"] {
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
