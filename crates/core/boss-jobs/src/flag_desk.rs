//! WHOSE DESK A FLAG REACHES (design 59728673 car 2, answering backlog
//! 274148b2): the first seated person up the job's station line, else
//! every holder of the root's authority role.
//!
//! A flag (`crate::flags`, car 1) is a decision a job owes a person. It
//! names no person: who answers it is COMPUTED at read time from the
//! seating record, never stored per job, so seating someone lower in the
//! tree is one write to their people row and re-routes every open flag
//! with no migration (D4).
//!
//! - THE WALK (D3). It starts at the station the job's live step is
//!   queued at (`metadata.at`, a station id), else at the job's protocol
//!   owner station (`metadata.owner` on its workflow row), and follows
//!   [`crate::station_tree::line_of`] up to the root. There is no "zone"
//!   link: a zone is the cockpit Twin's drawing config, not BOSS data.
//! - THE SEAT (D4). A person's seats are the `stations` list on their
//!   people row, by station NAME — the agents registry's shape. The
//!   first station on the line at which any active person is seated
//!   decides: every person seated there gets the flag.
//! - THE FALLBACK (D4). No person seated anywhere on the line: the flag
//!   reaches every active holder of [`FALLBACK_ROLE`]. With only David
//!   on the roster, seated nowhere, that is the item's success test —
//!   every flagged job on his desk, with no seat write.
//!
//! Everything here is pure; `http::flags::desk_flags` does the reads.

use crate::stations::StationSpec;

/// The authority role the root station's flags fall back to. The root
/// row (`infra/platform/stations/algedonic.toml`) declares no authority
/// role of its own, and the root owns intake and decisions (the
/// backlog, approvals), whose protocol steps are `platform-admin`'s: the
/// operator who owns the deployment, `boss_core::roles`'s one name for
/// it. Read from there rather than typed again here.
pub const FALLBACK_ROLE: &str = boss_core::roles::PLATFORM_ADMIN_ROLE;

/// One active person and the stations they are seated at, by name, in
/// their row's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seat {
    pub person: String,
    pub stations: Vec<String>,
}

/// Whose desk a flag reaches, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipients {
    /// The people the flag reaches, sorted and without repeats. Empty
    /// only when nobody is seated on the line AND nobody holds the
    /// fallback role: a flag no desk shows, which the read names.
    pub people: Vec<String>,
    /// The station (by name) whose seated people they are; `None` when
    /// the fallback chose them.
    pub seated_at: Option<String>,
}

impl Recipients {
    /// Whether no seat on the line decided, so the fallback did.
    pub fn by_fallback(&self) -> bool {
        self.seated_at.is_none()
    }
}

/// The station a flagged job's walk starts at (D3): the first live
/// (ready or active) step's `metadata.at`, else the protocol's owner.
pub fn start_station<'a>(
    live_step_at: impl IntoIterator<Item = Option<&'a str>>,
    protocol_owner: Option<&'a str>,
) -> Option<&'a str> {
    live_step_at
        .into_iter()
        .flatten()
        .find(|at| !at.is_empty())
        .or(protocol_owner)
}

/// Resolve the recipients along `line` (the station first, the root
/// last, as [`crate::station_tree::line_of`] answers it).
pub fn recipients(line: &[&StationSpec], seats: &[Seat], fallback: &[String]) -> Recipients {
    for station in line {
        let mut people: Vec<String> = seats
            .iter()
            .filter(|s| s.stations.contains(&station.name))
            .map(|s| s.person.clone())
            .collect();
        if !people.is_empty() {
            people.sort();
            people.dedup();
            return Recipients {
                people,
                seated_at: Some(station.name.clone()),
            };
        }
    }
    let mut people = fallback.to_vec();
    people.sort();
    people.dedup();
    Recipients {
        people,
        seated_at: None,
    }
}

/// Whole seconds from a flag's `at` (RFC 3339) to `now`; `None` when the
/// stamp does not parse, so an unreadable time is shown as unknown and
/// never as a fresh flag. A stamp ahead of `now` reads 0.
pub fn age_seconds(at: &str, now: chrono::DateTime<chrono::Utc>) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(at).ok()?;
    Some((now - at.with_timezone(&chrono::Utc)).num_seconds().max(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::WorkflowStatus;
    use crate::station_queue::StationPredicate;
    use crate::stations::{StationKind, StationMode};

    fn row(name: &str, id: &str, parent: Option<&str>) -> StationSpec {
        let mut s = StationSpec::draft(
            name,
            name,
            StationKind::Group,
            StationPredicate {
                tags_any: vec![format!("station:{name}")],
                ..Default::default()
            },
            chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
        );
        s.status = WorkflowStatus::Active;
        s.id = Some(id.into());
        s.parent = parent.map(str::to_string);
        s.mode = Some(StationMode::Standing);
        s
    }

    fn tree() -> Vec<StationSpec> {
        vec![
            row("algedonic", "id-root", None),
            row("engineering", "id-eng", Some("id-root")),
            row("review", "id-review", Some("id-eng")),
        ]
    }

    fn seat(person: &str, stations: &[&str]) -> Seat {
        Seat {
            person: person.into(),
            stations: stations.iter().map(|s| s.to_string()).collect(),
        }
    }

    // The item's success test, in the pure rule: only David, seated
    // nowhere, holding the root's authority role — every flag, wherever
    // its job stands, reaches him, by the fallback.
    #[test]
    fn with_nobody_seated_every_flag_reaches_the_holders_of_the_roots_role() {
        let tree = tree();
        let david = vec!["emp-david".to_string()];
        for start in [Some("id-review"), Some("id-eng"), Some("id-root"), None] {
            let line = crate::station_tree::line_of(&tree, start);
            let r = recipients(&line, &[], &david);
            assert_eq!(r.people, david, "from {start:?}");
            assert!(r.by_fallback());
        }
    }

    // D4: the FIRST seated person up the line decides, so seating someone
    // lower re-routes the flag from the data alone; a seat above the
    // job's line, or beside it, does not.
    #[test]
    fn the_first_station_up_the_line_with_a_seated_person_decides() {
        let tree = tree();
        let fallback = vec!["emp-david".to_string()];
        let seats = vec![
            seat("emp-lead", &["engineering"]),
            seat("emp-root", &["algedonic"]),
        ];
        let from_review = crate::station_tree::line_of(&tree, Some("id-review"));
        let r = recipients(&from_review, &seats, &fallback);
        assert_eq!(r.people, vec!["emp-lead".to_string()]);
        assert_eq!(r.seated_at.as_deref(), Some("engineering"));

        let seats_lower = vec![
            seat("emp-lead", &["engineering"]),
            seat("emp-reviewer", &["build", "review"]),
        ];
        let r = recipients(&from_review, &seats_lower, &fallback);
        assert_eq!(r.people, vec!["emp-reviewer".to_string()]);

        let at_root = crate::station_tree::line_of(&tree, Some("id-root"));
        let r = recipients(&at_root, &seats_lower, &fallback);
        assert!(
            r.by_fallback(),
            "a seat below the job's station is not on its line"
        );
        assert_eq!(r.people, fallback);
    }

    #[test]
    fn the_walk_starts_at_the_live_step_else_at_the_protocol_owner() {
        assert_eq!(
            start_station([None, Some("id-review")], Some("id-root")),
            Some("id-review")
        );
        assert_eq!(
            start_station([None, Some("")], Some("id-eng")),
            Some("id-eng")
        );
        assert_eq!(start_station(std::iter::empty(), None), None);
    }

    #[test]
    fn an_age_is_whole_seconds_and_an_unreadable_stamp_has_none() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-13T15:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(age_seconds("2026-12-13T14:00:00Z", now), Some(3600));
        assert_eq!(age_seconds("2026-12-13T16:00:00Z", now), Some(0));
        assert_eq!(age_seconds("yesterday", now), None);
    }
}
