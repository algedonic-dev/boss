//! Read the oldest candidates for one area's aged backlog sweep
//! (69461314, David's 2026-11-26 amendment). The batch is a measurement
//! input. The sweep's eventual writer must recheck the step and record
//! its own evidence through an authorized door.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use boss_jobs::block::{WAITING_ON, WAITING_UNTIL, deferred, hurried};
use boss_jobs::car::{ALSO_ANSWERS, BACKLOG_ITEM, BUILD_INTENT, PARTIAL_ITEM};
use chrono::{DateTime, Days, Utc};
use serde::Serialize;
use serde_json::Value;

const PAGE: u32 = 100;
const MAX_ROWS: usize = 5_000;
const MAX_CARS: usize = 1_000;
const LAST_SWEEP: &str = "aged_triage.at";
const ITEM_PATHS: [&str; 4] = ["area", WAITING_ON, WAITING_UNTIL, LAST_SWEEP];

#[derive(Debug, Serialize)]
struct Batch {
    area: String,
    observed_at: DateTime<Utc>,
    previous_sweep_cutoff: DateTime<Utc>,
    examined: usize,
    visible_area_total: usize,
    visible_area_exhausted: bool,
    candidates: Vec<Candidate>,
}

#[derive(Debug, Serialize)]
struct Candidate {
    id: String,
    step: String,
    step_id: String,
    opened_on: String,
    title: String,
}

fn page_rows(body: Option<Value>, offset: usize, paths: &[&str]) -> Result<(usize, Vec<Value>)> {
    let body = body.context("jobs list answered no JSON envelope")?;
    if body["pick"] != serde_json::json!(paths) {
        bail!("jobs list did not echo the requested metadata projection");
    }
    if body["offset"].as_u64() != Some(offset as u64) {
        bail!("jobs list did not echo offset {offset}");
    }
    let total = crate::train::list_total(&body)?;
    let rows = crate::train::rows(Some(body))?;
    if rows.is_empty() && offset < total {
        bail!("jobs list answered an empty page at {offset} of {total}");
    }
    if rows.len() > total.saturating_sub(offset) || offset > total {
        bail!("jobs list page at {offset} exceeds its reported total {total}");
    }
    Ok((total, rows))
}

fn required_string<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    row[key].as_str().with_context(|| format!("missing {key}"))
}

/// A deferral the pulls would honor. A priority nobody can read hurries
/// nothing, so the deferral stands.
fn is_deferred(row: &Value) -> bool {
    let hurried = boss_core::priority::on_wire(&row["priority"]).is_some_and(hurried);
    deferred("backlog-item", hurried, &row["picked"]).is_some()
}

fn candidate(
    row: &Value,
    id: &str,
    area: &str,
    cutoff: DateTime<Utc>,
    observed_at: DateTime<Utc>,
    carried: &HashSet<String>,
) -> Result<Option<Candidate>> {
    let metadata = row["picked"].as_object().context("no picked metadata")?;
    if row["kind"] != "backlog-item"
        || row["status"] != "open"
        || row["partition"] != "real"
        || metadata.get("area").and_then(Value::as_str) != Some(area)
    {
        bail!("jobs list returned a row outside the open real backlog area {area:?}");
    }
    // The ready step's holder covers nominations as well as claims.
    // A held car can also carry an item whose own step still says READY.
    // A block that ended leaves its edge as an empty string.
    if metadata
        .get(WAITING_ON)
        .is_some_and(|on| !on.is_null() && on.as_str().is_none_or(|on| !on.trim().is_empty()))
        || is_deferred(row)
        || carried.iter().any(|reference| id.starts_with(reference))
    {
        return Ok(None);
    }
    let steps = row["steps"]
        .as_array()
        .context("no steps on the listed packet")?;
    if steps.iter().any(|step| step["status"] == "active") {
        return Ok(None);
    }
    let mut ready = steps.iter().filter(|step| {
        matches!(step["spec_slug"].as_str(), Some("build" | "draft-design"))
            && step["status"] == "ready"
    });
    let Some(step) = ready.next() else {
        return Ok(None);
    };
    if ready.next().is_some() || step.get("assignee_id") != Some(&Value::Null) {
        return Ok(None);
    }
    if let Some(previous) = metadata.get(LAST_SWEEP) {
        let at = previous
            .as_str()
            .and_then(|stamp| stamp.parse::<DateTime<Utc>>().ok())
            .filter(|at| *at <= observed_at)
            .with_context(|| {
                format!("{LAST_SWEEP} must be a recorded time at or before the batch read")
            })?;
        if at > cutoff {
            return Ok(None);
        }
    }
    Ok(Some(Candidate {
        id: id.into(),
        step: required_string(step, "spec_slug")?.into(),
        step_id: required_string(step, "id")?.into(),
        opened_on: required_string(row, "opened_on")?.into(),
        title: required_string(row, "title")?.into(),
    }))
}

async fn scan<F, Fut>(
    area: &str,
    size: usize,
    skip_days: u16,
    observed_at: DateTime<Utc>,
    carried: &HashSet<String>,
    fetch: F,
) -> Result<Batch>
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = Result<Option<Value>>>,
{
    let cutoff = observed_at
        .checked_sub_days(Days::new(skip_days.into()))
        .context("sweep cutoff is outside the supported clock range")?;
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    let mut previous_total = None;
    loop {
        let offset = seen.len();
        let (total, rows) = page_rows(fetch(offset).await?, offset, &ITEM_PATHS)?;
        if rows.len() > PAGE as usize {
            bail!("backlog page at {offset} exceeds its requested bound {PAGE}");
        }
        if previous_total
            .replace(total)
            .is_some_and(|last| last != total)
        {
            bail!("visible backlog total changed while reading the batch");
        }
        if total == 0 {
            bail!(
                "no visible backlog rows in area {area:?}, verify the area and caller's read scope"
            );
        }
        for row in rows {
            if seen.len() == MAX_ROWS {
                bail!(
                    "read {MAX_ROWS} of {total} backlog rows before filling the aged triage batch"
                );
            }
            let id = uuid::Uuid::parse_str(required_string(&row, "id")?)
                .context("invalid backlog packet id")?;
            if !seen.insert(id) {
                bail!("jobs list repeated packet {id} during pagination");
            }
            if let Some(row) = candidate(&row, &id.to_string(), area, cutoff, observed_at, carried)
                .with_context(|| format!("aged triage candidate {id}"))?
            {
                candidates.push(row);
                if candidates.len() == size {
                    break;
                }
            }
        }
        if candidates.len() == size || seen.len() == total {
            return Ok(Batch {
                area: area.to_owned(),
                observed_at,
                previous_sweep_cutoff: cutoff,
                examined: seen.len(),
                visible_area_total: total,
                visible_area_exhausted: seen.len() == total,
                candidates,
            });
        }
        if seen.len() == MAX_ROWS {
            bail!("read {MAX_ROWS} of {total} backlog rows before filling the aged triage batch");
        }
    }
}

fn open_car_items(rows: &[Value], paths: &[&str]) -> Result<HashSet<String>> {
    let mut carried = HashSet::new();
    let mut cars = HashSet::new();
    for row in rows {
        if row["kind"] != "ship-a-change" || row["status"] != "open" || row["partition"] != "real" {
            bail!("car inventory returned a row outside the open real car scope");
        }
        let id = uuid::Uuid::parse_str(required_string(row, "id")?).context("invalid car id")?;
        if !cars.insert(id) {
            bail!("open car inventory repeated {id}");
        }
        let picked = row["picked"]
            .as_object()
            .context("no picked car metadata")?;
        let mut add_reference = |value: &Value| -> Result<()> {
            let reference = value
                .as_str()
                .context("car item reference is not a string")?;
            if reference.len() < 8 {
                bail!("car item reference is shorter than an allowed job prefix");
            }
            carried.insert(reference.to_ascii_lowercase());
            Ok(())
        };
        for key in paths {
            let Some(value) = picked.get(*key).filter(|value| !value.is_null()) else {
                continue;
            };
            if *key == ALSO_ANSWERS {
                for item in value
                    .as_array()
                    .context("also_answers is not an item list")?
                {
                    add_reference(item)?;
                }
            } else {
                add_reference(value)?;
            }
        }
    }
    Ok(carried)
}

pub(crate) async fn run(area: &str, batch: usize, skip_days: u16) -> Result<()> {
    if area.is_empty() || area.trim() != area || area.chars().any(char::is_control) {
        bail!("--area must be a nonempty recorded backlog area");
    }
    if !(1..=100).contains(&batch) {
        bail!("--batch must be in the range 1 to 100");
    }
    let observed_at = boss_clock_client::wall_now();
    let http = crate::sor_client::machine_client()?;
    let intent = format!("{BUILD_INTENT}.packet");
    let car_paths = [BACKLOG_ITEM, PARTIAL_ITEM, ALSO_ANSWERS, intent.as_str()];
    let car_query = format!(
        "/api/jobs?kind=ship-a-change&status=open&partition=real&limit={MAX_CARS}&pick={}",
        car_paths.join(",")
    );
    let (total, car_rows) = page_rows(
        crate::sor_client::api(&http, reqwest::Method::GET, &car_query, None).await?,
        0,
        &car_paths,
    )?;
    if car_rows.len() != total || total > MAX_CARS {
        bail!(
            "open car inventory is partial, read {} of {total} cars",
            car_rows.len()
        );
    }
    let carried = open_car_items(&car_rows, &car_paths)?;
    let item_query = crate::job::list_query(
        Some("backlog-item"),
        "open",
        PAGE,
        &[format!("area={area}")],
        &[],
    )?;
    let pick = ITEM_PATHS.join(",");
    let result = scan(area, batch, skip_days, observed_at, &carried, |offset| {
        let path = format!("{item_query}&partition=real&order=oldest&pick={pick}&offset={offset}");
        let http = &http;
        async move { crate::sor_client::api(http, reqwest::Method::GET, &path, None).await }
    })
    .await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    fn row(id: u64, slug: &str, status: &str, assignee: Value, last: Value) -> Value {
        let mut row = json!({
            "id": format!("00000000-0000-4000-8000-{id:012}"),
            "kind": "backlog-item",
            "status": "open",
            "partition": "real",
            "opened_on": "2026-09-01",
            "title": "An item from the backlog",
            "picked": {"area": "jobs"},
            "steps": [{
                "id": "91309c66-ab63-4e69-aec5-5f04e8033fb3",
                "spec_slug": slug, "status": status, "assignee_id": assignee,
            }],
        });
        if !last.is_null() {
            row["picked"]["aged_triage.at"] = last;
        }
        row
    }

    fn page(offset: usize, total: usize, data: Vec<Value>) -> Option<Value> {
        Some(json!({
            "offset": offset, "total": total, "data": data,
            "pick": ["area", "waiting_on", "waiting_until", "aged_triage.at"],
        }))
    }

    #[tokio::test]
    async fn aged_triage_reads_past_ineligible_rows_in_source_order() {
        let car_paths = [
            BACKLOG_ITEM,
            PARTIAL_ITEM,
            ALSO_ANSWERS,
            "build_intent.packet",
        ];
        let carried = open_car_items(
            &[json!({
                "id": "e3c75fc1-d32b-43fb-b886-5c216fe34f66",
                "kind": "ship-a-change", "status": "open", "partition": "real",
                "picked": {"also_answers": ["00000000-0000-4000-8000-000000000008"]},
            })],
            &car_paths,
        )
        .unwrap();
        let batch = scan(
            "jobs",
            2,
            30,
            at("2026-11-28T12:00:00Z"),
            &carried,
            |offset| {
                std::future::ready(Ok(match offset {
                    0 => page(
                        0,
                        9,
                        vec![
                            row(1, "triage", "ready", Value::Null, Value::Null),
                            row(2, "build", "active", json!("agent-other"), Value::Null),
                            row(3, "build", "ready", json!("emp-david"), Value::Null),
                            row(
                                4,
                                "build",
                                "ready",
                                Value::Null,
                                json!("2026-10-29T12:00:01Z"),
                            ),
                        ],
                    ),
                    4 => {
                        let mut waiting = row(5, "build", "ready", Value::Null, Value::Null);
                        waiting["picked"]["waiting_on"] = json!("a-dependency");
                        let mut later = row(9, "build", "ready", Value::Null, Value::Null);
                        later["picked"]["waiting_until"] = json!({
                            "until": "2027-01-05", "why": "a week of readings",
                            "decided_by": "a", "by": "a", "at": "2026-11-01T00:00:00Z",
                        });
                        page(
                            4,
                            9,
                            vec![
                                waiting,
                                later,
                                row(8, "build", "ready", Value::Null, Value::Null),
                                {
                                    // Its block ended, which leaves the edge empty.
                                    let mut row =
                                        row(6, "draft-design", "ready", Value::Null, Value::Null);
                                    row["picked"]["waiting_on"] = json!("");
                                    row
                                },
                                row(
                                    7,
                                    "build",
                                    "ready",
                                    Value::Null,
                                    json!("2026-10-29T12:00:00Z"),
                                ),
                            ],
                        )
                    }
                    _ => panic!("unexpected offset {offset}"),
                }))
            },
        )
        .await
        .unwrap();
        assert_eq!(batch.examined, 9);
        assert_eq!(batch.visible_area_total, 9);
        assert!(batch.visible_area_exhausted);
        assert_eq!(
            batch
                .candidates
                .iter()
                .map(|c| c.step.as_str())
                .collect::<Vec<_>>(),
            ["draft-design", "build"],
        );
        assert!(batch.candidates[0].id.ends_with("000000000006"));
        assert!(batch.candidates[1].id.ends_with("000000000007"));
    }

    #[tokio::test]
    async fn aged_triage_reports_when_a_filled_batch_leaves_rows_unread() {
        let batch = scan(
            "jobs",
            1,
            30,
            at("2026-11-28T12:00:00Z"),
            &HashSet::new(),
            |offset| {
                assert_eq!(offset, 0);
                std::future::ready(Ok(page(
                    0,
                    20,
                    vec![row(1, "build", "ready", Value::Null, Value::Null)],
                )))
            },
        )
        .await
        .unwrap();
        assert_eq!(batch.examined, 1);
        assert_eq!(batch.visible_area_total, 20);
        assert!(!batch.visible_area_exhausted);
    }

    #[tokio::test]
    async fn aged_triage_refuses_an_unqualified_or_incomplete_read() {
        let instant = at("2026-11-28T12:00:00Z");
        let mut no_projection = page(0, 0, vec![]).unwrap();
        no_projection.as_object_mut().unwrap().remove("pick");
        let error = scan("jobs", 2, 30, instant, &HashSet::new(), |_| {
            std::future::ready(Ok(Some(no_projection.clone())))
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("projection"));

        let error = scan("jobs", 2, 30, instant, &HashSet::new(), |offset| {
            std::future::ready(Ok(match offset {
                0 => page(
                    0,
                    2,
                    vec![row(1, "triage", "ready", Value::Null, Value::Null)],
                ),
                1 => page(1, 2, vec![]),
                _ => panic!("unexpected offset {offset}"),
            }))
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("empty page"));
    }

    #[tokio::test]
    async fn aged_triage_refuses_an_unreadable_sweep_time_and_repeated_packet() {
        let instant = at("2026-11-28T12:00:00Z");
        let error = scan("jobs", 2, 30, instant, &HashSet::new(), |_| {
            std::future::ready(Ok(page(
                0,
                1,
                vec![row(1, "build", "ready", Value::Null, json!("yesterday"))],
            )))
        })
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("aged_triage.at"));

        let error = scan("jobs", 2, 30, instant, &HashSet::new(), |offset| {
            std::future::ready(Ok(page(
                offset,
                2,
                vec![row(1, "build", "ready", Value::Null, Value::Null)],
            )))
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("repeated packet"));
    }

    #[test]
    fn aged_triage_defaults_follow_the_approved_batch_and_skip_window() {
        use clap::Parser as _;
        let cli =
            crate::Cli::try_parse_from(["boss", "job", "aged-triage", "--area", "jobs"]).unwrap();
        assert!(matches!(
            cli.command,
            crate::Commands::Job {
                action: crate::JobAction::AgedTriage { area, batch: 40, skip_days: 30 }
            } if area == "jobs"
        ));
    }
}
