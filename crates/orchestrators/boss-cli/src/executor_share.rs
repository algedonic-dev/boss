//! Weekly completion attribution for the five closed protocol kinds in
//! design 232036e3's baseline. Read-only, with explicit coverage for
//! completion records that lack a usable actor or timestamp.

use std::collections::BTreeMap;
use std::future::Future;

use anyhow::{Context, Result, ensure};
use boss_core::actor::{ActorId, ExecutorKind};
use boss_core::job::{JobStatus, StepStatus};
use chrono::{DateTime, Datelike, NaiveDate, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::Value;

const PROTOCOLS: [&str; 5] = [
    "ship-a-change",
    "pr-train",
    "gate-run",
    "backlog-item",
    "design-doc",
];

#[derive(Deserialize)]
struct Packet {
    kind: String,
    status: JobStatus,
    steps: Vec<Completion>,
}

#[derive(Deserialize)]
struct Completion {
    spec_slug: Option<String>,
    status: StepStatus,
    completed_at: Option<DateTime<Utc>>,
    completed_on: Option<NaiveDate>,
    completed_by: Option<ActorId>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Counts {
    automata: usize,
    agents: usize,
    people: usize,
    unknown_actor: usize,
    date_only: usize,
}

impl Counts {
    fn record(&mut self, actor: Option<&ActorId>) {
        match actor
            .filter(|actor| !actor.as_slug().trim().is_empty())
            .map(ActorId::executor_kind)
        {
            Some(ExecutorKind::Automaton) => self.automata += 1,
            Some(ExecutorKind::Robot) => self.agents += 1,
            Some(ExecutorKind::Human) => self.people += 1,
            None => self.unknown_actor += 1,
        }
    }

    fn known(&self) -> usize {
        self.automata + self.agents + self.people
    }

    fn share(&self, count: usize) -> String {
        if self.known() == 0 {
            "n/a".into()
        } else {
            format!("{:.1}%", 100.0 * count as f64 / self.known() as f64)
        }
    }
}

struct Week {
    since: NaiveDate,
    before: NaiveDate,
    count: Counts,
    steps: BTreeMap<(String, String), Counts>,
}

impl Week {
    fn ending(before: NaiveDate) -> Self {
        Self {
            since: before - TimeDelta::weeks(1),
            before,
            count: Counts::default(),
            steps: BTreeMap::new(),
        }
    }

    fn holds(&self, day: NaiveDate) -> bool {
        self.since <= day && day < self.before
    }
}

struct Report {
    weeks: [Week; 2],
    undated: usize,
}

impl Report {
    fn new(today: NaiveDate) -> Self {
        let monday = today - TimeDelta::days(i64::from(today.weekday().num_days_from_monday()));
        Self {
            weeks: [
                Week::ending(monday - TimeDelta::weeks(1)),
                Week::ending(monday),
            ],
            undated: 0,
        }
    }

    fn record(&mut self, packet: Packet) {
        for step in packet
            .steps
            .iter()
            .filter(|step| step.status == StepStatus::Completed)
        {
            let day = step
                .completed_at
                .map(|at| at.date_naive())
                .or(step.completed_on);
            let Some(day) = day else {
                self.undated += 1;
                continue;
            };
            let Some(week) = self.weeks.iter_mut().find(|week| week.holds(day)) else {
                continue;
            };
            let counts = week
                .steps
                .entry((
                    packet.kind.clone(),
                    step.spec_slug.as_deref().unwrap_or("<no spec slug>").into(),
                ))
                .or_default();
            if step.completed_at.is_some() {
                week.count.record(step.completed_by.as_ref());
                counts.record(step.completed_by.as_ref());
            } else {
                week.count.date_only += 1;
                counts.date_only += 1;
            }
        }
    }

    fn lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!(
                "Closed packets visible to this caller: {}",
                PROTOCOLS.join(", ")
            ),
            "Population: packets with a timestamped completion since the first week opened.".into(),
            "Date-only completions on returned packets are shown separately.".into(),
        ];
        for week in &self.weeks {
            let count = &week.count;
            lines.push(format!(
                "\n{} to {} UTC (end exclusive) — automaton share {} of {} known steps; {} unknown actor, {} date only",
                week.since,
                week.before,
                count.share(count.automata),
                count.known(),
                count.unknown_actor,
                count.date_only,
            ));
            for ((kind, slug), count) in &week.steps {
                lines.push(format!(
                    "  {kind}/{slug}: automata {} ({}), agents {} ({}), people {} ({}), unknown actor {}, date only {}",
                    count.automata, count.share(count.automata),
                    count.agents, count.share(count.agents),
                    count.people, count.share(count.people), count.unknown_actor, count.date_only,
                ));
            }
        }
        lines.push(format!(
            "Undated completed steps on returned packets, outside both denominators: {}",
            self.undated
        ));
        lines
    }
}

async fn observe<F, Fut>(today: NaiveDate, get: F) -> Result<Report>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Option<Value>>>,
{
    let mut report = Report::new(today);
    let since = report.weeks[0].since;
    for kind in PROTOCOLS {
        // The strict inventory reader checks each page length against
        // the stable total, rejects duplicate ids, and bounds bytes.
        let rows = crate::train::list_original_attempts(|offset| {
            get(format!(
                "/api/jobs?kind={kind}&status=closed&step_completed_since={since}T00:00:00Z&order=oldest&full=false&pick=opened_at&limit={}&offset={offset}",
                crate::train::PAGE_LIMIT
            ))
        })
        .await
        .with_context(|| format!("reading the full {kind} completion cohort"))?;
        for row in rows {
            let packet: Packet = serde_json::from_value(row)
                .with_context(|| format!("reading completion evidence on {kind}"))?;
            ensure!(
                packet.kind == kind && packet.status == JobStatus::Closed,
                "the listing returned a packet outside the {kind} cohort"
            );
            report.record(packet);
        }
    }
    Ok(report)
}

pub(crate) async fn run(now: DateTime<Utc>) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let report = observe(now.date_naive(), |path| {
        let http = http.clone();
        async move { crate::sor_client::api(&http, reqwest::Method::GET, &path, None).await }
    })
    .await?;
    for line in report.lines() {
        println!("{line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn today() -> NaiveDate {
        "2026-12-08".parse().unwrap()
    }

    #[test]
    fn whole_utc_weeks_keep_unknown_and_legacy_evidence_visible() {
        let row = json!({
            "kind": "gate-run",
            "status": "closed",
            "steps": [
                {"spec_slug":"launched","status":"completed","completed_at":"2026-11-23T00:00:00Z","completed_by":"rule:launch"},
                {"spec_slug":"launched","status":"completed","completed_at":"2026-11-29T23:59:59Z","completed_by":"claude@algedonic.dev"},
                {"spec_slug":"launched","status":"completed","completed_at":"2026-11-30T00:00:00Z","completed_by":"emp-operator"},
                {"spec_slug":"launched","status":"completed","completed_at":"2026-12-01T00:00:00Z","completed_by":null},
                {"spec_slug":"launched","status":"completed","completed_on":"2026-12-01","completed_by":"automation:gate"},
                {"spec_slug":"launched","status":"completed","completed_by":"automation:gate"},
                {"spec_slug":"launched","status":"completed","completed_at":"2026-12-07T00:00:00Z","completed_by":"agent-builder"},
                {"spec_slug":"launched","status":"skipped","completed_at":"2026-12-06T00:00:00Z","completed_by":"agent-builder"}
            ]
        });
        let mut report = Report::new(today());
        report.record(serde_json::from_value(row).unwrap());
        assert_eq!(
            report.weeks[0].count,
            Counts {
                automata: 1,
                agents: 1,
                ..Counts::default()
            }
        );
        assert_eq!(
            report.weeks[1].count,
            Counts {
                people: 1,
                unknown_actor: 1,
                date_only: 1,
                ..Counts::default()
            }
        );
        let key = ("gate-run".into(), "launched".into());
        assert_eq!(report.weeks[1].steps[&key], report.weeks[1].count);
        assert_eq!(report.undated, 1);
        assert!(
            report
                .lines()
                .iter()
                .any(|line| line.contains("50.0% of 2 known steps"))
        );
    }

    #[test]
    fn gate_launch_frontier_fixture_uses_the_two_counts_in_the_baseline() {
        // automation_baseline_20261130 names two counts on its
        // gate-run/launched frontier row: 144 automaton and 203 agent.
        let counts = Counts {
            automata: 144,
            agents: 203,
            ..Counts::default()
        };
        assert_eq!(counts.known(), 347);
        assert_eq!(counts.share(counts.automata), "41.5%");
        let unknown = Counts {
            unknown_actor: 1,
            ..Counts::default()
        };
        assert_eq!(unknown.share(unknown.automata), "n/a");
    }

    #[tokio::test]
    async fn the_report_refuses_a_truncated_closed_completion_cohort() {
        let error = observe(today(), |path| async move {
            assert!(path.contains(
                "kind=ship-a-change&status=closed&step_completed_since=2026-11-23T00:00:00Z"
            ));
            Ok(Some(json!({"total": 1, "data": []})))
        })
        .await
        .err()
        .expect("a missing row must fail the whole read");
        assert!(format!("{error:#}").contains("truncated"));
    }
}
