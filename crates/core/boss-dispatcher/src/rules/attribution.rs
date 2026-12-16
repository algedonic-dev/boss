//! Which station's dispatcher a rule's firing is attributed to — car 2
//! of design 3d91184f (backlog 096a4354, piece 2 of 6ecb5480).
//!
//! The dispatcher is three rows of one binary, each standing in a
//! different station (station-tree.md section 6): `automation:dispatcher`
//! at the root, `automation:dispatcher-engineering` and
//! `automation:dispatcher-operations` in their departments. A rule names
//! the standing station it runs for (D1, car 1), and its firing is
//! attributed to the dispatcher row standing there, else at the nearest
//! station above it that has one, the root's last (D2) — so a station's
//! machines can be counted by what they did.
//!
//! ATTRIBUTION, NOT AUTHORITY (D3, decided by David 2026-12-08). One
//! process holds one credential, and letting it choose per write which
//! of three ids to sign as is the self-assertion design abf9eeae
//! removed. So nothing here reaches a header: every write a rule fires
//! still signs `rule:<name>` ([`super::actor::dispatcher_actor_header`]),
//! answered through the root row's `automation:rule:` family, and the
//! id resolved here is recorded only as [`EXECUTED_BY_KEY`] on the
//! dispatcher's own firing record (`super::firings`).

use boss_jobs::agents::automations::AutomationActor;
use boss_jobs::station_tree::nearest_host;
use boss_jobs::stations::StationSpec;

/// The key a firing record names its station's dispatcher row under —
/// the provenance key `super::handler` documents as `executed_by`,
/// underscored like the other keys the dispatcher stamps (`_simulated`,
/// `_at`). ONE COPY, the firing record's reader's
/// (`boss_jobs::dispatcher_firings`), which serves it back as
/// `executed_by` on the rules list (backlog 096a4354): this crate
/// depends on that one, so the stamp re-exports the key it is read by.
pub use boss_jobs::dispatcher_firings::EXECUTED_BY_KEY;

/// The root dispatcher row: the one whose `signs_for` family every
/// rule's write is answered through, and the dispatcher row of the root
/// station.
pub const ROOT_DISPATCHER_ROW: &str = "automation:dispatcher";

/// Whether `id` is one of the dispatcher's rows: the root's, or a
/// station's `automation:dispatcher-<station>`. No other automation is a
/// rule's machine, wherever it stands.
pub fn is_dispatcher_row(id: &str) -> bool {
    id == ROOT_DISPATCHER_ROW
        || id
            .strip_prefix(ROOT_DISPATCHER_ROW)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|station| !station.is_empty())
}

/// The dispatcher row a rule standing at `station` is attributed to, or
/// the reason the walk could not say ([`nearest_host`]): an unread tree
/// or an empty row list is refused, never answered with the root.
pub fn executed_by(
    station: Option<&str>,
    stations: &[StationSpec],
    automations: &[AutomationActor],
) -> Result<String, String> {
    nearest_host(
        station,
        stations,
        automations
            .iter()
            .filter(|a| is_dispatcher_row(&a.id))
            .map(|a| (a.id.as_str(), a.station.as_deref())),
    )
    .map(str::to_string)
}

/// `detail` with `executed_by` stamped under [`EXECUTED_BY_KEY`], or
/// unchanged when there is none — a firing whose rule was not attributed
/// keeps the record's earlier shape rather than naming a machine.
pub fn stamped(mut detail: serde_json::Value, executed_by: Option<&str>) -> serde_json::Value {
    if let (Some(row), Some(map)) = (executed_by, detail.as_object_mut()) {
        map.insert(EXECUTED_BY_KEY.to_string(), row.into());
    }
    detail
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_dispatcher_family_is_a_dispatcher_row() {
        assert!(is_dispatcher_row("automation:dispatcher"));
        assert!(is_dispatcher_row("automation:dispatcher-engineering"));
        assert!(!is_dispatcher_row("automation:dispatcher-"));
        assert!(!is_dispatcher_row("automation:dispatchers"));
        assert!(!is_dispatcher_row("automation:rule:dispatcher"));
        assert!(!is_dispatcher_row("automation:conductor"));
    }

    #[test]
    fn a_stamp_is_added_only_when_there_is_a_row() {
        let base = serde_json::json!({ "event_id": "e1" });
        assert_eq!(stamped(base.clone(), None), base);
        assert_eq!(
            stamped(base, Some("automation:dispatcher"))[EXECUTED_BY_KEY],
            "automation:dispatcher"
        );
    }
}
