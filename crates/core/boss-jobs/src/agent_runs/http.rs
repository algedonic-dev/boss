//! Axum routes for the agent-run record.
//!
//! Three reads and one write, all on the jobs API — the one door
//! `boss-api` already reaches, which is why the surface lives here and
//! not in `boss-cybernetics`: a record written somewhere nothing
//! deploys is a record nobody can file.
//!
//! **Every route, the POST included, admits what the cadence surface
//! admits: operator tier** — and the three reads admit the auditor
//! tier besides ([`can_read`]). A caller with no `x-boss-user` header
//! is refused on every route (backlog e84de48e, 2026-09-25): it was
//! once read as a trusted loopback sibling, and a sessionless route
//! through the gateway arrives exactly that way.
//!
//! The two GET paths under `/api/agent-runs` are proxied at the human
//! door (`boss-gateway`, backlog 48bb0200); `/api/agent-rate-card` and
//! the POST are not, so those stay cluster-internal until something
//! needs them from a browser. [`is_trusted`] is therefore the whole
//! authorization story for a browser session reading per-actor spend,
//! which is why it is the thing the tests below pin first.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use boss_policy_client::CurrentUser;

use crate::trust::{can_read, is_trusted};

use super::by_protocol::{ProtocolReading, summarize_by_protocol};
use super::port::{AgentRunError, AgentRunLog};
use super::profile::{ProfileRollup, RunProfile, WorkProfile, rollup};
use super::types::{AgentRun, AgentRunView, NewAgentRun, RunFilter, RunSummary, summarize};

pub struct AgentRunsApiState {
    pub log: Arc<dyn AgentRunLog>,
}

// Who this door admits lives in `crate::trust` (839335b7): this door
// was the first to learn (2026-09-15) that its reads must admit the
// auditor tier the recorded-probe reader carries, and the other four
// operator doors had not — so the predicate pair moved out.

pub fn router(state: AgentRunsApiState) -> Router {
    let shared = Arc::new(state);
    Router::new()
        .route("/api/agent-runs", get(list_runs).post(record_run))
        .route("/api/agent-runs/cost", get(cost))
        .route("/api/agent-runs/profiles", get(profiles))
        .route("/api/agent-runs/{run_id}/profile", put(record_profile))
        .route("/api/agent-rate-card", get(rate_card))
        .with_state(shared)
}

fn err_response(e: AgentRunError) -> Response {
    match e {
        AgentRunError::BadRequest(m) => (StatusCode::BAD_REQUEST, m).into_response(),
        AgentRunError::Storage(m) => (StatusCode::INTERNAL_SERVER_ERROR, m).into_response(),
    }
}

/// Query string for both reads. Mirrors [`RunFilter`] but flat, because
/// a query string has no nesting.
#[derive(Debug, Default, Deserialize)]
pub struct RunQuery {
    #[serde(default)]
    pub job_id: Option<Uuid>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub actor_id: Option<String>,
    #[serde(default)]
    pub since: Option<DateTime<Utc>>,
    #[serde(default)]
    pub limit: Option<i64>,
}

impl From<RunQuery> for RunFilter {
    fn from(q: RunQuery) -> Self {
        RunFilter {
            job_id: q.job_id,
            branch: q.branch,
            actor_id: q.actor_id,
            since: q.since,
            limit: q.limit,
        }
    }
}

/// The listing's page when the caller names none, and the most one
/// listing answers. The Postgres adapter applied both unasked until
/// 2026-09-28, to every read — the cost roll-up's included, which then
/// summed a page (backlog be459ab9). They are the LISTING's bounds, so
/// they live on the listing's route; the store answers what it is
/// asked, as the port says.
const LISTING_PAGE: i64 = 200;
const LISTING_CEILING: i64 = 1000;

/// What a POST answers with.
#[derive(Debug, Serialize)]
pub struct RecordResponse {
    /// `false` means this `run_id` was already held — a retried report.
    pub recorded: bool,
    /// `true` means the held row carried no count and this record took
    /// its place (`port::replaces`); the row's `detail.replaced` says
    /// what it held.
    pub replaced: bool,
    /// The held row with its derived basis — see [`AgentRunView`].
    pub run: AgentRunView,
}

/// What `GET /api/agent-runs/cost` answers with: the roll-up plus the
/// filter it was taken over, so a reader can tell what the number
/// covers. A summary that did not say what it summed is a number
/// someone has to go re-derive.
///
/// `protocols` is the same set read by the protocol each run's packet
/// runs under and by the step it named (backlog 05bf580b, design
/// 091e8034 car 1) — direct spend at recorded prices, with the runs no
/// protocol can claim in explicit buckets. `workflow_kind`, when the
/// caller named one, scoped BOTH: the summary and the reading cover
/// only runs on packets of that kind.
#[derive(Debug, Serialize)]
pub struct CostResponse {
    pub summary: RunSummary,
    pub job_id: Option<Uuid>,
    pub branch: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub workflow_kind: Option<String>,
    pub protocols: ProtocolReading,
}

/// The cost read's own scope, beside [`RunQuery`]: the protocol to read.
/// Its own extractor rather than a `RunQuery` field, because the
/// listing shares `RunQuery` and cannot honour it — a key one route
/// ignored would answer that route's whole set, the defect this read
/// was filed against (an unmatched `workflow_kind` answered every run).
#[derive(Debug, Default, Deserialize)]
pub struct ProtocolScope {
    #[serde(default)]
    pub workflow_kind: Option<String>,
}

async fn list_runs(
    State(state): State<Arc<AgentRunsApiState>>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<RunQuery>,
) -> Response {
    if !can_read(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // The bounds the store used to apply, applied here and only here:
    // the listing's page is unchanged, and the cost roll-up below, which
    // shares the query string, no longer inherits it.
    let filter = RunFilter {
        limit: Some(q.limit.unwrap_or(LISTING_PAGE).clamp(1, LISTING_CEILING)),
        ..q.into()
    };
    let (runs, total) = tokio::join!(state.log.list_runs(&filter), state.log.count_runs(&filter));
    match (runs, total) {
        (Ok(runs), Ok(total)) => Json(RunPage {
            data: runs.into_iter().map(AgentRunView::from).collect(),
            total,
        })
        .into_response(),
        (Err(e), _) | (_, Err(e)) => err_response(e),
    }
}

/// What `GET /api/agent-runs` answers with: one page of runs and how
/// many the filter matches (backlog 11a0998a). It answered the bare
/// array until 2026-09-28, so a reader holding a full page could not
/// tell it from the whole table — the report's slice refused any page
/// of 1000 outright. `{data, total}` is the envelope the other lists on
/// this API answer, and every reader of this one already took `data`.
#[derive(Debug, Serialize)]
pub struct RunPage {
    pub data: Vec<AgentRunView>,
    pub total: u64,
}

async fn record_run(
    State(state): State<Arc<AgentRunsApiState>>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<NewAgentRun>,
) -> Response {
    if !is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Who FILED the record. Unlike the run's own `actor_id`, this is
    // the caller — and an unidentified caller is attributed to the
    // named `platform` automation rather than to a fake human, the same
    // default every other write on this service takes.
    let recorded_by = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    match state.log.record_run(&body, &recorded_by).await {
        Ok(out) => (
            StatusCode::OK,
            Json(RecordResponse {
                recorded: out.recorded,
                replaced: out.replaced,
                run: out.run.into(),
            }),
        )
            .into_response(),
        Err(e) => err_response(e),
    }
}

async fn cost(
    State(state): State<Arc<AgentRunsApiState>>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<RunQuery>,
    Query(scope): Query<ProtocolScope>,
) -> Response {
    if !can_read(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if scope
        .workflow_kind
        .as_deref()
        .is_some_and(|k| k.trim().is_empty())
    {
        return (
            StatusCode::BAD_REQUEST,
            "workflow_kind is blank — name a workflow kind, or leave the key out to read every protocol",
        )
            .into_response();
    }
    let job_id = q.job_id;
    let branch = q.branch.clone();
    let since = q.since;
    let filter: RunFilter = q.into();
    let runs = match state.log.list_runs(&filter).await {
        Ok(runs) => runs,
        Err(e) => return err_response(e),
    };
    // Every packet the set names, read once. A failed read fails the
    // answer: an empty map would put every run in `unknown_job`.
    let job_ids: Vec<Uuid> = runs
        .iter()
        .filter_map(|r| r.run.job_id)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let kinds = match state.log.job_kinds(&job_ids).await {
        Ok(kinds) => kinds,
        Err(e) => return err_response(e),
    };
    let runs: Vec<AgentRun> = match scope.workflow_kind.as_deref() {
        Some(kind) => runs
            .into_iter()
            .filter(|r| {
                r.run
                    .job_id
                    .and_then(|id| kinds.get(&id))
                    .map(String::as_str)
                    == Some(kind)
            })
            .collect(),
        None => runs,
    };
    Json(CostResponse {
        summary: summarize(&runs),
        job_id,
        branch,
        since,
        workflow_kind: scope.workflow_kind,
        protocols: summarize_by_protocol(&runs, &kinds),
    })
    .into_response()
}

/// `GET /api/agent-runs/profiles?since=…[&until=…]` — the window's work
/// profiles and the reading over them (backlog 2f23f4c6). `since` is
/// required: an unbounded read of telemetry is a question nobody asked.
#[derive(Debug, Deserialize)]
pub struct ProfileQuery {
    pub since: DateTime<Utc>,
    #[serde(default)]
    pub until: Option<DateTime<Utc>>,
}

/// What the profiles read answers: the rollup the IT retro ranks, and
/// the rows it was taken over so any number in it can be checked.
#[derive(Debug, Serialize)]
pub struct ProfilesResponse {
    pub rollup: ProfileRollup,
    pub runs: Vec<RunProfile>,
}

async fn profiles(
    State(state): State<Arc<AgentRunsApiState>>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<ProfileQuery>,
) -> Response {
    if !can_read(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // A window edge on the one real clock: telemetry is not a business
    // date, so it does not route through the sim-aware clock port.
    let until = q.until.unwrap_or_else(boss_clock_client::wall_now);
    match state.log.list_profiles(q.since, until).await {
        Ok(runs) => Json(ProfilesResponse {
            rollup: rollup(q.since, until, &runs),
            runs,
        })
        .into_response(),
        Err(e) => err_response(e),
    }
}

/// `PUT /api/agent-runs/{run_id}/profile` — the report's write, the
/// same operator gate as the record's POST. Idempotent: a re-report
/// replaces the reading with the longer transcript's.
async fn record_profile(
    State(state): State<Arc<AgentRunsApiState>>,
    CurrentUser(user): CurrentUser,
    Path(run_id): Path<String>,
    Json(body): Json<WorkProfile>,
) -> Response {
    if !is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state
        .log
        .record_profile(&run_id, &body, boss_clock_client::wall_now())
        .await
    {
        Ok(held) => Json(held).into_response(),
        Err(e) => err_response(e),
    }
}

async fn rate_card(
    State(state): State<Arc<AgentRunsApiState>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if !can_read(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.log.rate_card().await {
        Ok(card) => Json(card).into_response(),
        Err(e) => err_response(e),
    }
}

#[cfg(test)]
mod tests {
    //! The door's trust gate, pinned.
    //!
    //! Until the gateway grew `/api/agent-runs` (backlog 48bb0200) this
    //! surface was reachable only from inside the cluster, and
    //! [`is_trusted`] was the whole authorization story with no test
    //! under it. Now a browser session can arrive here, and what these
    //! rows say — which actor ran, for how long, at what price — is
    //! exactly the kind of read that is worse served than refused. So
    //! the gate gets a test before the door gets traffic.
    //!
    //! Note what is NOT here: a `PolicyClient` call. This surface
    //! consults no policy rule; it admits operator tier (the reads,
    //! the auditor tier too) and refuses everything else. A
    //! guest session is the case that matters, because the gateway
    //! mints one for anyone who asks: it carries `role=audit-readonly`
    //! and `access_tier=user`, so it lands in `a_browser_guest_is_refused`
    //! below and gets a 403.

    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use boss_core::actor::ActorId;
    use boss_policy_client::{AccessTier, User};
    use chrono::Duration;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use crate::agent_runs::{InMemoryAgentRuns, RateCardRow, RunOutcome, TokenUsage};

    /// Every read on this router, so a new one cannot be added without
    /// a decision about who may call it.
    const READS: &[&str] = &[
        "/api/agent-runs",
        "/api/agent-runs/cost",
        "/api/agent-runs/profiles?since=2026-09-01T00:00:00Z",
        "/api/agent-rate-card",
    ];

    fn card() -> Vec<RateCardRow> {
        vec![RateCardRow {
            model: "opus-5[1m]".into(),
            input_usd_micros_per_mtok: 5_000_000,
            output_usd_micros_per_mtok: 25_000_000,
            note: "Claude Opus 5, 1M context".into(),
            // The live row's declared ratio (design 91a9bfe7), so
            // these tests see the shape the surface actually serves: a
            // total-only run, priced at the blend, saying so.
            blended_input_share_ppm: Some(875_000),
            cache_read_usd_micros_per_mtok: None,
            cache_write_usd_micros_per_mtok: None,
            cache_write_one_hour: None,
        }]
    }

    /// One run, shaped like the rows the live surface actually holds on
    /// 2026-09-11: an agent actor, a branch, and a bare total because
    /// the harness reports no input/output split.
    fn a_run() -> NewAgentRun {
        let finished = chrono::DateTime::parse_from_rfc3339("2026-09-10T15:06:40Z")
            .expect("fixture timestamp parses")
            .with_timezone(&Utc);
        NewAgentRun {
            run_id: "2026-09-10-branch-sweep".into(),
            actor_id: ActorId::Agent {
                mode: "claude".into(),
                model: "opus-5[1m]".into(),
            },
            started_at: finished - Duration::minutes(11),
            finished_at: finished,
            outcome: RunOutcome::Success,
            error: None,
            model: None,
            tokens: TokenUsage::TotalOnly { total: 134_392 },
            tool_calls: 70,
            job_id: None,
            branch: Some("fix/the-branch-sweep-inspects-every-landed-car".into()),
            detail: serde_json::Value::Null,
        }
    }

    async fn app() -> Router {
        // The registry's one live row, as 20260915212644 seeds it.
        let log =
            InMemoryAgentRuns::new(card()).with_registered_agent("agent-claude", "opus-5[1m]");
        log.record_run(&a_run(), &ActorId::Automation("platform".into()))
            .await
            .expect("the fixture run records");
        router(AgentRunsApiState { log: Arc::new(log) })
    }

    async fn post(
        path: &str,
        body: serde_json::Value,
        user: Option<String>,
    ) -> (StatusCode, String) {
        let mut req = Request::post(path).header("content-type", "application/json");
        if let Some(u) = user {
            req = req.header("x-boss-user", u);
        }
        let resp = (app().await)
            .oneshot(
                req.body(Body::from(body.to_string()))
                    .expect("request builds"),
            )
            .await
            .expect("the router answers");
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("body collects")
            .to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn header(role: &str, tier: AccessTier) -> String {
        serde_json::to_string(&User {
            id: "someone".into(),
            role: role.into(),
            access_tier: tier,
            territory_account_ids: Vec::new(),
            direct_report_ids: Vec::new(),
            department: None,
        })
        .expect("the user header serializes")
    }

    async fn get(path: &str, user: Option<String>) -> (StatusCode, String) {
        let mut req = Request::get(path);
        if let Some(u) = user {
            req = req.header("x-boss-user", u);
        }
        let resp = (app().await)
            .oneshot(req.body(Body::empty()).expect("request builds"))
            .await
            .expect("the router answers");
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("body collects")
            .to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn an_operator_reads_every_surface() {
        for path in READS {
            let (status, body) =
                get(path, Some(header("platform-admin", AccessTier::Operator))).await;
            assert_eq!(status, StatusCode::OK, "`{path}`: {body}");
        }
    }

    /// The leak this door exists to refuse. A guest session is what the
    /// gateway hands anyone who asks (`POST /api/auth/guest`), and it
    /// arrives here as `audit-readonly` at user tier — NOT as the
    /// `guest` role, which the extractor makes of a request with no
    /// header at all (refused too, `a_headerless_caller_is_refused`).
    /// `audit-readonly` holds Read at `Scope::All` on every resource the policy defaults declare, and per-actor spend is not
    /// one of them; whether it should be is a privilege decision, and
    /// until it is made the answer is 403 rather than the rows.
    #[tokio::test]
    async fn a_browser_guest_is_refused() {
        for path in READS {
            let (status, body) = get(path, Some(header("audit-readonly", AccessTier::User))).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "`{path}` served per-actor cost to a guest session: {body}"
            );
            assert!(
                !body.contains("opus-5"),
                "`{path}` leaked a row body to a refused caller: {body}"
            );
        }
    }

    /// The recorded-probe reader (boss-cli prove.rs, the unattended door:
    /// role `audit-readonly`, tier `auditor`) reads every surface and
    /// writes none — the same door `/api/events/*` already opens to
    /// that tier. Found 2026-09-15 by rehearsing this car's probe:
    /// `boss-sor-read /api/agent-runs` answered 403, so no car could
    /// ever prove a claim about a run through the one reader a probe
    /// is allowed to use.
    #[tokio::test]
    async fn the_probe_reader_reads_every_surface_and_cannot_write() {
        let auditor = header("audit-readonly", AccessTier::Auditor);
        for path in READS {
            let (status, body) = get(path, Some(auditor.clone())).await;
            assert_eq!(status, StatusCode::OK, "`{path}`: {body}");
        }
        let (status, body) = post(
            "/api/agent-runs",
            serde_json::json!({
                "run_id": "run-auditor",
                "actor_id": "agent-claude",
                "started_at": "2026-09-15T22:00:00Z",
                "finished_at": "2026-09-15T22:10:00Z",
                "outcome": "success",
                "total_tokens": 1
            }),
            Some(auditor),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "an auditor is a reader; the record is written by operators: {body}"
        );
    }

    #[tokio::test]
    async fn a_user_tier_employee_is_refused() {
        for path in READS {
            let (status, body) = get(path, Some(header("member", AccessTier::User))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "`{path}`: {body}");
        }
    }

    /// A header-less caller is refused (backlog e84de48e, David
    /// 2026-09-25). It used to be read as a loopback sibling, on the
    /// belief that the gateway injects `x-boss-user` for everything
    /// from outside; it sets the header only inside a session, so a
    /// sessionless route arrived here headerless and read per-actor
    /// spend. Every sibling signs as its own automation now.
    #[tokio::test]
    async fn a_headerless_caller_is_refused() {
        for path in READS {
            let (status, body) = get(path, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "`{path}`: {body}");
        }
    }

    /// The shape a reader gets off the list — the fields the Crew Board
    /// went looking for and could not reach.
    #[tokio::test]
    async fn the_list_carries_actor_branch_and_the_priced_total() {
        let (status, body) = get(
            "/api/agent-runs",
            Some(header("platform-admin", AccessTier::Operator)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let rows: serde_json::Value = serde_json::from_str(&body).expect("the list is JSON");
        let row = &rows["data"][0];
        assert_eq!(row["actor_id"], "claude:opus-5[1m]");
        assert_eq!(
            row["branch"],
            "fix/the-branch-sweep-inspects-every-landed-car"
        );
        assert_eq!(row["total_tokens"], 134_392);
        // The model is its own key on every row the list serves — this
        // one resolved out of the legacy colon form at record time.
        assert_eq!(row["model"], "opus-5[1m]", "body: {body}");
        // A bare total IS priced now, at the model's declared blend
        // (design 91a9bfe7): 134,392 tokens at $7.50/MTok. Until
        // 2026-09-20 this row read null, which is how 83 of 85 recorded
        // runs came to carry no cost at all. The figure is an estimate
        // and the record says so — the basis is derived from the two
        // fields on this very row, `input_tokens` null beside a
        // `usd_micros` that is not, and the roll-up at
        // `/api/agent-runs/cost` carries it as a word.
        assert_eq!(row["usd_micros"], 1_007_940, "body: {body}");
        assert_eq!(row["priced_by"], "opus-5[1m]", "body: {body}");
        assert!(row["input_tokens"].is_null(), "body: {body}");
        // And the row SAYS so, as the roll-up does (backlog 93fdb119):
        // until this key rode on the row, a per-row surface could tell
        // blended from measured only by re-deriving the server's rule
        // from `input_tokens` and `usd_micros` itself.
        assert_eq!(row["pricing_basis"], "blended", "body: {body}");
    }

    /// A PAGE SAYS WHAT IT IS A PAGE OF (backlog 11a0998a). The listing
    /// answered a bare array, so a reader holding 1000 rows could not
    /// tell the whole table from its newest page — the report's slice
    /// had to refuse any full page outright. It answers `{data, total}`
    /// now, the envelope every other list on this API answers: `total`
    /// is every run the filter matches, whatever `limit` kept.
    #[tokio::test]
    async fn the_list_answers_its_page_and_the_total_the_filter_matches() {
        let log =
            InMemoryAgentRuns::new(card()).with_registered_agent("agent-claude", "opus-5[1m]");
        let later = NewAgentRun {
            run_id: "2026-09-10-a-later-run".into(),
            finished_at: a_run().finished_at + Duration::minutes(5),
            ..a_run()
        };
        for run in [a_run(), later] {
            log.record_run(&run, &ActorId::Automation("platform".into()))
                .await
                .expect("the fixture run records");
        }
        let app = router(AgentRunsApiState { log: Arc::new(log) });
        let read = |path: &'static str| {
            let app = app.clone();
            async move {
                let resp = app
                    .oneshot(
                        Request::get(path)
                            .header(
                                "x-boss-user",
                                header("platform-admin", AccessTier::Operator),
                            )
                            .body(Body::empty())
                            .expect("request builds"),
                    )
                    .await
                    .expect("the router answers");
                assert_eq!(resp.status(), StatusCode::OK);
                let bytes = resp
                    .into_body()
                    .collect()
                    .await
                    .expect("body collects")
                    .to_bytes();
                serde_json::from_slice::<serde_json::Value>(&bytes).expect("the list is JSON")
            }
        };

        let page = read("/api/agent-runs?limit=1").await;
        assert_eq!(page["total"], 2, "{page}");
        let rows = page["data"].as_array().expect("the rows ride `data`");
        assert_eq!(rows.len(), 1, "{page}");
        assert_eq!(rows[0]["run_id"], "2026-09-10-a-later-run", "newest first");

        let whole = read("/api/agent-runs").await;
        assert_eq!(whole["total"], 2, "{whole}");
        assert_eq!(whole["data"].as_array().map(Vec::len), Some(2));

        // The total is the FILTER's, not the table's.
        let narrow = read("/api/agent-runs?branch=no-such-branch").await;
        assert_eq!(narrow["total"], 0, "{narrow}");
        assert_eq!(narrow["data"], serde_json::json!([]));
    }

    /// The POST's answer is a single run too, and a caller reading it
    /// (`boss dispatch --report`) must be able to take the basis off it
    /// rather than recompute it. All three answers, from one rule: a
    /// measured split, a blend, and no figure at all — which is `null`,
    /// never `split`, because there is no number to describe.
    #[tokio::test]
    async fn a_recorded_run_names_the_basis_of_its_own_figure() {
        let user = Some(header("platform-admin", AccessTier::Operator));
        let report = |run_id: &str, model: &str, tokens: serde_json::Value| {
            let mut body = serde_json::json!({
                "run_id": run_id,
                "actor_id": "agent-claude",
                "model": model,
                "started_at": "2026-09-15T22:00:00Z",
                "finished_at": "2026-09-15T22:10:00Z",
                "outcome": "success",
            });
            if let (Some(obj), Some(t)) = (body.as_object_mut(), tokens.as_object()) {
                obj.extend(t.clone());
            }
            body
        };
        let cases = [
            (
                report(
                    "run-split",
                    "opus-5[1m]",
                    serde_json::json!({"input_tokens": 1000, "output_tokens": 200}),
                ),
                serde_json::json!("split"),
            ),
            (
                report(
                    "run-blend",
                    "opus-5[1m]",
                    serde_json::json!({"total_tokens": 1000}),
                ),
                serde_json::json!("blended"),
            ),
            (
                report(
                    "run-unpriced",
                    "a-model-no-card-row-covers",
                    serde_json::json!({"input_tokens": 1000, "output_tokens": 200}),
                ),
                serde_json::Value::Null,
            ),
        ];
        for (body, want) in cases {
            let (status, out) = post("/api/agent-runs", body, user.clone()).await;
            assert_eq!(status, StatusCode::OK, "body: {out}");
            let out: serde_json::Value = serde_json::from_str(&out).expect("JSON");
            let run = &out["run"];
            assert!(
                run.as_object()
                    .is_some_and(|o| o.contains_key("pricing_basis")),
                "the key is always present, null included: {out}"
            );
            assert_eq!(run["pricing_basis"], want, "{out}");
        }
    }

    /// The roll-up a surface reads, saying what its figure rests on.
    #[tokio::test]
    async fn the_cost_roll_up_names_the_basis_beside_the_figure() {
        let (status, body) = get(
            "/api/agent-runs/cost",
            Some(header("platform-admin", AccessTier::Operator)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let out: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        let summary = &out["summary"];
        assert_eq!(summary["usd_micros"], 1_007_940, "body: {body}");
        assert_eq!(
            summary["pricing_basis"], "blended",
            "a figure from a total must not read as a measurement: {body}"
        );
        assert_eq!(summary["blended_runs"], 1, "body: {body}");
        assert_eq!(summary["by_model"][0]["pricing_basis"], "blended");
    }

    /// The shape the design decided (6fda05ae): a registered agent's
    /// id, model-free, with the model a fact about the run — from the
    /// body when it says, from the agent row's default when it does
    /// not. Posted through the door, read back off the answer.
    #[tokio::test]
    async fn a_registered_agents_report_carries_its_model_or_takes_the_default() {
        let user = Some(header("platform-admin", AccessTier::Operator));
        let report = |run_id: &str, model: Option<&str>| {
            serde_json::json!({
                "run_id": run_id,
                "actor_id": "agent-claude",
                "model": model,
                "started_at": "2026-09-15T22:00:00Z",
                "finished_at": "2026-09-15T22:10:00Z",
                "outcome": "success",
                "total_tokens": 1000,
                "tool_calls": 1
            })
        };

        let (status, body) = post(
            "/api/agent-runs",
            report("run-says", Some("haiku-4-5")),
            user.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let out: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(out["run"]["actor_id"], "agent-claude");
        assert_eq!(
            out["run"]["model"], "haiku-4-5",
            "the report's own word: {body}"
        );

        let (status, body) = post("/api/agent-runs", report("run-silent", None), user).await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let out: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(
            out["run"]["model"], "opus-5[1m]",
            "the agent row's default: {body}"
        );
    }

    /// A registered id no `agents` row backs, reporting no model, is a
    /// 400 that names both fixes — not a row with a NULL model.
    #[tokio::test]
    async fn an_unregistered_agents_silent_report_is_refused_naming_the_fixes() {
        let (status, body) = post(
            "/api/agent-runs",
            serde_json::json!({
                "run_id": "run-nobody",
                "actor_id": "agent-nobody",
                "started_at": "2026-09-15T22:00:00Z",
                "finished_at": "2026-09-15T22:10:00Z",
                "outcome": "success",
                "total_tokens": 1000
            }),
            Some(header("platform-admin", AccessTier::Operator)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
        assert!(body.contains("agent-nobody"), "{body}");
        assert!(body.contains("register the agent"), "{body}");
    }

    /// The roll-up a cost surface would read. It already groups by
    /// model and by branch; `by_actor` is absent on purpose — every
    /// live row is one actor (`agent-claude`, or its colon-form
    /// spelling on older rows), so an actor grouping would be one
    /// bucket, and `actor_id` is a filter parameter on the list for
    /// the narrower question. The model bucket reads the run's own
    /// `model` column since design 6fda05ae.
    #[tokio::test]
    async fn the_cost_read_names_the_filter_it_summed() {
        let (status, body) = get(
            "/api/agent-runs/cost?branch=fix/the-branch-sweep-inspects-every-landed-car",
            Some(header("platform-admin", AccessTier::Operator)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let out: serde_json::Value = serde_json::from_str(&body).expect("the cost read is JSON");
        assert_eq!(
            out["branch"], "fix/the-branch-sweep-inspects-every-landed-car",
            "a summary must say what it summed: {body}"
        );
        assert_eq!(out["summary"]["runs"], 1);
        assert_eq!(out["summary"]["by_model"][0]["key"], "opus-5[1m]");
        assert!(out["summary"].get("by_actor").is_none(), "body: {body}");
    }

    /// An over-cap run is RECORDED and carries its budget reading
    /// (backlog e6b2066f). Until then it answered 409 and left no row,
    /// and once runs are priced from what they consumed that refusal
    /// would have dropped real spend from the record; David's direction
    /// is that a budget is a signal, not a limit. Through the door, so
    /// the wire shape is what is pinned: a caller reads `budget.kind`
    /// off the run either way.
    #[tokio::test]
    async fn an_over_cap_run_is_recorded_carrying_its_deny_reading() {
        // A cap of zero is a declared cap: the agent is switched off.
        let log = InMemoryAgentRuns::new(card()).with_budgeted_agent(
            "agent-claude",
            "opus-5[1m]",
            boss_core::agent::AgentCaps {
                hourly_budget_usd_micros: Some(0),
            },
        );
        let app = router(AgentRunsApiState { log: Arc::new(log) });
        let req = Request::post("/api/agent-runs")
            .header("content-type", "application/json")
            .header(
                "x-boss-user",
                header("platform-admin", AccessTier::Operator),
            )
            .body(Body::from(
                serde_json::json!({
                    "run_id": "run-refused",
                    "actor_id": "agent-claude",
                    "started_at": "2026-09-15T22:00:00Z",
                    "finished_at": "2026-09-15T22:10:00Z",
                    "outcome": "success",
                    "input_tokens": 900,
                    "output_tokens": 100
                })
                .to_string(),
            ))
            .expect("request builds");
        let resp = app.oneshot(req).await.expect("the router answers");
        let status = resp.status();
        let body = String::from_utf8_lossy(
            &resp
                .into_body()
                .collect()
                .await
                .expect("body collects")
                .to_bytes(),
        )
        .into_owned();
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let out: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(out["recorded"], true, "body: {body}");
        assert_eq!(out["run"]["budget"]["kind"], "deny", "body: {body}");
        assert!(
            out["run"]["budget"]["reason"]
                .as_str()
                .is_some_and(|r| r.contains("0 of 0")),
            "body: {body}"
        );
    }

    /// The unbudgeted case is the live one (agent-claude, both caps
    /// NULL): the run is admitted and the answer says so, with nothing
    /// to count down.
    #[tokio::test]
    async fn an_admitted_run_answers_with_its_decision() {
        let (status, body) = post(
            "/api/agent-runs",
            serde_json::json!({
                "run_id": "run-admitted",
                "actor_id": "agent-claude",
                "started_at": "2026-09-15T22:00:00Z",
                "finished_at": "2026-09-15T22:10:00Z",
                "outcome": "success",
                "total_tokens": 1000
            }),
            Some(header("platform-admin", AccessTier::Operator)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let out: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(out["run"]["budget"]["kind"], "allow", "body: {body}");
        assert!(
            out["run"]["budget"]["remaining_usd_micros"].is_null(),
            "no cap declared: {body}"
        );
    }

    /// `actor_id` is the filter the `(actor_id, finished_at)` index was
    /// built for, and the reason the raw rows answer "what is this
    /// actor building and what did it cost" without a new grouping.
    #[tokio::test]
    async fn the_list_filters_by_actor() {
        let user = Some(header("platform-admin", AccessTier::Operator));
        let (_, mine) = get("/api/agent-runs?actor_id=claude:opus-5[1m]", user.clone()).await;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&mine).expect("JSON")["data"]
                .as_array()
                .map(Vec::len),
            Some(1),
            "body: {mine}"
        );
        let (_, theirs) = get("/api/agent-runs?actor_id=claude:haiku-4-5", user).await;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&theirs).expect("JSON")["data"]
                .as_array()
                .map(Vec::len),
            Some(0),
            "body: {theirs}"
        );
    }

    /// THE PROFILE DOOR (backlog 2f23f4c6): the report PUTs a run's work
    /// profile, the retro GETs the window's reading. Operator-gated like
    /// the record's POST; a window that holds nothing is refused rather
    /// than answered with an empty week.
    #[tokio::test]
    async fn a_profile_is_put_by_an_operator_and_read_back_in_the_weeks_reading() {
        let log = Arc::new(InMemoryAgentRuns::new(card()));
        let app = router(AgentRunsApiState { log: log.clone() });
        let operator = header("platform-admin", AccessTier::Operator);
        let profile = serde_json::json!({
            "tool_calls": 3,
            "by_class": {
                "search_read": {"calls": 2, "wall_ms": 40, "result_bytes": 900},
                "build_test": {"calls": 0, "wall_ms": 0, "result_bytes": 0},
                "edit": {"calls": 1, "wall_ms": 10, "result_bytes": 100},
                "other": {"calls": 0, "wall_ms": 0, "result_bytes": 0}
            },
            "calls_before_first_edit": 2,
            "searches": 2,
            "empty_searches": 1,
            "top_files_read": [{"path": "crates/a.rs", "reads": 2}]
        });
        let put = |user: Option<String>| {
            let mut req = Request::put("/api/agent-runs/run-1/profile")
                .header("content-type", "application/json");
            if let Some(u) = user {
                req = req.header("x-boss-user", u);
            }
            req.body(Body::from(profile.to_string()))
                .expect("request builds")
        };
        let guest = header("audit-readonly", AccessTier::User);
        let refused = app.clone().oneshot(put(Some(guest))).await.unwrap();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let refused = app.clone().oneshot(put(None)).await.unwrap();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "headerless");

        let ok = app
            .clone()
            .oneshot(put(Some(operator.clone())))
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);

        let read = |path: &str| {
            Request::get(path)
                .header("x-boss-user", operator.clone())
                .body(Body::empty())
                .expect("request builds")
        };
        let resp = app
            .clone()
            .oneshot(read("/api/agent-runs/profiles?since=2020-01-01T00:00:00Z"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes())
                .expect("JSON");
        assert_eq!(body["rollup"]["runs"], 1, "{body}");
        assert_eq!(
            body["rollup"]["largest_time_share"], "search_read",
            "{body}"
        );
        assert_eq!(body["rollup"]["empty_search_share_pct"], 50.0, "{body}");
        assert_eq!(body["runs"][0]["run_id"], "run-1", "{body}");
        assert_eq!(
            body["runs"][0]["profile"]["top_files_read"][0]["path"], "crates/a.rs",
            "{body}"
        );

        let resp = app
            .oneshot(read(
                "/api/agent-runs/profiles?since=2026-09-02T00:00:00Z&until=2026-09-01T00:00:00Z",
            ))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "a window that holds nothing"
        );
    }

    /// The listing pages; the roll-up sums everything its filter keeps
    /// (backlog be459ab9). Until 2026-09-28 the Postgres adapter chose
    /// the page — 200 when no limit was asked for — and so capped the
    /// roll-up too: live, `/api/agent-runs/cost` answered `runs: 200`
    /// while `?limit=1000` listed 1000. The page is this door's choice
    /// now and the store answers what it is asked, so the two routes
    /// part here, on a store one run past the page.
    #[tokio::test]
    async fn the_listing_pages_and_the_cost_roll_up_sums_every_run() {
        let log = InMemoryAgentRuns::new(card());
        let past_the_page = LISTING_PAGE + 1;
        for i in 0..past_the_page {
            let run = NewAgentRun {
                run_id: format!("run-{i:03}"),
                finished_at: a_run().finished_at + Duration::seconds(i),
                ..a_run()
            };
            log.record_run(&run, &ActorId::Automation("platform".into()))
                .await
                .expect("records");
        }
        let app = router(AgentRunsApiState { log: Arc::new(log) });
        let operator = header("platform-admin", AccessTier::Operator);
        let read = |path: &str| {
            Request::get(path)
                .header("x-boss-user", operator.clone())
                .body(Body::empty())
                .expect("request builds")
        };
        let body = |resp: Response| async move {
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<serde_json::Value>(&bytes).expect("JSON")
        };

        let listed = body(app.clone().oneshot(read("/api/agent-runs")).await.unwrap()).await;
        assert_eq!(
            listed["data"].as_array().map(Vec::len),
            Some(usize::try_from(LISTING_PAGE).unwrap()),
            "the listing's page"
        );
        assert_eq!(
            listed["total"], past_the_page,
            "and the page says it is one (backlog 11a0998a)"
        );
        let listed = body(
            app.clone()
                .oneshot(read("/api/agent-runs?limit=5000"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            listed["data"].as_array().map(Vec::len),
            Some(usize::try_from(past_the_page).unwrap()),
            "a page asked for under the ceiling"
        );

        let cost = body(app.oneshot(read("/api/agent-runs/cost")).await.unwrap()).await;
        assert_eq!(
            cost["summary"]["runs"], past_the_page,
            "the roll-up counts every run, not a page of them"
        );
    }

    // -- the per-protocol reading (backlog 05bf580b, design 091e8034) --

    const BACKLOG: Uuid = Uuid::from_u128(0x05bf_580b_0000_4000_8000_0000_0000_0011);
    const DESIGN: Uuid = Uuid::from_u128(0x05bf_580b_0000_4000_8000_0000_0000_0012);
    const GONE: Uuid = Uuid::from_u128(0x05bf_580b_0000_4000_8000_0000_0000_0013);

    /// A run of the fixture's shape on packet `job` at `step`.
    fn on(id: &str, job: Option<Uuid>, step: Option<&str>) -> NewAgentRun {
        NewAgentRun {
            run_id: id.into(),
            job_id: job,
            detail: match step {
                Some(s) => serde_json::json!({ "step": s }),
                None => serde_json::json!({}),
            },
            ..a_run()
        }
    }

    fn two_protocols() -> InMemoryAgentRuns {
        InMemoryAgentRuns::new(card())
            .with_job_kind(BACKLOG, "backlog-item")
            .with_job_kind(DESIGN, "design-doc")
    }

    async fn read_cost(
        log: InMemoryAgentRuns,
        runs: &[NewAgentRun],
        path: &str,
    ) -> (StatusCode, String) {
        for run in runs {
            log.record_run(run, &ActorId::Automation("platform".into()))
                .await
                .expect("records");
        }
        let resp = router(AgentRunsApiState { log: Arc::new(log) })
            .oneshot(
                Request::get(path)
                    .header(
                        "x-boss-user",
                        header("platform-admin", AccessTier::Operator),
                    )
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("the router answers");
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn json(body: &str) -> serde_json::Value {
        serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
    }

    fn protocol<'a>(cost: &'a serde_json::Value, kind: &str) -> &'a serde_json::Value {
        cost["protocols"]["by_protocol"]
            .as_array()
            .and_then(|ps| ps.iter().find(|p| p["workflow_kind"] == kind))
            .unwrap_or_else(|| panic!("no bucket for {kind}: {cost}"))
    }

    fn step_runs(protocol: &serde_json::Value, slug: &str) -> serde_json::Value {
        protocol["by_step"]
            .as_array()
            .and_then(|ss| ss.iter().find(|s| s["key"] == slug))
            .map(|s| s["runs"].clone())
            .unwrap_or(serde_json::Value::Null)
    }

    /// The reading the efficiency signal asked for: spend by the
    /// protocol each run's packet runs under, and by the step it named,
    /// with the runs no protocol can claim in buckets of their own.
    #[tokio::test]
    async fn the_cost_read_groups_spend_by_protocol_and_step() {
        let runs = [
            on("b1", Some(BACKLOG), Some("build")),
            on("b2", Some(BACKLOG), Some("build")),
            on("b3", Some(BACKLOG), Some("triage")),
            on("b4", Some(BACKLOG), None),
            on("d1", Some(DESIGN), Some("review")),
            on("loose", None, Some("build")),
            on("gone", Some(GONE), Some("build")),
        ];
        let (status, body) = read_cost(two_protocols(), &runs, "/api/agent-runs/cost").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let cost = json(&body);

        let backlog = protocol(&cost, "backlog-item");
        assert_eq!(backlog["spend"]["runs"], 4);
        assert_eq!(step_runs(backlog, "build"), 2);
        assert_eq!(step_runs(backlog, "triage"), 1);
        assert_eq!(backlog["no_step"]["runs"], 1);
        assert!(
            backlog["spend"]["usd_micros"].is_u64(),
            "recorded prices sum: {backlog}"
        );
        assert_eq!(step_runs(protocol(&cost, "design-doc"), "review"), 1);
        assert_eq!(cost["protocols"]["no_job"]["runs"], 1);
        assert_eq!(cost["protocols"]["unknown_job"]["runs"], 1);
        assert_eq!(cost["summary"]["runs"], 7, "the whole set, as before");
        assert!(cost["workflow_kind"].is_null(), "unscoped, and says so");
    }

    /// The defect the design measured: `?workflow_kind=` matched nothing
    /// and was ignored, so an unmatched kind answered every run. It now
    /// scopes the summary and the reading alike, says what it scoped,
    /// and a kind no packet runs under answers zero.
    #[tokio::test]
    async fn workflow_kind_scopes_the_read_and_an_unmatched_kind_answers_nothing() {
        let runs = [
            on("b1", Some(BACKLOG), Some("build")),
            on("d1", Some(DESIGN), Some("review")),
            on("loose", None, Some("build")),
        ];
        let (status, body) = read_cost(
            two_protocols(),
            &runs,
            "/api/agent-runs/cost?workflow_kind=backlog-item",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let cost = json(&body);
        assert_eq!(cost["workflow_kind"], "backlog-item");
        assert_eq!(cost["summary"]["runs"], 1);
        assert_eq!(
            cost["protocols"]["by_protocol"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(protocol(&cost, "backlog-item")["spend"]["runs"], 1);
        assert_eq!(cost["protocols"]["no_job"]["runs"], 0);

        let (status, body) = read_cost(
            two_protocols(),
            &runs,
            "/api/agent-runs/cost?workflow_kind=no-such-protocol",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body)["summary"]["runs"],
            0,
            "an unmatched kind is not ignored"
        );

        let (status, _) = read_cost(
            two_protocols(),
            &runs,
            "/api/agent-runs/cost?workflow_kind=%20",
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a blank kind names nothing"
        );
    }

    /// A failed jobs read is a failed answer, not an empty map that
    /// would read as every run unattributed.
    #[tokio::test]
    async fn a_failed_jobs_read_fails_the_cost_read() {
        let runs = [on("b1", Some(BACKLOG), Some("build"))];
        let log = two_protocols().with_unreadable_jobs();
        let (status, body) = read_cost(log, &runs, "/api/agent-runs/cost").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    }

    /// The reading covers the whole window, not a listing page of it.
    #[tokio::test]
    async fn the_protocol_reading_counts_runs_beyond_a_listing_page() {
        let past_the_page = LISTING_PAGE + 1;
        let runs: Vec<NewAgentRun> = (0..past_the_page)
            .map(|i| NewAgentRun {
                finished_at: a_run().finished_at + Duration::seconds(i),
                ..on(&format!("run-{i:03}"), Some(BACKLOG), Some("build"))
            })
            .collect();
        let (status, body) = read_cost(two_protocols(), &runs, "/api/agent-runs/cost").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let cost = json(&body);
        assert_eq!(
            protocol(&cost, "backlog-item")["spend"]["runs"],
            past_the_page
        );
    }
}
