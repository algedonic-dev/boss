//! `boss channels --stages` — where a window's delivery time went: gate
//! check seconds, car and train stage timings, and which tests failed.
//!
//! WHY. Every weekly protocol retro re-derived these figures with fresh,
//! untested scripts over paged jobs reads: 11 in the W39 and W40 analyze
//! runs, 5 in W41, 4 in W42, where three hand-typed figures were wrong
//! and two scripts failed on their first run (backlog dd4d5f51). The
//! terminal report has no end date and no split by stage or check. This
//! is that reading once, over the packets the window opened, with the
//! terminal report's own count beside it as the control.
//!
//! THE COHORT is every gate-run, car and train whose `opened_on` is in
//! the window, both days included — the terminal report's own rule, so
//! its `since` difference must equal what was read. A read that fell
//! short (a denied scope, a page that moved) cannot look like a quiet
//! week: the verb prints the disagreement and exits nonzero.
//!
//! The failing-test tally over the same receipts is [`crate::gate_tally`].
//! Read-only: every request here is a GET.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

/// The window when none is named: the last seven whole days.
const WINDOW_DAYS: i64 = 7;
/// Checks listed by name; the rest are counted with their seconds.
const CHECKS_LISTED: usize = 20;
/// Checks whose median is also split by day.
const CHECKS_BY_DAY: usize = 5;

/// Which branch a gate judged. A train's red is the assembled tree's and
/// main's is the landed one, so neither is counted as a car's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Lane {
    Car,
    Train,
    Main,
}

impl Lane {
    pub(crate) const ALL: [Lane; 3] = [Lane::Car, Lane::Train, Lane::Main];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Lane::Car => "car",
            Lane::Train => "train",
            Lane::Main => "main",
        }
    }
}

/// The inclusive days a reading covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) since: NaiveDate,
    pub(crate) until: NaiveDate,
}

impl Window {
    fn of(since: Option<NaiveDate>, until: Option<NaiveDate>, today: NaiveDate) -> Result<Window> {
        // Today is partial, and packets open while it is read; the
        // default stops at the last whole day.
        let until = until.unwrap_or(today - chrono::Duration::days(1));
        let since = since.unwrap_or(until - chrono::Duration::days(WINDOW_DAYS - 1));
        if since > until {
            bail!("--since {since} is after --until {until}: an empty window reads nothing");
        }
        Ok(Window { since, until })
    }

    pub(crate) fn holds(&self, row: &Value) -> bool {
        row["opened_on"]
            .as_str()
            .and_then(|d| d.parse::<NaiveDate>().ok())
            .is_some_and(|d| d >= self.since && d <= self.until)
    }
}

// --- one row, as the listing's `pick` and `step_pick` hand it back ---

pub(crate) fn picked<'a>(row: &'a Value, path: &str) -> &'a Value {
    row.get("picked")
        .and_then(|p| p.get(path))
        .unwrap_or(&Value::Null)
}

pub(crate) fn picked_str<'a>(row: &'a Value, path: &str) -> Option<&'a str> {
    picked(row, path).as_str().filter(|s| !s.trim().is_empty())
}

pub(crate) fn step<'a>(row: &'a Value, slug: &str) -> Option<&'a Value> {
    row["steps"]
        .as_array()?
        .iter()
        .find(|s| s["spec_slug"] == slug)
}

pub(crate) fn verdict_step(gate: &Value) -> &Value {
    step(gate, "record-verdict").unwrap_or(&Value::Null)
}

fn instant(raw: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// When a step was completed. A skipped step never was.
fn done_at(row: &Value, slug: &str) -> Option<DateTime<Utc>> {
    let s = step(row, slug).filter(|s| s["status"] == "completed")?;
    instant(s["completed_at"].as_str())
}

/// Minutes from one instant to a later one. A missing or reversed pair
/// is no sample, never a zero.
fn minutes(from: Option<DateTime<Utc>>, to: Option<DateTime<Utc>>) -> Option<f64> {
    let s = (to? - from?).num_milliseconds();
    (s >= 0).then_some(s as f64 / 60_000.0)
}

pub(crate) fn lane(gate: &Value) -> Lane {
    if picked(gate, "train_gate") == true {
        Lane::Train
    } else if picked(gate, boss_jobs::full_gate_on_main::MARK) == true {
        Lane::Main
    } else {
        Lane::Car
    }
}

/// The verdict a gate-run recorded. A `failed` whose receipt says the
/// gate refused is a refusal — the vocabulary before ff5b9634, read the
/// way `boss_jobs::failure_facts` reads it.
pub(crate) fn verdict(gate: &Value) -> &str {
    let step = verdict_step(gate);
    match picked_str(step, "verdict") {
        Some("failed")
            if picked_str(step, "receipt.verdict") == Some(boss_jobs::flake::REFUSED) =>
        {
            boss_jobs::flake::REFUSED
        }
        Some(v) => v,
        None if gate["status"] == "open" => "running",
        None => "unrecorded",
    }
}

/// Median and p90 of a sample, by the continuous percentile the terminal
/// report computes (`percentile_cont`), so the two agree.
fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    let last = sorted.len().checked_sub(1)?;
    let at = p * last as f64;
    let (lo, hi) = (at.floor() as usize, at.ceil() as usize);
    Some(sorted[lo] + (at - lo as f64) * (sorted[hi] - sorted[lo]))
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Sample(Vec<f64>);

impl Sample {
    fn of(values: impl IntoIterator<Item = f64>) -> Sample {
        let mut v: Vec<f64> = values.into_iter().collect();
        v.sort_by(f64::total_cmp);
        Sample(v)
    }

    fn text(&self, unit: &str, places: usize) -> String {
        match (percentile(&self.0, 0.5), percentile(&self.0, 0.9)) {
            (Some(m), Some(p)) => format!(
                "median {m:.places$} {unit}, p90 {p:.places$} {unit} (n {})",
                self.0.len()
            ),
            _ => "no sample".to_string(),
        }
    }
}

fn stage(name: &str, values: impl IntoIterator<Item = f64>) -> String {
    format!("    {name:<34} {}", Sample::of(values).text("min", 1))
}

/// When a gate's Job ran: launched to verdict. The wait for the gates is the
/// separate figure before it.
fn ran(gate: &Value) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    (
        instant(picked_str(gate, "launched_at")),
        done_at(gate, "record-verdict"),
    )
}

/// The gate figures: verdicts, queue wait, run minutes, and run
/// minutes by how many other gates were running at launch. `read` is
/// every gate fetched, because one opened before the window can still
/// be running inside it.
pub(crate) fn gate_lines(read: &[Value], window: Window) -> Vec<String> {
    let cohort: Vec<&Value> = read.iter().filter(|g| window.holds(g)).collect();
    let mut out = vec![format!("  GATES — {} opened in the window", cohort.len())];
    for l in Lane::ALL {
        let gates: Vec<&Value> = cohort.iter().copied().filter(|g| lane(g) == l).collect();
        if gates.is_empty() {
            continue;
        }
        let split = gates
            .iter()
            .fold(BTreeMap::<&str, usize>::new(), |mut m, g| {
                *m.entry(verdict(g)).or_default() += 1;
                m
            });
        let split: Vec<String> = split.iter().map(|(v, n)| format!("{n} {v}")).collect();
        out.push(format!(
            "   {} gates: {} ({})",
            l.label(),
            gates.len(),
            split.join(", ")
        ));
        out.push(stage(
            "opened to launched (queue wait)",
            gates
                .iter()
                .filter_map(|g| minutes(instant(g["opened_at"].as_str()), ran(g).0)),
        ));
        out.push(stage(
            "launched to verdict",
            gates.iter().filter_map(|g| minutes(ran(g).0, ran(g).1)),
        ));
    }
    let mut by_load: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
    for g in &cohort {
        let (Some(start), end) = ran(g) else { continue };
        let Some(took) = minutes(Some(start), end) else {
            continue;
        };
        let beside = read
            .iter()
            .filter(|o| o["id"] != g["id"])
            .filter(|o| {
                let (began, ended) = ran(o);
                began.is_some_and(|b| b <= start)
                    && (ended.is_some_and(|e| e > start)
                        || (ended.is_none() && o["status"] == "open"))
            })
            .count();
        by_load.entry(beside).or_default().push(took);
    }
    out.push("   launched to verdict, by other gates running at launch:".to_string());
    out.extend(
        by_load
            .into_iter()
            .map(|(n, v)| stage(&format!("{n} beside it"), v)),
    );
    out
}

/// Seconds per check on GREEN gates, per lane, the costliest first: a
/// red's check stops where it broke, so it times the failure.
pub(crate) fn check_lines(gates: &[&Value]) -> Vec<String> {
    let mut out =
        vec!["  CHECK SECONDS — receipts of green gates, a passed check only".to_string()];
    for l in Lane::ALL {
        let green: Vec<&Value> = gates
            .iter()
            .copied()
            .filter(|g| lane(g) == l && verdict(g) == "green")
            .collect();
        if green.is_empty() {
            continue;
        }
        let mut per: BTreeMap<&str, Vec<(&str, f64)>> = BTreeMap::new();
        let mut unread = 0;
        for g in &green {
            let Some(checks) = picked(verdict_step(g), "receipt.checks").as_array() else {
                unread += 1;
                continue;
            };
            for c in checks.iter().filter(|c| c["result"] == "pass") {
                if let (Some(name), Some(s)) = (c["name"].as_str(), c["seconds"].as_f64()) {
                    per.entry(name)
                        .or_default()
                        .push((g["opened_on"].as_str().unwrap_or("?"), s));
                }
            }
        }
        out.push(format!(
            "   {} gates: {} green, {unread} with no checks on the receipt",
            l.label(),
            green.len()
        ));
        let mut rows: Vec<(&str, Vec<(&str, f64)>, f64)> = per
            .into_iter()
            .map(|(name, v)| {
                let total = v.iter().map(|(_, s)| s).sum();
                (name, v, total)
            })
            .collect();
        rows.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(b.0)));
        for (name, v, _) in rows.iter().take(CHECKS_LISTED) {
            out.push(format!(
                "    {name:<34} {}",
                Sample::of(v.iter().map(|(_, s)| *s)).text("s", 0)
            ));
        }
        if rows.len() > CHECKS_LISTED {
            let rest = &rows[CHECKS_LISTED..];
            out.push(format!(
                "    {} more check(s), {:.0} s in all across these gates",
                rest.len(),
                rest.iter().map(|r| r.2).sum::<f64>()
            ));
        }
        out.push(format!(
            "    by day, median s (n), the {CHECKS_BY_DAY} costliest:"
        ));
        for (name, v, _) in rows.iter().take(CHECKS_BY_DAY) {
            let mut days: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
            for (day, s) in v {
                days.entry(day).or_default().push(*s);
            }
            let days: Vec<String> = days
                .into_iter()
                .map(|(day, v)| {
                    let n = v.len();
                    let m = percentile(&Sample::of(v).0, 0.5).unwrap_or_default();
                    format!("{day} {m:.0} ({n})")
                })
                .collect();
            out.push(format!("      {name}: {}", days.join(", ")));
        }
    }
    out
}

/// Was this car ever held at the dock? A hold still standing, the head
/// it was placed at, or the release that lifted it.
fn was_held(car: &Value) -> bool {
    step(car, "review").is_some_and(|s| {
        [
            "hold",
            boss_jobs::car::HOLD_SHA,
            boss_jobs::car_release::RELEASE,
        ]
        .iter()
        .any(|k| !picked(s, k).is_null())
    })
}

/// The car figures, from its green to its proof. `trains` is every train
/// fetched: the boarding instant is the train's own `collect`.
/// Green is the car's `gate` step, which a re-gate at the dock does not
/// move, so a car gated twice waits from its first green.
pub(crate) fn car_lines(cars: &[&Value], trains: &[Value]) -> Vec<String> {
    let by_id: BTreeMap<&str, &Value> = trains
        .iter()
        .filter_map(|t| Some((t["id"].as_str()?, t)))
        .collect();
    struct Legs {
        held: bool,
        dock: Option<f64>,
        ride: Option<f64>,
        proof: Option<f64>,
        whole: Option<f64>,
    }
    let legs: Vec<Legs> = cars
        .iter()
        .map(|c| {
            let train = picked_str(c, "train").and_then(|id| by_id.get(id));
            let green = done_at(c, "gate");
            let boarded = train.and_then(|t| done_at(t, "collect"));
            let merged = train.and_then(|t| done_at(t, "merged"));
            let proven = done_at(c, "proven");
            Legs {
                held: was_held(c),
                dock: minutes(green, boarded),
                ride: minutes(boarded, merged),
                proof: minutes(merged, proven),
                whole: minutes(green, proven),
            }
        })
        .collect();
    let dock = |held: Option<bool>| {
        legs.iter()
            .filter(move |l| held.is_none_or(|h| l.held == h))
            .filter_map(|l| l.dock)
    };
    let unread = cars
        .iter()
        .filter(|c| picked_str(c, "train").is_some_and(|id| !by_id.contains_key(id)))
        .count();
    vec![
        format!(
            "  CARS — {} opened in the window: {} boarded a train ({unread} of a train not read), \
             {} proven; the train is the last it rode",
            cars.len(),
            cars.iter()
                .filter(|c| picked_str(c, "train").is_some())
                .count(),
            cars.iter()
                .filter(|c| done_at(c, "proven").is_some())
                .count(),
        ),
        stage("green to boarded (dock wait)", dock(None)),
        stage("  of cars held at the dock", dock(Some(true))),
        stage("  of cars never held", dock(Some(false))),
        stage(
            "boarded to merged (ride)",
            legs.iter().filter_map(|l| l.ride),
        ),
        stage("merged to proven", legs.iter().filter_map(|l| l.proof)),
        stage("green to proven", legs.iter().filter_map(|l| l.whole)),
    ]
}

/// The hops of a train that landed, in the order the conductor takes them.
const HOPS: [(&str, &str); 6] = [
    ("scheduled", "collect"),
    ("collect", "pr"),
    ("pr", "ci"),
    ("ci", "merged"),
    ("merged", "converged"),
    ("converged", "arrived"),
];

pub(crate) fn train_lines(trains: &[&Value]) -> Vec<String> {
    let landed: Vec<&&Value> = trains
        .iter()
        .filter(|t| done_at(t, "merged").is_some())
        .collect();
    let open = trains.iter().filter(|t| t["status"] == "open").count();
    let mut out = vec![format!(
        "  TRAINS — {} opened in the window: {} merged, {open} still open; hops of the merged",
        trains.len(),
        landed.len()
    )];
    out.extend(
        HOPS.iter()
            .chain([&("scheduled", "arrived")])
            .map(|(a, b)| {
                stage(
                    &format!("{a} to {b}"),
                    landed
                        .iter()
                        .filter_map(|t| minutes(done_at(t, a), done_at(t, b))),
                )
            }),
    );
    out
}

/// What the terminal report counts in the window: the packets opened
/// since its first day, less those opened after its last.
fn control(since: &Value, after: &Value) -> Result<usize> {
    let total = |report: &Value| -> Result<u64> {
        let versions = report["versions"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("the terminal report names no versions"))?;
        versions
            .iter()
            .map(|v| {
                v["total"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("a terminal report version has no total"))
            })
            .sum()
    };
    let n = total(since)?
        .checked_sub(total(after)?)
        .ok_or_else(|| anyhow::anyhow!("the terminal report's difference is negative"))?;
    Ok(usize::try_from(n)?)
}

/// The control line, and whether it agrees.
fn control_line(kind: &str, read: usize, control: usize) -> (String, bool) {
    let agrees = read == control;
    (
        format!(
            "    {kind:<14} {read} read, {control} by the terminal-report difference — {}",
            if agrees { "equal" } else { "DISAGREES" }
        ),
        agrees,
    )
}

/// What each kind is read for, as the listing's `pick` and `step_pick`.
const GATE_PICK: &str = "pick=branch,sha,launched_at,train_gate,main_gate,flake_of\
     &step_pick=verdict,receipt.verdict,receipt.checks,receipt.fails,equipment_fault,machine_fault";
const CAR_PICK: &str = "pick=train&step_pick=hold,hold_sha,release";
const TRAIN_PICK: &str = "pick=branch&step_pick=merge_ref";

/// Every packet of `kind` with a step completed since the window opened.
/// A packet's opening step is a completed trigger, so this is every
/// packet opened in the window, and the earlier ones still moving in it.
/// Rows only join the front of that list while it is paged, so a repeat
/// is dropped by id and the control count answers for the rest.
async fn read<F, Fut>(kind: &str, pick: &str, since: NaiveDate, get: &F) -> Result<Vec<Value>>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let rows = crate::train::list_all_pages(|offset| {
        get(format!(
            "/api/jobs?kind={kind}&step_completed_since={since}T00:00:00Z&{pick}&limit={}&offset={offset}",
            crate::train::PAGE_LIMIT
        ))
    })
    .await?;
    let mut seen = std::collections::HashSet::new();
    Ok(rows
        .into_iter()
        .filter(|r| seen.insert(r["id"].as_str().unwrap_or_default().to_string()))
        .collect())
}

/// The whole reading, over any GET door: its lines, and whether every
/// control agreed.
async fn observe<F, Fut>(window: Window, get: F) -> Result<(Vec<String>, bool)>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let mut gates = read("gate-run", GATE_PICK, window.since, &get).await?;
    let cars = read("ship-a-change", CAR_PICK, window.since, &get).await?;
    let trains = read("pr-train", TRAIN_PICK, window.since, &get).await?;
    for g in gates.iter_mut().filter(|g| window.holds(g)) {
        if crate::gate_tally::unpicked(g) {
            // The pick answers the same for a receipt that is absent and
            // one that is not JSON; the packet itself tells them apart.
            let id = g["id"].as_str().unwrap_or_default().to_string();
            let whole = get(format!("/api/jobs/{id}")).await?.unwrap_or_default();
            crate::gate_tally::mark(g, &whole);
        }
    }
    let mut out = vec![format!(
        "boss channels --stages — packets opened {} to {}, both days included",
        window.since, window.until
    )];
    out.push("\n  CONTROL — the same cohort, counted by the terminal report".to_string());
    let after = window.until + chrono::Duration::days(1);
    let mut agree = true;
    for (kind, rows) in [
        ("gate-run", &gates),
        ("ship-a-change", &cars),
        ("pr-train", &trains),
    ] {
        let report = |since: NaiveDate| {
            let body = get(format!(
                "/api/workflows/{kind}/terminal-report?since={since}"
            ));
            async move {
                body.await?
                    .ok_or_else(|| anyhow::anyhow!("the terminal report answered no body"))
            }
        };
        let counted = control(&report(window.since).await?, &report(after).await?)?;
        let (line, ok) = control_line(
            kind,
            rows.iter().filter(|r| window.holds(r)).count(),
            counted,
        );
        out.push(line);
        agree &= ok;
    }
    let in_window = |rows: &'_ [Value]| -> Vec<Value> {
        rows.iter().filter(|r| window.holds(r)).cloned().collect()
    };
    let (g, c, t) = (in_window(&gates), in_window(&cars), in_window(&trains));
    fn refs(rows: &[Value]) -> Vec<&Value> {
        rows.iter().collect()
    }
    for section in [
        gate_lines(&gates, window),
        check_lines(&refs(&g)),
        car_lines(&refs(&c), &trains),
        train_lines(&refs(&t)),
        crate::gate_tally::lines(&refs(&g), &gates),
    ] {
        out.push(String::new());
        out.extend(section);
    }
    Ok((out, agree))
}

/// `boss channels --stages [--since <date>] [--until <date>]`.
pub async fn run(
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    now: DateTime<Utc>,
) -> Result<()> {
    let window = Window::of(since, until, now.date_naive())?;
    let http = crate::sor_client::machine_client()?;
    let (lines, agree) = observe(window, |path| {
        let http = http.clone();
        async move { crate::sor_client::api(&http, reqwest::Method::GET, &path, None).await }
    })
    .await?;
    for line in lines {
        println!("{line}");
    }
    if !agree {
        bail!(
            "the rows read are not the cohort the terminal report counts (see CONTROL): a page \
             moved while it was read, or this actor's scope hides rows. Run it again; do not \
             quote these figures"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn window(since: &str, until: &str) -> Window {
        Window {
            since: since.parse().unwrap(),
            until: until.parse().unwrap(),
        }
    }

    fn week() -> Window {
        window("2026-10-12", "2026-10-18")
    }

    /// A gate-run as the listing hands it back under [`GATE_PICK`]:
    /// opened at `day`T`at`, launched two minutes later.
    fn gate(id: &str, day: &str, at: &str, took: i64, verdict: &str, checks: Value) -> Value {
        let opened: DateTime<Utc> = format!("{day}T{at}:00Z").parse().unwrap();
        let launched = opened + chrono::Duration::minutes(2);
        let done = launched + chrono::Duration::minutes(took);
        json!({"id": id, "kind": "gate-run", "status": "closed", "opened_on": day,
            "opened_at": opened.to_rfc3339(),
            "picked": {"branch": format!("fix/{id}"), "launched_at": launched.to_rfc3339()},
            "steps": [
                {"spec_slug": "launched", "status": "completed", "completed_at": opened.to_rfc3339(), "picked": {}},
                {"spec_slug": "record-verdict", "status": "completed", "completed_at": done.to_rfc3339(),
                 "picked": {"verdict": verdict, "receipt.verdict": verdict,
                            "receipt.checks": checks, "receipt.fails": []}}]})
    }

    fn check(name: &str, seconds: u64) -> Value {
        json!({"name": name, "result": "pass", "seconds": seconds})
    }

    fn line<'a>(lines: &'a [String], part: &str) -> &'a str {
        lines
            .iter()
            .find(|l| l.contains(part))
            .unwrap_or_else(|| panic!("no line holds {part:?} in {lines:#?}"))
    }

    fn refs(rows: &[Value]) -> Vec<&Value> {
        rows.iter().collect()
    }

    /// The continuous percentile the terminal report computes, on the
    /// figures its own port helper is held to: even counts interpolate.
    #[test]
    fn median_and_p90_are_the_terminal_reports_percentiles() {
        assert_eq!(percentile(&[], 0.5), None);
        assert_eq!(percentile(&[4.0], 0.9), Some(4.0));
        assert_eq!(percentile(&[1.0, 2.0, 3.0, 4.0], 0.5), Some(2.5));
        let tens: Vec<f64> = (0..=10).map(|n| f64::from(n) * 10.0).collect();
        assert_eq!(percentile(&tens, 0.9), Some(90.0));
    }

    /// The default is the last seven WHOLE days: today is partial, and
    /// packets open while it is read.
    #[test]
    fn the_default_window_is_the_last_seven_whole_days() {
        let today = "2026-10-19".parse().unwrap();
        assert_eq!(Window::of(None, None, today).unwrap(), week());
        assert_eq!(
            Window::of(Some("2026-10-01".parse().unwrap()), None, today).unwrap(),
            window("2026-10-01", "2026-10-18")
        );
        assert!(
            Window::of(Some(today), None, today).is_err(),
            "an empty window"
        );
        let w = week();
        for (day, held) in [
            ("2026-10-11", false),
            ("2026-10-12", true),
            ("2026-10-18", true),
            ("2026-10-19", false),
        ] {
            assert_eq!(w.holds(&json!({"opened_on": day})), held, "{day}");
        }
        assert!(!w.holds(&json!({})), "an undated row is in no window");
    }

    /// Gate minutes are the Job's, the queue wait is its own figure, a
    /// train's gate is never a car's, and the load counts every gate
    /// read: one opened before the window is still running inside it.
    #[test]
    fn gate_lines_split_lanes_bay_wait_run_and_load() {
        let mut train = gate("t1", "2026-10-13", "12:00", 40, "failed", json!([]));
        train["picked"]["train_gate"] = json!(true);
        let mut main = gate("m1", "2026-10-13", "20:00", 60, "green", json!([]));
        main["picked"]["main_gate"] = json!(true);
        let mut running = gate("r1", "2026-10-14", "09:00", 1, "green", json!([]));
        running["status"] = json!("open");
        running["steps"][1] =
            json!({"spec_slug": "record-verdict", "status": "ready", "picked": {}});
        let read = vec![
            // Opened the day before, running past midnight beside a1.
            gate("early", "2026-10-11", "23:50", 30, "green", json!([])),
            gate("a1", "2026-10-12", "00:05", 10, "green", json!([])),
            gate("a2", "2026-10-13", "12:05", 20, "failed", json!([])),
            train,
            main,
            running,
        ];
        let out = gate_lines(&read, week());
        assert_eq!(out[0], "  GATES — 5 opened in the window");
        assert_eq!(out[1], "   car gates: 3 (1 failed, 1 green, 1 running)");
        assert_eq!(
            out[2].trim(),
            "opened to launched (queue wait)    median 2.0 min, p90 2.0 min (n 3)"
        );
        assert_eq!(
            out[3].trim(),
            "launched to verdict                median 15.0 min, p90 19.0 min (n 2)"
        );
        assert_eq!(out[4], "   train gates: 1 (1 failed)");
        assert!(line(&out, "main gates: 1 (1 green)").contains("main"));
        // t1 and m1 ran alone; a1 beside the early gate, a2 beside t1.
        assert!(line(&out, "0 beside it").contains("median 50.0 min, p90 58.0 min (n 2)"));
        assert!(line(&out, "1 beside it").contains("median 15.0 min, p90 19.0 min (n 2)"));
    }

    /// A missing launch, or a verdict before it, is no sample.
    #[test]
    fn a_missing_or_reversed_instant_is_never_a_zero_minute_sample() {
        let mut unlaunched = gate("a", "2026-10-12", "01:00", 10, "lost", json!([]));
        unlaunched["picked"] = json!({"branch": "fix/a"});
        let reversed = gate("b", "2026-10-12", "02:00", -5, "failed", json!([]));
        let mut skipped = gate("c", "2026-10-12", "03:00", 9, "green", json!([]));
        skipped["steps"][1]["status"] = json!("skipped");
        let out = gate_lines(&[unlaunched, reversed, skipped], week());
        assert!(line(&out, "launched to verdict  ").contains("no sample"));
        assert!(line(&out, "queue wait").contains("(n 2)"));
    }

    /// Seconds are read off GREEN receipts and passed checks, per lane
    /// and per day; a green with no checks is counted, not skipped over.
    #[test]
    fn check_lines_time_passed_checks_of_green_gates_by_check_and_day() {
        let mut train = gate(
            "t",
            "2026-10-13",
            "05:00",
            9,
            "green",
            json!([check("test", 26)]),
        );
        train["picked"]["train_gate"] = json!(true);
        let mut bare = gate("bare", "2026-10-13", "06:00", 9, "green", Value::Null);
        bare["steps"][1]["picked"] = json!({"verdict": "green"});
        let rows = vec![
            gate(
                "a",
                "2026-10-12",
                "01:00",
                9,
                "green",
                json!([check("test", 400), check("fmt", 20)]),
            ),
            gate(
                "b",
                "2026-10-12",
                "02:00",
                9,
                "green",
                json!([check("test", 600),
                {"name": "fmt", "result": "fail", "seconds": 9000}]),
            ),
            gate(
                "c",
                "2026-10-13",
                "03:00",
                9,
                "green",
                json!([check("test", 900), check("fmt", 24)]),
            ),
            gate(
                "red",
                "2026-10-13",
                "04:00",
                9,
                "failed",
                json!([check("test", 99999)]),
            ),
            bare,
            train,
        ];
        let out = check_lines(&refs(&rows));
        assert_eq!(
            out[1],
            "   car gates: 4 green, 1 with no checks on the receipt"
        );
        assert_eq!(
            out[2].trim(),
            "test                               median 600 s, p90 840 s (n 3)"
        );
        assert_eq!(
            out[3].trim(),
            "fmt                                median 22 s, p90 24 s (n 2)"
        );
        assert_eq!(
            line(&out, "      test:"),
            "      test: 2026-10-12 500 (2), 2026-10-13 900 (1)"
        );
        assert_eq!(
            line(&out, "train gates"),
            "   train gates: 1 green, 0 with no checks on the receipt"
        );
        assert!(line(&out, "median 26 s").contains("(n 1)"));
    }

    /// The list is bounded and says what it left, in seconds.
    #[test]
    fn check_lines_count_the_checks_they_do_not_list() {
        let checks: Vec<Value> = (0..CHECKS_LISTED + 2)
            .map(|n| check(&format!("c{n:02}"), 100 - n as u64))
            .collect();
        let rows = vec![gate("a", "2026-10-12", "01:00", 9, "green", json!(checks))];
        let out = check_lines(&refs(&rows));
        assert_eq!(
            line(&out, "more check(s)"),
            "    2 more check(s), 159 s in all across these gates"
        );
        assert!(!out.iter().any(|l| l.contains("c20")), "{out:#?}");
    }

    fn step_at(slug: &str, at: Option<&str>, picked: Value) -> Value {
        json!({"spec_slug": slug, "status": if at.is_some() { "completed" } else { "pending" },
            "completed_at": at, "picked": picked})
    }

    fn train(id: &str, at: [Option<&str>; 7]) -> Value {
        let slugs = [
            "scheduled",
            "collect",
            "pr",
            "ci",
            "merged",
            "converged",
            "arrived",
        ];
        let steps: Vec<Value> = slugs
            .iter()
            .zip(at)
            .map(|(slug, at)| step_at(slug, at, json!({})))
            .collect();
        json!({"id": id, "status": if at[6].is_some() { "closed" } else { "open" },
            "opened_on": "2026-10-12", "steps": steps})
    }

    fn landed(id: &str) -> Value {
        train(
            id,
            [
                Some("2026-10-12T01:00:00Z"),
                Some("2026-10-12T01:01:00Z"),
                Some("2026-10-12T01:03:00Z"),
                Some("2026-10-12T01:28:00Z"),
                Some("2026-10-12T01:29:00Z"),
                Some("2026-10-12T01:37:00Z"),
                Some("2026-10-12T01:38:00Z"),
            ],
        )
    }

    fn car(id: &str, green: &str, proven: Option<&str>, on: Option<&str>, review: Value) -> Value {
        json!({"id": id, "status": "open", "opened_on": "2026-10-12",
            "picked": on.map_or(json!({}), |t| json!({"train": t})),
            "steps": [step_at("gate", Some(green), json!({})),
                      step_at("review", None, review),
                      step_at("proven", proven, json!({}))]})
    }

    /// Dock wait, ride and proof, with the wait split by whether the car
    /// was ever held: a hold standing, or the release that lifted it.
    #[test]
    fn car_lines_split_the_dock_wait_by_a_hold() {
        let trains = vec![landed("t1")];
        let cars = vec![
            car(
                "free",
                "2026-10-12T00:51:00Z",
                Some("2026-10-12T01:49:00Z"),
                Some("t1"),
                json!({}),
            ),
            // A step release of a dead run is not a hold.
            car(
                "freed",
                "2026-10-12T00:41:00Z",
                None,
                Some("t1"),
                json!({"released": {"by": "x"}}),
            ),
            car(
                "lifted",
                "2026-10-11T23:01:00Z",
                Some("2026-10-12T02:29:00Z"),
                Some("t1"),
                json!({"release": {"by": "x"}}),
            ),
            car(
                "docked",
                "2026-10-12T00:00:00Z",
                None,
                None,
                json!({"hold": "waits"}),
            ),
            car(
                "lost",
                "2026-10-12T00:00:00Z",
                None,
                Some("elsewhere"),
                json!({}),
            ),
        ];
        let out = car_lines(&refs(&cars), &trains);
        assert!(
            out[0].starts_with(
                "  CARS — 5 opened in the window: 4 boarded a train (1 of a train not read), 2 proven"
            ),
            "{}",
            out[0]
        );
        for (part, said) in [
            ("dock wait", "median 20.0 min, p90 100.0 min (n 3)"),
            ("held at the dock", "median 120.0 min, p90 120.0 min (n 1)"),
            ("never held", "median 15.0 min, p90 19.0 min (n 2)"),
            ("(ride)", "median 28.0 min, p90 28.0 min (n 3)"),
            ("merged to proven", "median 40.0 min, p90 56.0 min (n 2)"),
            ("green to proven", "median 133.0 min, p90 193.0 min (n 2)"),
        ] {
            assert!(
                line(&out, part).contains(said),
                "{part}: {}",
                line(&out, part)
            );
        }
    }

    /// Hops are the merged trains'; a cancelled one took none of them.
    #[test]
    fn train_lines_time_each_hop_of_the_merged() {
        let cancelled = train(
            "t2",
            [
                Some("2026-10-12T03:00:00Z"),
                Some("2026-10-12T03:59:00Z"),
                None,
                None,
                None,
                None,
                Some("2026-10-12T04:00:00Z"),
            ],
        );
        let riding = train(
            "t3",
            [
                Some("2026-10-12T05:00:00Z"),
                None,
                None,
                None,
                None,
                None,
                None,
            ],
        );
        let rows = vec![landed("t1"), cancelled, riding];
        let out = train_lines(&refs(&rows));
        assert_eq!(
            out[0],
            "  TRAINS — 3 opened in the window: 1 merged, 1 still open; hops of the merged"
        );
        for (hop, said) in [
            ("scheduled to collect", "median 1.0 min"),
            ("collect to pr", "median 2.0 min"),
            ("pr to ci", "median 25.0 min"),
            ("ci to merged", "median 1.0 min"),
            ("merged to converged", "median 8.0 min"),
            ("converged to arrived", "median 1.0 min"),
            ("scheduled to arrived", "median 38.0 min"),
        ] {
            let l = line(&out, hop);
            assert!(l.contains(said) && l.contains("(n 1)"), "{hop}: {l}");
        }
    }

    /// A GET door answering from fixtures, one row a page.
    fn door(
        rows: BTreeMap<&'static str, Vec<Value>>,
        since: u64,
        after: u64,
        asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) -> impl Fn(String) -> std::future::Ready<Result<Option<Value>>> {
        move |path| {
            asked.lock().unwrap().push(path.clone());
            let answer = if let Some(rest) = path.strip_prefix("/api/workflows/") {
                let n = if rest.ends_with("since=2026-10-12") {
                    since
                } else {
                    after
                };
                json!({"versions": [{"total": n}, {"total": 0}]})
            } else if let Some(id) = path.strip_prefix("/api/jobs/") {
                json!({"id": id, "steps": [{"spec_slug": "record-verdict",
                    "metadata": {"verdict": "failed", "receipt": "the runner died"}}]})
            } else {
                let kind = path
                    .split("kind=")
                    .nth(1)
                    .unwrap()
                    .split('&')
                    .next()
                    .unwrap();
                let offset: usize = path.rsplit("offset=").next().unwrap().parse().unwrap();
                let all = rows.get(kind).cloned().unwrap_or_default();
                let page: Vec<Value> = all.iter().skip(offset).take(1).cloned().collect();
                json!({"data": page, "total": all.len()})
            };
            std::future::ready(Ok(Some(answer)))
        }
    }

    /// The whole read: every page, a repeat dropped by id, the row
    /// before the window read and not counted, and the terminal report
    /// as the control.
    #[tokio::test]
    async fn the_reading_pages_whole_and_is_held_to_the_terminal_report() {
        let a = gate(
            "a",
            "2026-10-12",
            "01:00",
            9,
            "green",
            json!([check("test", 400)]),
        );
        let mut broken = gate("b", "2026-10-13", "01:00", 9, "failed", Value::Null);
        broken["steps"][1]["picked"] = json!({"verdict": "failed"});
        let rows = || {
            BTreeMap::from([
                (
                    "gate-run",
                    vec![
                        a.clone(),
                        a.clone(),
                        broken.clone(),
                        gate("old", "2026-10-11", "01:00", 9, "failed", json!([])),
                    ],
                ),
                (
                    "ship-a-change",
                    vec![
                        car("c1", "2026-10-12T00:00:00Z", None, None, json!({})),
                        car("c2", "2026-10-12T00:00:00Z", None, None, json!({})),
                    ],
                ),
                ("pr-train", vec![landed("t1"), landed("t2")]),
            ])
        };
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (out, agree) = observe(week(), door(rows(), 9, 7, asked.clone()))
            .await
            .unwrap();
        assert!(agree, "{out:#?}");
        assert_eq!(
            line(&out, "gate-run"),
            "    gate-run       2 read, 2 by the terminal-report difference — equal"
        );
        assert!(line(&out, "CARS").contains("2 opened"));
        assert!(line(&out, "TRAINS").contains("2 opened"));
        assert!(
            line(&out, "car gates: 1 failed").contains("0 carry no receipt, 1 an unreadable one")
        );
        let asked = asked.lock().unwrap().clone();
        assert_eq!(
            asked
                .iter()
                .filter(|p| p.starts_with("/api/jobs/"))
                .collect::<Vec<_>>(),
            ["/api/jobs/b"],
            "only the red the pick found no receipt of is read whole"
        );
        assert!(
            asked.iter().filter(|p| p.contains("kind=")).all(|p| {
                p.contains("step_completed_since=2026-10-12T00:00:00Z")
                    && p.contains("step_pick=")
                    && !p.contains("full=")
            }),
            "{asked:#?}"
        );
        assert!(
            asked
                .iter()
                .any(|p| p.ends_with("terminal-report?since=2026-10-19"))
        );

        // One packet more in the report than was read: a moved page, or
        // rows this actor may not see. Never a reading.
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (out, agree) = observe(week(), door(rows(), 10, 7, asked)).await.unwrap();
        assert!(!agree);
        assert_eq!(
            line(&out, "gate-run"),
            "    gate-run       2 read, 3 by the terminal-report difference — DISAGREES"
        );
    }

    /// A report that names no versions or no total is unread, not zero.
    #[test]
    fn a_control_that_cannot_be_read_is_not_zero() {
        let ok = json!({"versions": [{"total": 5}, {"total": 2}]});
        assert_eq!(control(&ok, &json!({"versions": []})).unwrap(), 7);
        for bad in [json!({}), json!({"versions": [{}]})] {
            assert!(control(&bad, &ok).is_err(), "{bad}");
            assert!(control(&ok, &bad).is_err(), "{bad}");
        }
        assert!(control(&json!({"versions": []}), &ok).is_err(), "negative");
    }

    /// The pick and the keys its readers ask for are one set: a key
    /// nobody picked reads as absent on every row.
    #[test]
    fn every_key_the_figures_read_is_picked() {
        for key in [
            boss_jobs::flake::FLAKE_OF,
            boss_jobs::full_gate_on_main::MARK,
            boss_jobs::failure_facts::EQUIPMENT_FAULT,
            boss_jobs::failure_facts::MACHINE_FAULT,
            "branch",
            "launched_at",
            "train_gate",
            "verdict",
            "receipt.verdict",
            "receipt.checks",
            "receipt.fails",
        ] {
            assert!(
                GATE_PICK.split(['=', ',', '&']).any(|k| k == key),
                "{key} is read and not picked: {GATE_PICK}"
            );
        }
        for key in [
            "train",
            "hold",
            boss_jobs::car::HOLD_SHA,
            boss_jobs::car_release::RELEASE,
        ] {
            assert!(
                CAR_PICK.split(['=', ',', '&']).any(|k| k == key),
                "{key} is read and not picked: {CAR_PICK}"
            );
        }
    }
}
