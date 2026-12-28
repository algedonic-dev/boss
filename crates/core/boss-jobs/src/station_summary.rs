//! What a station's floor draws of its queue, in place of the whole queue
//! (backlog c66a9009). The floor draws each part's first few members, the
//! claims being worked there, and the rest as a pile in four age bands;
//! reading the queue for that took every member with its metadata, 7.1 MB
//! for the build station's 1366 packets on 2026-12-01.
//!
//! EVERY MEMBER IS STILL NAMED, by id and under its age: a floor says a
//! packet left only if it knew the packet was there, and counts a packet
//! drawn elsewhere on it out of the pile. That is 40 bytes a member, and
//! the rows that carry more are bounded.
//!
//! Pure: the queue, its members' steps and the clock are handed in. The
//! age bands are decided here and nowhere else.

use std::collections::BTreeMap;

use boss_core::job::{Job, Priority, Step, StepStatus};
use chrono::{DateTime, Duration, NaiveTime, Utc};
use serde::Serialize;

use crate::station_queue::StationQueue;

/// How many of the first members a read that names no `head` is given.
pub const HEAD_DEFAULT: usize = 4;
/// The most first members one read may ask for.
pub const HEAD_LIMIT: usize = 100;
/// The most members being worked that a read lists past its head.
pub const WORKING_LIMIT: usize = 100;

/// The age bands (David, 2026-11-19, on the floor's canvas). A member's age
/// is its packet's, from when it opened.
const BANDS: [&str; 4] = ["under a day", "1 to 7 days", "8 to 30 days", "over 30 days"];

fn band_of(age: Duration) -> usize {
    if age < Duration::days(1) {
        0
    } else if age < Duration::days(8) {
        1
    } else if age <= Duration::days(30) {
        2
    } else {
        3
    }
}

/// `GET /api/stations/{name}/queue/summary`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueueSummary {
    pub station: String,
    pub as_of: DateTime<Utc>,
    pub total: usize,
    /// The newest recorded move of any member; null for an empty queue.
    pub moved_at: Option<DateTime<Utc>>,
    /// In the station's own order: the first `head` members that nobody is
    /// working, and every member somebody is (up to [`WORKING_LIMIT`]),
    /// wherever it stands. So the first `head` that a floor does not draw
    /// in a working slot are always here.
    pub rows: Vec<SummaryRow>,
    /// The count per priority, each named as prose spells it: a legacy
    /// const's word, any other priority its number.
    pub by_priority: BTreeMap<String, usize>,
    /// Every member, in its age band, youngest band first.
    pub age_bands: Vec<AgeBand>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SummaryRow {
    pub id: String,
    pub title: String,
    /// The packet's priority, served as every job read serves it. It was
    /// the serialised value read as a string, so a number served as ""
    /// (backlog 9ca42fe5, 2026-12-12).
    pub priority: Priority,
    pub opened_at: DateTime<Utc>,
    /// The packet's last recorded move: its newest step completion, else
    /// its opening.
    pub moved_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgeBand {
    pub label: &'static str,
    pub count: usize,
    pub ids: Vec<String>,
}

/// `steps` is each member's, keyed by job id; a station that reads no
/// steps hands none, and then no member is known to be worked.
pub fn summarize(
    queue: &StationQueue,
    steps: &BTreeMap<String, Vec<Step>>,
    head: usize,
    now: DateTime<Utc>,
) -> QueueSummary {
    let mut out = QueueSummary {
        station: queue.station.clone(),
        as_of: now,
        total: queue.total,
        moved_at: None,
        rows: Vec::new(),
        by_priority: BTreeMap::new(),
        age_bands: BANDS
            .iter()
            .map(|label| AgeBand {
                label,
                count: 0,
                ids: Vec::new(),
            })
            .collect(),
    };
    let (mut waiting, mut working) = (0, 0);
    for job in &queue.data {
        let id = job.id.to_string();
        let own = steps.get(&id).map(Vec::as_slice).unwrap_or_default();
        let row = row_of(job, id, own);
        out.moved_at = out.moved_at.max(Some(row.moved_at));
        *out.by_priority.entry(row.priority.to_string()).or_default() += 1;
        if let Some(band) = out.age_bands.get_mut(band_of(now - row.opened_at)) {
            band.count += 1;
            band.ids.push(row.id.clone());
        }
        let (listed, limit) = if own.iter().any(|s| s.status == StepStatus::Active) {
            (&mut working, WORKING_LIMIT)
        } else {
            (&mut waiting, head)
        };
        if *listed < limit {
            *listed += 1;
            out.rows.push(row);
        }
    }
    out
}

/// The queue's first `head` members in its own order, worked or not, for a
/// read that answers every station at once.
pub fn first_rows(
    queue: &StationQueue,
    steps: &BTreeMap<String, Vec<Step>>,
    head: usize,
) -> Vec<SummaryRow> {
    queue
        .data
        .iter()
        .take(head)
        .map(|job| {
            let id = job.id.to_string();
            let own = steps.get(&id).map(Vec::as_slice).unwrap_or_default();
            row_of(job, id, own)
        })
        .collect()
}

fn row_of(job: &Job, id: String, steps: &[Step]) -> SummaryRow {
    let opened_at = job
        .opened_at
        .unwrap_or_else(|| job.opened_on.and_time(NaiveTime::MIN).and_utc());
    SummaryRow {
        id,
        title: job.title.clone(),
        priority: job.priority,
        opened_at,
        moved_at: steps
            .iter()
            .filter_map(|s| s.completed_at)
            .fold(opened_at, DateTime::max),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::station_queue::StationPredicate;
    use crate::stations::{StationKind, StationSpec};
    use boss_core::job::{JobStatus, Subject};
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap()
    }

    fn opened(hours_ago: i64) -> Job {
        let at = now() - Duration::hours(hours_ago);
        let subject = Subject::new("custom", "x");
        let mut job = Job::new(
            "car",
            subject,
            "t",
            "emp-1",
            Priority::Standard,
            at.date_naive(),
        );
        job.opened_at = Some(at);
        job.status = JobStatus::Open;
        job
    }

    fn step(job: &Job, status: StepStatus, completed_hours_ago: Option<i64>) -> Step {
        let mut step = Step::new(job.id, "task", "t", 1);
        step.status = status;
        step.completed_at = completed_hours_ago.map(|h| now() - Duration::hours(h));
        step
    }

    fn read(jobs: &[Job], steps: &BTreeMap<String, Vec<Step>>, head: usize) -> QueueSummary {
        let spec = StationSpec::draft(
            "press",
            "Press",
            StationKind::Group,
            StationPredicate::default(),
            now(),
        );
        let packets = jobs.iter().map(|j| (j.clone(), Vec::new())).collect();
        let mut queue = crate::station_queue::evaluate_station(&spec, packets, now().date_naive());
        assert_eq!(queue.total, jobs.len());
        // The order is the queue's; these tests hand it in.
        queue.data = jobs.to_vec();
        summarize(&queue, steps, head, now())
    }

    fn ids(jobs: &[&Job]) -> Vec<String> {
        jobs.iter().map(|j| j.id.to_string()).collect()
    }

    #[test]
    fn every_member_stands_in_one_age_band_at_each_edge() {
        let day = 24;
        let jobs: Vec<Job> = [
            0,
            day - 1,
            day,
            8 * day - 1,
            8 * day,
            30 * day,
            30 * day + 1,
        ]
        .into_iter()
        .map(opened)
        .collect();
        let read = read(&jobs, &BTreeMap::new(), 0);
        assert_eq!(read.total, 7);
        assert!(read.rows.is_empty());
        let bands: Vec<(&str, usize)> = read.age_bands.iter().map(|b| (b.label, b.count)).collect();
        assert_eq!(
            bands,
            [
                ("under a day", 2),
                ("1 to 7 days", 2),
                ("8 to 30 days", 2),
                ("over 30 days", 1)
            ]
        );
        assert_eq!(read.age_bands[1].ids, ids(&[&jobs[2], &jobs[3]]));
        // A packet with no instant is aged from the day it opened.
        let mut dated = opened(0);
        dated.opened_at = None;
        let read = self::read(&[dated], &BTreeMap::new(), 1);
        assert_eq!(
            read.rows[0].opened_at,
            Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap()
        );
    }

    #[test]
    fn the_head_skips_the_worked_and_every_worked_member_is_listed_in_its_place() {
        let jobs: Vec<Job> = (0..5).map(opened).collect();
        let steps = [&jobs[0], &jobs[4]]
            .map(|j| (j.id.to_string(), vec![step(j, StepStatus::Active, None)]))
            .into();
        let read = read(&jobs, &steps, 2);
        let listed: Vec<String> = read.rows.iter().map(|r| r.id.clone()).collect();
        assert_eq!(listed, ids(&[&jobs[0], &jobs[1], &jobs[2], &jobs[4]]));
    }

    #[test]
    fn the_rows_are_bounded_however_many_are_worked() {
        let jobs: Vec<Job> = (0..250).map(|_| opened(1)).collect();
        let steps = jobs
            .iter()
            .map(|j| (j.id.to_string(), vec![step(j, StepStatus::Active, None)]))
            .collect();
        let read = read(&jobs, &steps, HEAD_LIMIT);
        assert_eq!(read.rows.len(), WORKING_LIMIT);
        assert_eq!(read.age_bands[0].count, 250);
    }

    #[test]
    fn a_member_last_moved_at_its_newest_completion_else_its_opening() {
        let jobs = [opened(40), opened(30)];
        let steps = [(
            jobs[0].id.to_string(),
            vec![
                step(&jobs[0], StepStatus::Completed, Some(20)),
                step(&jobs[0], StepStatus::Completed, Some(25)),
            ],
        )]
        .into();
        let read = read(&jobs, &steps, 2);
        assert_eq!(read.rows[0].moved_at, now() - Duration::hours(20));
        assert_eq!(read.rows[1].moved_at, now() - Duration::hours(30));
        assert_eq!(read.moved_at, Some(now() - Duration::hours(20)));
        assert_eq!(self::read(&[], &BTreeMap::new(), 2).moved_at, None);
    }

    /// The priority a row serves is the packet's own, a number between
    /// the legacy words included, and the count names each as prose
    /// spells it (backlog 9ca42fe5, design 67f17da0 D1). A 650 was
    /// served as `""` and counted under `""`.
    #[test]
    fn a_row_serves_the_packets_priority_whether_a_word_or_a_number() {
        let high = Priority::try_from(650).unwrap();
        let jobs = [Priority::Urgent, high, high, Priority::Standard].map(|priority| Job {
            priority,
            ..opened(1)
        });
        let wire = serde_json::to_value(read(&jobs, &BTreeMap::new(), 4)).unwrap();
        let served: Vec<Option<Priority>> = wire["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| boss_core::priority::on_wire(&r["priority"]))
            .collect();
        assert_eq!(served, jobs.each_ref().map(|j| Some(j.priority)), "{wire}");
        let counts = &wire["by_priority"];
        assert_eq!(counts.as_object().unwrap().len(), 3, "{wire}");
        assert_eq!(counts["650"], 2);
        for p in [Priority::Urgent, Priority::Standard] {
            assert_eq!(counts[p.to_string()], 1, "{p}");
        }
    }

    #[test]
    fn a_row_carries_no_metadata() {
        let mut job = opened(1);
        job.metadata = serde_json::json!({"evidence": "x".repeat(10_000)});
        let wire = serde_json::to_string(&read(&[job], &BTreeMap::new(), 1)).unwrap();
        assert!(wire.len() < 1_000, "{wire}");
    }
}
