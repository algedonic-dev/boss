//! WHO HAS LOOKED INTO AN ALARM, AND BY WHEN (feedback 67ad35e5, design
//! 1ef7c771). A plan is an OPEN packet — inbound work, a car, a gate-run or
//! a train (a7f94c8e) — that names the station it answers for in
//! [`ALARM_REGION`], beside the `owner`, `plan_of_action` and `eta_utc` the
//! job page already draws. There is no table: the packet holds the plan and
//! this joins it to the card.
//!
//! LAST, IN THE HANDLER, not inside [`super::regions`]. The moves record
//! can trouble a clear region and the sensors card is replaced after that
//! pass, so a join made there would miss both.
//!
//! A plan never changes a state. An alarm somebody promised to fix is
//! still an alarm.

use super::*;

/// The packet key that names the station a plan answers for.
pub const ALARM_REGION: &str = "alarm_region";

/// What the open packets promise about one alarmed region.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlarmPlan {
    /// How many open packets name this region. Zero is an answer: the
    /// kinds the handler reads were read, and none carries a plan. It is
    /// not that nobody looked: a plan can stand on another kind.
    pub plans: usize,
    /// The packet with the earliest readable ETA, or the first one where
    /// no ETA can be read. Absent when `plans` is zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The ETA exactly as the packet spells it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_utc: Option<String>,
    /// Whether `eta_utc` reads as an instant. A promise that cannot be
    /// read is shown as unreadable, never dropped.
    #[serde(default)]
    pub eta_ok: bool,
}

/// A plan whose [`ALARM_REGION`] is no station's key: it answers for
/// nothing, so it is said rather than dropped (a7f94c8e).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnplacedPlan {
    pub packet: String,
    pub alarm_region: String,
}

/// The open packets naming a station the map does not have.
pub(crate) fn unplaced_plans(map: &Regions, rows: &[Job]) -> Vec<UnplacedPlan> {
    rows.iter()
        .filter(|j| j.status == JobStatus::Open)
        .map(|j| (j, md_str(&j.metadata, ALARM_REGION).trim()))
        .filter(|(_, named)| !named.is_empty() && map.regions.iter().all(|r| r.name != *named))
        .map(|(j, named)| UnplacedPlan {
            packet: j.id.to_string(),
            alarm_region: named.to_string(),
        })
        .collect()
}

/// The ETA as an instant. Seats write times without seconds
/// (`2026-09-19T14:00Z`), which RFC 3339 refuses, so the seconds are
/// supplied where only they are missing (a7f94c8e).
fn eta_instant(j: &Job) -> Option<Instant> {
    meta_instant(&j.metadata, "eta_utc").or_else(|| {
        let said = md_str(&j.metadata, "eta_utc").trim();
        let whole = format!("{}:00{}", said.get(..16)?, said.get(16..)?);
        chrono::DateTime::parse_from_rfc3339(&whole)
            .ok()
            .map(|t| t.with_timezone(&chrono::Utc))
    })
}

/// Hang each alarmed region's plan on it. `None` for the rows is
/// a read that failed: every plan stays absent, which a reader says as
/// "unread" and never as a zero.
pub(crate) fn with_plans(mut map: Regions, rows: Option<&[Job]>) -> Regions {
    if let Some(rows) = rows {
        for r in &mut map.regions {
            if matches!(r.state, RegionState::Attention | RegionState::Troubled) {
                r.plan = Some(plan_for(&r.name, rows));
            }
        }
    }
    map
}

fn plan_for(region: &str, rows: &[Job]) -> AlarmPlan {
    let naming: Vec<&Job> = rows
        .iter()
        .filter(|j| {
            j.status == JobStatus::Open && md_str(&j.metadata, ALARM_REGION).trim() == region
        })
        .collect();
    let eta = eta_instant;
    // `None` sorts first, so an unreadable ETA is ranked behind every
    // readable one by the flag; the id makes a tie answer the same twice.
    let first = naming
        .iter()
        .min_by_key(|j| (eta(j).is_none(), eta(j), j.id.to_string()));
    let said = |key: &str| {
        first
            .map(|j| md_str(&j.metadata, key).trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    AlarmPlan {
        plans: naming.len(),
        packet: first.map(|j| j.id.to_string()),
        owner: said("owner"),
        eta_utc: said("eta_utc"),
        eta_ok: first.is_some_and(|j| eta(j).is_some()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regions::fixtures::*;

    fn plan(region: &str, owner: &str, eta: &str, status: JobStatus) -> Job {
        job(
            "backlog-item",
            "an alarm",
            status,
            json!({ "alarm_region": region, "owner": owner, "eta_utc": eta }),
        )
    }

    fn read(map: Regions, rows: Option<&[(Job, Vec<Step>)]>) -> Regions {
        let jobs: Option<Vec<Job>> = rows.map(|r| r.iter().map(|(j, _)| j.clone()).collect());
        with_plans(map, jobs.as_deref())
    }

    /// The gates and the dock alarmed, every other region clear.
    fn alarmed() -> Regions {
        let status = empty_status();
        let mut map = regions(&inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[])));
        for r in &mut map.regions {
            r.state = match r.name.as_str() {
                "gates" => RegionState::Troubled,
                "dock" => RegionState::Attention,
                "shop-floor" => RegionState::Full,
                _ => RegionState::Clear,
            };
        }
        map
    }

    #[test]
    fn an_open_packet_naming_an_alarmed_station_is_its_plan() {
        let p = plan(
            "gates",
            "agent-claude",
            "2026-09-19T14:00:00Z",
            JobStatus::Open,
        );
        let id = p.id.to_string();
        let out = read(alarmed(), Some(&untaken(vec![p])));
        assert_eq!(
            by_name(&out, "gates").plan,
            Some(AlarmPlan {
                plans: 1,
                packet: Some(id),
                owner: Some("agent-claude".into()),
                eta_utc: Some("2026-09-19T14:00:00Z".into()),
                eta_ok: true,
            })
        );
        assert_eq!(by_name(&out, "gates").state, RegionState::Troubled);
        // Attention follows the same rule, and no packet names it.
        let dock = by_name(&out, "dock").plan.as_ref().unwrap();
        assert_eq!((dock.plans, &dock.packet), (0, &None));
    }

    #[test]
    fn a_clear_or_full_station_carries_no_plan_and_a_closed_packet_is_none() {
        let rows = untaken(vec![
            plan("arrivals", "a", "2026-09-19T14:00:00Z", JobStatus::Open),
            plan("shop-floor", "a", "2026-09-19T14:00:00Z", JobStatus::Open),
            plan("gates", "a", "2026-09-19T14:00:00Z", JobStatus::Closed),
        ]);
        let out = read(alarmed(), Some(&rows));
        assert_eq!(by_name(&out, "arrivals").plan, None);
        assert_eq!(by_name(&out, "shop-floor").plan, None);
        assert_eq!(by_name(&out, "gates").plan.as_ref().unwrap().plans, 0);
    }

    #[test]
    fn the_earliest_readable_eta_shows_and_the_rest_are_counted() {
        let rows = untaken(vec![
            plan("gates", "late", "2026-09-20T14:00:00Z", JobStatus::Open),
            plan("gates", "unreadable", "tomorrow", JobStatus::Open),
            // Earlier than `late` as an instant, later as text.
            plan(
                "gates",
                "early",
                "2026-09-20T15:00:00+02:00",
                JobStatus::Open,
            ),
        ]);
        let out = read(alarmed(), Some(&rows));
        let p = by_name(&out, "gates").plan.as_ref().unwrap();
        assert_eq!(
            (p.plans, p.owner.as_deref(), p.eta_ok),
            (3, Some("early"), true)
        );
    }

    #[test]
    fn an_eta_that_does_not_parse_is_carried_as_unreadable() {
        let rows = untaken(vec![plan("gates", "", "tomorrow", JobStatus::Open)]);
        let out = read(alarmed(), Some(&rows));
        let p = by_name(&out, "gates").plan.as_ref().unwrap();
        assert_eq!((p.eta_utc.as_deref(), p.eta_ok), (Some("tomorrow"), false));
        assert_eq!(p.owner, None);
    }

    #[test]
    fn an_eta_without_seconds_is_read_and_ranked() {
        let rows = untaken(vec![
            plan("gates", "late", "2026-09-20T14:00:00Z", JobStatus::Open),
            plan("gates", "early", "2026-09-19T14:00Z", JobStatus::Open),
        ]);
        let out = read(alarmed(), Some(&rows));
        let p = by_name(&out, "gates").plan.as_ref().unwrap();
        assert_eq!((p.owner.as_deref(), p.eta_ok), (Some("early"), true));
        assert_eq!(p.eta_utc.as_deref(), Some("2026-09-19T14:00Z"));
    }

    #[test]
    fn a_plan_naming_no_station_is_said_and_a_placed_or_closed_one_is_not() {
        let rows = [
            plan("station waits", "a", "", JobStatus::Open),
            plan("gates", "a", "", JobStatus::Open),
            plan("nowhere", "a", "", JobStatus::Closed),
            plan("", "a", "", JobStatus::Open),
        ];
        let said = unplaced_plans(&alarmed(), &rows);
        assert_eq!(
            said,
            [UnplacedPlan {
                packet: rows[0].id.to_string(),
                alarm_region: "station waits".into(),
            }]
        );
    }

    #[test]
    fn an_unread_intake_leaves_every_plan_absent_rather_than_zero() {
        let out = read(alarmed(), None);
        assert!(out.regions.iter().all(|r| r.plan.is_none()));
        let v = serde_json::to_value(by_name(&out, "gates")).unwrap();
        assert!(v.get("plan").is_none(), "{v}");
    }
}
