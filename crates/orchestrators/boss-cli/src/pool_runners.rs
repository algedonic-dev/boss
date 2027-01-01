//! `boss pool runners` — what each pool runner of
//! `infra/dev/build-runners.tsv` would decide now, read off the record
//! (item 2ae53ee2, design 59d3cd97). The runner landed deciding only and
//! switched off (car c0c4153a), and no reader said what it would do:
//! on 2026-12-11 at 14:53Z 2 of 14 robot slots were building while the
//! yard read "a builder may start". This prints, per row, the pool its
//! agent draws ([`boss_jobs::build_pool_draw`]), the ledger's room there,
//! the account's seat-rest availability, the gates' feed, the robots the
//! build station reserves in that pool (item b261d5c1)
//! and the landed policy's decision on them
//! ([`boss_jobs::build_pool_observe`]).
//!
//! Under them it prints the runner's own records, its pull journal and
//! the robots its ledger holds starts of
//! ([`boss_jobs::build_pool_records`]).
//!
//! A READ, NOTHING MORE. It reserves, pulls, starts and writes nothing,
//! whatever a row's switch says; a failed read exits non-zero, and a
//! part that cannot be used is printed UNREAD beside a decision that
//! holds on it.
//!
//! WITH `--request <id>` it also prints, per row, what the runner's Settle
//! seam ([`boss_jobs::build_pool_settle`]) would answer for a pull still
//! outstanding under that id. The receipt door serves an original only to
//! the actor that pulled it, so read it as the row's own account.

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;

use boss_jobs::build_pool_observe::{Plan, Reads, plan};
use boss_jobs::build_pool_plan::{Decision, Hold};
use boss_jobs::build_pool_records::{Held, held};
use boss_jobs::build_pool_runner::{NotOn, RUNNERS_FILE, Runner, RunnerRow, parse_rows};
use boss_jobs::build_pool_settle::{FILE_DOOR, Judged, Served, ServedSettle};
use boss_jobs::build_pool_supervisor::PullOutcome;
use boss_jobs::role_standby::Availability;

/// `boss pool runners` against the system of record.
pub async fn runners(
    request: Option<uuid::Uuid>,
    records: Option<std::path::PathBuf>,
) -> Result<()> {
    let root = crate::brief::repo_root()?;
    let rows = rows(&root)?;
    let records = crate::pool_run::records_dir(records)?;
    let http = crate::sor_client::machine_client()?;
    let capacity = read(&http, "/api/claims/capacity").await?;
    let agents = read(&http, "/api/agents").await?;
    let listed = agents["data"].as_array().map_or(0, Vec::len);
    ensure!(
        agents["total"].as_u64() == Some(listed as u64),
        "/api/agents listed {listed} agents of a total it did not match; a partial registry is no owner"
    );
    let load = read(&http, "/api/stations/load").await?;
    let stations = read(&http, "/api/stations").await?;
    let sessions = crate::session_window::open_sessions(&http).await?;
    let reads = Reads {
        capacity: &capacity,
        agents: &agents,
        sessions: &sessions,
        load: &load,
        stations: &stations,
        now: boss_clock_client::wall_now(),
    };
    let jobs = crate::sor_client::jobs_base()?;
    let content = crate::tenant_publish::service_on_door(&jobs, "content")?;
    let bases = Bases {
        jobs: &jobs,
        content: &content,
    };
    // One pass over the doors: the rows share the answers it read.
    let mut pass = ServedSettle::default();
    for row in &rows {
        print!("{}", render(row, &runs(&root, row), &plan(row, &reads)));
        print!("{}", kept(&held(&records, &jobs, row.identity())));
        if let Some(request) = request {
            let judged = settle(&http, bases, &mut pass, row, request).await;
            println!("  settle    {}", settled(&judged));
        }
    }
    Ok(())
}

/// The rows of the checkout at `root`.
pub(crate) fn rows(root: &std::path::Path) -> Result<Vec<RunnerRow>> {
    let text = std::fs::read_to_string(root.join(RUNNERS_FILE))
        .with_context(|| format!("reading {RUNNERS_FILE}"))?;
    parse_rows(&text).map_err(|e| anyhow!("{RUNNERS_FILE}: {e:?}"))
}

/// The lines of one runner's own records.
fn kept(held: &Result<Held, String>) -> String {
    let held = match held {
        Ok(held) => held,
        Err(why) => return format!("  records   UNREAD: {why}\n"),
    };
    let journal = match &held.journal {
        None => "not started".to_string(),
        Some(None) => "started, with no pull of this pool yet".into(),
        Some(Some(journal)) => match journal.pending_request_id() {
            Some(request) => format!(
                "attempt {} is outstanding under request {request}",
                journal.attempt()
            ),
            None => format!("attempt {} is settled", journal.attempt()),
        },
    };
    let robots = match &held.starts {
        None => "no ledger".to_string(),
        Some(starts) => match starts.last() {
            None => "none started".into(),
            Some(last) => format!(
                "starts of {} attempts kept, the last attempt {last}",
                starts.len()
            ),
        },
    };
    format!("  journal   {journal}\n  ledger    {robots}\n")
}

/// Where the seam's reads are served: the jobs API, and the content
/// service for the file a run cites (review 16acab45 F1), which the jobs
/// API does not serve.
#[derive(Clone, Copy)]
pub(crate) struct Bases<'b> {
    pub(crate) jobs: &'b str,
    pub(crate) content: &'b str,
}

impl Bases<'_> {
    pub(crate) fn serving(&self, path: &str) -> &str {
        if path.starts_with(FILE_DOOR) {
            self.content
        } else {
            self.jobs
        }
    }
}

/// What the Settle seam answers `row`'s runner for `request`: each read
/// it asks for, GET in the order asked, until it judges.
async fn settle<'a>(
    http: &crate::machine_http::MachineClient,
    bases: Bases<'_>,
    pass: &mut ServedSettle,
    row: &'a RunnerRow,
    request: uuid::Uuid,
) -> Judged<'a> {
    // The attempt is the journal's, which no door serves; it names the
    // receipt and decides nothing here.
    loop {
        match pass.judge(row.identity(), 0, request) {
            Judged::Read(path) => {
                let answer = served(http, bases.serving(&path), &path).await;
                pass.record(path, answer.map_err(|error| format!("{error:#}")));
            }
            judged => return judged,
        }
    }
}

pub(crate) async fn served(
    http: &crate::machine_http::MachineClient,
    base: &str,
    path: &str,
) -> Result<Served> {
    asked(http, base, reqwest::Method::GET, path, None).await
}

/// What `path` on `base` answers the caller, whatever its status.
pub(crate) async fn asked(
    http: &crate::machine_http::MachineClient,
    base: &str,
    method: reqwest::Method,
    path: &str,
    payload: Option<Value>,
) -> Result<Served> {
    let signature = crate::identity::signature_for(&method, path, crate::identity::caller());
    let (status, body) = crate::sor_client::api_response_at_signed_with(
        http,
        base,
        method,
        path,
        payload,
        signature,
        &[],
    )
    .await?;
    Ok(Served {
        status: status.as_u16(),
        body: String::from_utf8(body).with_context(|| format!("{path} answered no UTF-8"))?,
    })
}

fn settled(judged: &Judged<'_>) -> String {
    match judged {
        Judged::Settles(receipt) => match receipt.outcome() {
            PullOutcome::ClaimAccounted { run } => {
                format!("SETTLES: agent-run {run} accounts for the claim")
            }
            PullOutcome::ClaimGivenBack => "SETTLES: the claim was given back without a run".into(),
            PullOutcome::Empty { check_at } => format!(
                "SETTLES: the station was empty; ask again at {}",
                check_at.format("%Y-%m-%dT%H:%M:%SZ")
            ),
            PullOutcome::Refused(refusal) => format!(
                "SETTLES: the station refused the claim {}; ask again at {}",
                refusal.resource,
                refusal.check_at.format("%Y-%m-%dT%H:%M:%SZ")
            ),
        },
        Judged::NoSelection => {
            "NO SELECTION: the station holds nothing under the request, so its pull may be re-sent"
                .into()
        }
        Judged::ClaimStillHeld => {
            "CLAIM HELD: no run cites the original; the runner can check whether to re-send it"
                .into()
        }
        Judged::ClaimGivenBack(_) => {
            "CLAIM GIVEN BACK: settlement requires the robot's recorded end before these reads"
                .into()
        }
        Judged::Unread(why) => format!("STANDS: {why}"),
        Judged::Read(path) => format!("STANDS: {path} was not read"),
    }
}

async fn read(http: &crate::machine_http::MachineClient, path: &str) -> Result<Value> {
    crate::sor_client::api(http, reqwest::Method::GET, path, None)
        .await?
        .with_context(|| format!("{path} answered no body"))
}

/// Whether `row` makes a runner, in the runner's own judgement: the
/// checkout's `on` alone does not.
fn runs(root: &std::path::Path, row: &RunnerRow) -> Result<(), NotOn> {
    Runner::from_checkout(root, &row.pool).map(|_| ())
}

/// One row's lines.
fn render(row: &RunnerRow, runs: &Result<(), NotOn>, plan: &Plan) -> String {
    let (switch, acts) = match runs {
        Ok(()) => ("on".into(), "the runner acts on it; this read does not"),
        Err(NotOn::SwitchedOff { .. }) => ("off".into(), "switched off, so no runner acts on it"),
        Err(why) => (
            format!("REFUSED: {}", crate::pool_run::not_on(why)),
            "refused, so no runner acts on it",
        ),
    };
    let mut out = format!(
        "{}  {} ({}), switch {switch}\n",
        row.pool, row.account, row.agent
    );
    match &plan.reserved {
        Ok(robots) => out.push_str(&format!(
            "  robots    at most {robots}, as the build station reserves\n"
        )),
        Err(why) => out.push_str(&format!("  robots    UNREAD: {why}\n")),
    }
    match &plan.draws {
        Ok(pool) => out.push_str(&format!("  draws     {pool}\n")),
        Err(why) => out.push_str(&format!("  draws     UNREAD: {why}\n")),
    }
    match &plan.pool {
        Ok(pool) => {
            out.push_str(&format!(
                "  pool      {} of {} held, ledger read {}\n",
                pool.occupied,
                pool.capacity,
                pool.read_at.format("%Y-%m-%dT%H:%M:%SZ")
            ));
            out.push_str(&format!(
                "  account   {}\n",
                availability(pool.availability)
            ));
        }
        Err(why) => out.push_str(&format!("  pool      UNREAD: {why}\n")),
    }
    match &plan.feed {
        Ok(feed) => out.push_str(&format!(
            "  feed      {} of {}, room {}\n",
            known(feed.count),
            feed.limit,
            known(feed.room)
        )),
        Err(why) => out.push_str(&format!("  feed      UNREAD: {why}\n")),
    }
    let decision = match plan.decision {
        Some(Decision::PullOne) => "PULL ONE at build".to_string(),
        Some(Decision::Hold(why)) => format!("HOLD: {}", hold(why)),
        None => "NONE: the build station's reservation is unread, so there is no target".into(),
    };
    out.push_str(&format!("  decision  {decision} ({acts})\n"));
    out
}

fn known(value: Option<usize>) -> String {
    value.map_or_else(|| "UNREAD".to_string(), |n| n.to_string())
}

fn availability(availability: Availability) -> String {
    match availability {
        Availability::Available => "available (no seat of the account rests on a limit)".into(),
        Availability::Resting { until } => {
            format!("resting until {}", until.format("%Y-%m-%dT%H:%M:%SZ"))
        }
        Availability::Off => "off".into(),
    }
}

pub(crate) fn hold(hold: Hold) -> String {
    match hold {
        Hold::AccountUnread => "the pool or its account is unread".into(),
        Hold::WrongAccount => "the pool belongs to another account".into(),
        Hold::AccountResting { until } => format!(
            "the account rests until {}",
            until.format("%Y-%m-%dT%H:%M:%SZ")
        ),
        Hold::AccountOff => "the account is off".into(),
        Hold::AccountFull => "the pool, or the robots the station reserves, are full".into(),
        Hold::FeedUnread => "the gates' feed is unread".into(),
        Hold::FeedFull => "the gates' feed is full".into(),
        Hold::Empty { check_at } => format!(
            "the station was empty; ask again at {}",
            check_at.format("%Y-%m-%dT%H:%M:%SZ")
        ),
        Hold::PriorPullUnread { request_id, age } => format!(
            "the pull under request {request_id} has had no answer for {} min",
            age.num_minutes()
        ),
        Hold::PriorPullRefused { check_at } => format!(
            "the station refused the last pull a resource; ask again at {}",
            check_at.format("%Y-%m-%dT%H:%M:%SZ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_jobs::build_pool_runner::{Cli, ObservedPool, Switch};
    use chrono::{DateTime, Utc};

    fn row(switch: Switch) -> RunnerRow {
        RunnerRow {
            pool: "robots:sol".into(),
            account: "codex@algedonic.dev".into(),
            agent: "agent-codex".into(),
            cli: Cli::Codex,
            home: "/work/home/.codex".into(),
            switch,
        }
    }

    fn off() -> Result<(), NotOn> {
        Err(NotOn::SwitchedOff {
            pool: "robots:sol".into(),
        })
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn a_switched_off_row_prints_its_room_and_what_a_tick_would_decide() {
        let plan = Plan {
            pool: Ok(ObservedPool {
                account: "codex@algedonic.dev".into(),
                agent: "agent-codex".into(),
                pool: "robots:sol".into(),
                capacity: 8,
                occupied: 0,
                availability: Availability::Available,
                read_at: at("2026-12-11T15:03:09Z"),
            }),
            feed: Err("0 stations' feeds name build as feeding them, not one".into()),
            draws: Ok("account:openai:codex-1".into()),
            reserved: Ok(2),
            decision: Some(Decision::Hold(Hold::FeedUnread)),
        };
        let text = render(&row(Switch::Off), &off(), &plan);
        assert!(
            text.starts_with(
                "robots:sol  codex@algedonic.dev (agent-codex), switch off\n  robots    at most 2, as the build station reserves\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "  draws     account:openai:codex-1\n  pool      0 of 8 held, ledger read 2026-12-11T15:03:09Z\n"
            ),
            "{text}"
        );
        assert!(text.contains("  feed      UNREAD: 0 stations'"), "{text}");
        assert!(
            text.ends_with("  decision  HOLD: the gates' feed is unread (switched off, so no runner acts on it)\n"),
            "{text}"
        );
    }

    #[test]
    fn a_runners_own_records_are_said_as_they_stand() {
        use boss_jobs::build_pool_plan::PoolIdentity;
        use boss_jobs::build_pool_supervisor::PullJournal;
        let owner = PoolIdentity {
            account: "codex@algedonic.dev",
            agent: "agent-codex",
            pool: "robots:sol",
        };
        let said = |journal, starts: Option<&[u64]>| {
            kept(&Ok(Held {
                journal,
                starts: starts.map(|starts| starts.iter().copied().collect()),
            }))
        };
        assert_eq!(
            said(None, None),
            "  journal   not started\n  ledger    no ledger\n"
        );
        assert_eq!(
            said(Some(None), Some(&[])),
            "  journal   started, with no pull of this pool yet\n  ledger    none started\n"
        );
        assert_eq!(
            said(Some(Some(PullJournal::new(owner))), Some(&[4, 5])),
            "  journal   attempt 0 is settled\n  ledger    starts of 2 attempts kept, the last attempt 5\n"
        );
        assert_eq!(kept(&Err("x".into())), "  records   UNREAD: x\n");
    }

    #[test]
    fn an_unread_pool_is_said_and_a_pull_is_named() {
        let plan = Plan {
            pool: Err(
                "no open work-session of codex@algedonic.dev carries its seat-rest record".into(),
            ),
            feed: Err("x".into()),
            draws: Ok("robots:sol".into()),
            reserved: Ok(3),
            decision: Some(Decision::PullOne),
        };
        let text = render(&row(Switch::On), &Ok(()), &plan);
        assert!(
            text.contains("  pool      UNREAD: no open work-session"),
            "{text}"
        );
        assert!(
            text.contains(
                "  decision  PULL ONE at build (the runner acts on it; this read does not)\n"
            ),
            "{text}"
        );
    }

    /// A row edited `on` here that has not landed is refused by the runner,
    /// so the read never says one acts on it (review c284f71d A2).
    #[test]
    fn a_row_switched_on_only_here_is_said_as_refused() {
        let plan = Plan {
            pool: Err("x".into()),
            feed: Err("x".into()),
            draws: Err("x".into()),
            reserved: Ok(3),
            decision: Some(Decision::PullOne),
        };
        let refused = Err(NotOn::NotLanded {
            pool: "robots:sol".into(),
        });
        let text = render(&row(Switch::On), &refused, &plan);
        assert!(
            text.contains(
                "switch REFUSED: robots:sol's row in this checkout is not the one on the forge's main"
            ),
            "{text}"
        );
        assert!(
            text.ends_with("PULL ONE at build (refused, so no runner acts on it)\n"),
            "{text}"
        );
    }

    /// b261d5c1: with the build station's row unread there is no target,
    /// and the read says so rather than a count of its own.
    #[test]
    fn an_unread_reservation_is_said_and_decides_nothing() {
        let plan = Plan {
            pool: Err("x".into()),
            feed: Err("x".into()),
            draws: Err("two rows".into()),
            reserved: Err("the stations read lists 0 rows for build".into()),
            decision: None,
        };
        let text = render(&row(Switch::Off), &off(), &plan);
        assert!(text.contains("  draws     UNREAD: two rows\n"), "{text}");
        assert!(
            text.contains("  robots    UNREAD: the stations read lists 0 rows for build\n"),
            "{text}"
        );
        assert!(
            text.contains("  decision  NONE: the build station's reservation is unread"),
            "{text}"
        );
    }

    fn request() -> uuid::Uuid {
        uuid::Uuid::from_u128(1)
    }

    /// A base nothing listens on (the discard port): a read sent there
    /// fails, so a test that must not reach a service names this one.
    const UNSERVED: &str = "http://127.0.0.1:9";

    /// The verb asks the receipt door for the request and prints what the
    /// runner would read: an Empty original settles, the door's own 404 is
    /// no selection, and another actor's receipt leaves the hold standing.
    #[tokio::test]
    async fn a_pending_request_prints_what_the_runner_would_settle_it_on() {
        let http = crate::sor_client::machine_client().unwrap();
        let row = row(Switch::Off);
        let empty = serde_json::json!({
            "version": 2, "event_id": uuid::Uuid::from_u128(9), "request_id": request(),
            "actor": "agent-codex", "station": {"name": "build"},
            "outcome": "empty", "check_at": "2026-12-14T23:30:00Z",
        });
        let none = serde_json::json!({"request_id": request(), "receipt": null});
        let step = uuid::Uuid::from_u128(2);
        let job = uuid::Uuid::from_u128(3);
        let refused = serde_json::json!({
            "version": 2, "event_id": uuid::Uuid::from_u128(9), "request_id": request(),
            "actor": "agent-codex", "station": {"name": "build", "empty_recheck_minutes": 5},
            "selected": {"job_id": job, "step_id": step},
            "refused_step": {"id": step, "job_id": job, "status": "ready"},
            "selected_at": "2026-12-14T23:30:00Z", "outcome": "resource-refused",
            "refusal": {"pool": "host:w-1", "reason": "capacity-exhausted", "observed": []},
        });
        for (status, body, said) in [
            (
                "200 OK",
                refused.to_string(),
                "SETTLES: the station refused the claim host:w-1; ask again at 2026-12-14T23:35:00Z",
            ),
            (
                "200 OK",
                empty.to_string(),
                "SETTLES: the station was empty; ask again at 2026-12-14T23:30:00Z",
            ),
            (
                "404 Not Found",
                none.to_string(),
                "NO SELECTION: the station holds nothing under the request, so its pull may be re-sent",
            ),
            (
                "403 Forbidden",
                "selection receipt belongs to another actor".into(),
                "STANDS: the receipt door for 00000000-0000-0000-0000-000000000001 answered 403: \
                 selection receipt belongs to another actor",
            ),
        ] {
            let body: &'static str = Box::leak(body.into_boxed_str());
            let (base, asked) = crate::sor_client::stub::one_response(status, body).await;
            let mut pass = ServedSettle::default();
            let bases = Bases {
                jobs: &base,
                content: UNSERVED,
            };
            let judged = settle(&http, bases, &mut pass, &row, request()).await;
            assert_eq!(settled(&judged), said);
            let asked = asked.await.unwrap().unwrap();
            assert!(
                asked.starts_with(&format!("GET /api/stations/claims/{} ", request())),
                "{asked}"
            );
        }
    }

    /// Review 16acab45 F1: the run's citation exactly as `boss dispatch`
    /// writes it, below and above the size at which `retain_at` keeps the
    /// receipt as a `boss-dispatch-selection-parts-v1` manifest, settles
    /// the pull either way. Above it the verb asks the content service
    /// for the manifest the run cites; below it, nothing more.
    #[tokio::test]
    async fn a_run_citing_what_dispatch_retained_settles_at_either_size() {
        use sha2::{Digest, Sha256};
        let http = crate::sor_client::machine_client().unwrap();
        let row = row(Switch::Off);
        let id = uuid::Uuid::from_u128;
        let (job, step, run, building) = (id(2), id(3), id(4), id(5));
        let largest = crate::attach::largest_file() as usize;
        for (prose, manifest) in [(largest - 4_000, false), (largest + 10, true)] {
            let claimed = serde_json::json!({"id": step, "job_id": job, "status": "active",
                "assignee_id": "agent-codex"});
            let observed = serde_json::json!({"version": 1, "definitions": {"workflows": [
                {"kind": "fixture", "description": "x".repeat(prose)}]}, "open_population": []});
            let original = serde_json::json!({"version": 2, "event_id": id(9),
                "request_id": request(), "actor": "agent-codex", "station": {"name": "build"},
                "selected": {"job_id": job, "step_id": step}, "claimed_step": claimed,
                "owner_consumption_hash": hex::encode(Sha256::digest(
                    boss_core::job::canonical_json_bytes(&observed))),
                "owner_consumption": observed})
            .to_string();
            let content = crate::attach::tests::store().await;
            let input = serde_json::json!({"kind": "agent-run", "metadata": {
                "packet": job, "brief": "ordinary complete START\n", "agent": "agent-test",
                "selected_by": {"next": {"receipt_json": original}}}});
            let kept = crate::dispatch_brief::retain_at(
                &http,
                &content,
                "agent-test",
                &job.to_string(),
                input,
            )
            .await
            .unwrap();
            let mut pass = ServedSettle::default();
            let mut put = |path: String, body: Value| {
                let body = body
                    .as_str()
                    .map_or_else(|| body.to_string(), str::to_owned);
                pass.record(path, Ok(Served { status: 200, body }));
            };
            put(
                format!("/api/stations/claims/{}", request()),
                Value::String(original),
            );
            put(
                format!("/api/jobs/{job}"),
                serde_json::json!({"id": job,
                "steps": [{"id": step, "metadata": {"agent_run": run}}]}),
            );
            put(
                format!("/api/jobs/{run}"),
                serde_json::json!({"id": run, "kind": "agent-run",
                "status": "closed", "metadata": {"agent": "codex@algedonic.dev",
                    "claim_receipt": claimed, "selected_by": kept["metadata"]["selected_by"]},
                "steps": [{"id": building, "spec_slug": "building", "status": "completed"}]}),
            );
            put(
                "/api/agents".into(),
                serde_json::json!({"total": 1, "data": [
                {"id": "agent-codex", "aliases": ["codex@algedonic.dev"]}]}),
            );
            put(
                "/api/claims/capacity".into(),
                serde_json::json!({
                "basis": "current-reservation-ledger", "complete": true,
                "total_claims": 0, "claims": []}),
            );
            // Every door the jobs API serves was recorded above, and no
            // jobs API listens here, so the only read the verb can still
            // make is the file the run cites, on the content service.
            let bases = Bases {
                jobs: UNSERVED,
                content: &content,
            };
            let judged = settle(&http, bases, &mut pass, &row, request()).await;
            assert_eq!(
                settled(&judged),
                format!("SETTLES: agent-run {run} accounts for the claim"),
                "prose {prose}, manifest {manifest}"
            );
            let cited = &kept["metadata"]["selected_by"]["next"]["receipt_json"]["$evidence"];
            let file = cited["file_id"].as_str().unwrap();
            let read = format!("/api/files/{file}");
            assert_eq!(pass.asked(&read), manifest, "prose {prose}");
        }
    }
}
