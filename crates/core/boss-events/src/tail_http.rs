//! Audit-log tail HTTP endpoint — the read surface for `audit_log`.
//!
//! Writers (every service's `PgAuditWriter`) insert rows; this router
//! serves recent-first reads with filters on source, kind, actor, and
//! time window. Intended home: the CTO surface at `/cto/events`, where an
//! operator can watch the event stream flow in ~real time.
//!
//! Access: Operator tier, Auditor tier, or role ∈ {ceo, cto}.
//! Everybody else gets 403. The log carries every domain payload
//! including HR + financial events, so it's locked down harder than a
//! domain-specific admin view. Role-based fallback exists so the CTO
//! can watch the tail from a normal session without needing a
//! FIDO-elevated cookie just to glance at the feed.
//!
//! This router lives in boss-events (not a domain crate) because the
//! audit_log is cross-cutting. It's mounted in `boss-people-api` for
//! convenience — people-api already owns the Postgres pool and the
//! admin-side routers. The gateway's `/api/events/{*rest}` proxy
//! points at people-api's port.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use boss_policy_client::AccessTier;
use boss_policy_client::CurrentUser;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Row};
use uuid::Uuid;

#[derive(Clone)]
pub struct AuditTailState {
    pub pool: Arc<PgPool>,
    pub role_guards: Option<Arc<boss_policy_client::role_guard::RoleGuardReporter>>,
}

pub fn audit_tail_router(pool: PgPool) -> Router {
    audit_tail_router_with_reports(pool, None)
}

pub fn audit_tail_router_with_reports(
    pool: PgPool,
    role_guards: Option<Arc<boss_policy_client::role_guard::RoleGuardReporter>>,
) -> Router {
    let state = AuditTailState {
        pool: Arc::new(pool),
        role_guards,
    };
    Router::new()
        .route("/api/events/health", get(events_health))
        .route("/api/events/stats", get(stats))
        .route("/api/events/tail", get(tail))
        .route("/api/events/stream", get(stream))
        // Operator-on-demand export. Streams matching audit_log
        // rows as JSON Lines (one event per line) with a
        // Content-Disposition: attachment so the browser
        // downloads it as a file. Same filters as tail, higher
        // cap (50,000 rows), no SSE — straight HTTP body.
        .route("/api/events/export", get(export))
        // Public companion to /api/events/tail — no auth, restricted
        // to a curated demo-friendly topic set, smaller cap.
        // Powers the public landing page's right-rail event tail. The
        // gateway proxies this unauth so visitors see a window
        // into what the operating company is doing right now.
        .route("/api/events/public-tail", get(public_tail))
        .with_state(state)
}

/// Compare only the captured caller at the existing privileged read door.
/// Reporting returns the original decision and performs no candidate log read.
pub fn observed_audit_read(
    user: &boss_policy_client::User,
    reporter: Option<&boss_policy_client::role_guard::RoleGuardReporter>,
    site: &str,
) -> bool {
    let original = matches!(user.access_tier, AccessTier::Operator | AccessTier::Auditor)
        || boss_core::roles::has_global_read(&user.role);
    reporter.map_or(original, |reporter| {
        reporter.observe_captured(site, "admission", user, original, |candidate| {
            Some(
                matches!(
                    candidate.access_tier,
                    AccessTier::Operator | AccessTier::Auditor
                ) || boss_core::roles::has_global_read(&candidate.role),
            )
        })
    })
}

/// One row of the audit_log returned to the client. Payload is the
/// raw JSONB — callers decide how to render it.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct AuditEntry {
    pub event_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub source: String,
    pub kind: String,
    pub payload: serde_json::Value,
}

/// Liveness probe — used by the launcher's readiness wait + IT Monitoring
/// page to confirm the service is reachable. No auth gate.
/// How big the log is and how fast it grows (168b3f25). David,
/// 2026-09-02: "We need size and growth stats on audit log to make
/// sure it isn't growing unsustainably." Until now the only size
/// reading was `total_rows` inside the nightly integrity checker's
/// pod log — a number nobody reads is a number nobody has. All its
/// queries see the same snapshot of the log. The per-day buckets
/// and top kinds cover the last 30 days, which is the horizon a trend
/// needs and cheap enough to answer on demand.
///
/// Every window is anchored at the log's OWN newest row, not the wall
/// clock (no-wallclock): "last 24h" is the day before the newest event.
/// For a live log the two are the same instant; for a quiet or
/// replayed one this is the honest reading — growth measured against
/// the log's head, and an empty log has no windows at all.
#[derive(Debug, Serialize)]
pub struct AuditStats {
    pub total_rows: i64,
    /// `pg_total_relation_size('audit_log')`: heap + indexes + toast.
    pub table_bytes: i64,
    pub oldest_at: Option<DateTime<Utc>>,
    pub newest_at: Option<DateTime<Utc>>,
    pub rows_last_24h: i64,
    pub rows_last_7d: i64,
    /// One bucket per UTC day with rows in the last 30 days, oldest first.
    pub per_day: Vec<DayRows>,
    /// The kinds writing most in the last 30 days, busiest first.
    pub top_kinds: Vec<KindRows>,
}

#[derive(Debug, Serialize)]
pub struct DayRows {
    pub day: String,
    pub rows: i64,
}

#[derive(Debug, Serialize)]
pub struct KindRows {
    pub kind: String,
    pub rows: i64,
}

pub async fn audit_stats(pool: &PgPool) -> Result<AuditStats, String> {
    // An event committed after MAX must not change the count or buckets
    // anchored to it (0f472144), and the kept count moves while this
    // reads. Keep every read on one snapshot.
    let mut snapshot = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(|e| e.to_string())?;
    let (oldest_at, newest_at, table_bytes): (Option<DateTime<Utc>>, Option<DateTime<Utc>>, i64) =
        sqlx::query_as(
            "SELECT (SELECT MIN(timestamp) FROM audit_log), \
             (SELECT MAX(timestamp) FROM audit_log), pg_total_relation_size('audit_log')::BIGINT",
        )
        .fetch_one(&mut *snapshot)
        .await
        .map_err(|e| e.to_string())?;
    // Rows up to this id are taken from the kept count, the rest from the
    // log (backlog aad6c5db): walking thirty days of it took 4 to 6 s a
    // read. 0 is nothing counted, and then every row is read from the log.
    let counted = crate::log_counts::counted_through(&mut snapshot)
        .await
        .map_err(|e| e.to_string())?;
    // NOT PERSISTENT, here and below: a plan kept without the values does
    // not know how few rows lie past `counted`.
    let total_rows: i64 = sqlx::query_scalar(
        "SELECT (COALESCE((SELECT SUM(rows) FROM audit_log_hours WHERE $1 > 0), 0) \
         + (SELECT COUNT(*) FROM audit_log WHERE id > $1))::BIGINT",
    )
    .persistent(false)
    .bind(counted)
    .fetch_one(&mut *snapshot)
    .await
    .map_err(|e| e.to_string())?;
    // An empty log has no newest row, so no row is inside its windows.
    let cells = match newest_at {
        Some(newest) => window_cells(&mut snapshot, counted, newest).await?,
        None => Vec::new(),
    };
    snapshot.commit().await.map_err(|e| e.to_string())?;
    let mut per_day = std::collections::BTreeMap::<String, i64>::new();
    let mut per_kind = std::collections::BTreeMap::<String, i64>::new();
    let (mut rows_last_24h, mut rows_last_7d) = (0, 0);
    for (day, kind, rows, last_day, last_week) in cells {
        *per_day.entry(day).or_default() += rows;
        *per_kind.entry(kind).or_default() += rows;
        rows_last_24h += last_day;
        rows_last_7d += last_week;
    }
    // Busiest first, and by name where two kinds wrote the same number.
    let mut top_kinds: Vec<_> = per_kind
        .into_iter()
        .map(|(kind, rows)| KindRows { kind, rows })
        .collect();
    top_kinds.sort_by_key(|kind| std::cmp::Reverse(kind.rows));
    top_kinds.truncate(12);
    Ok(AuditStats {
        total_rows,
        table_bytes,
        oldest_at,
        newest_at,
        rows_last_24h,
        rows_last_7d,
        per_day: per_day
            .into_iter()
            .map(|(day, rows)| DayRows { day, rows })
            .collect(),
        top_kinds,
    })
}

/// The thirty days up to `newest` by UTC day and kind: rows, and how many
/// of them lie in the last day and the last seven.
///
/// Four parts that share no row. Hours that begin inside the thirty days
/// come from the kept count. Each window starts inside an hour, and the
/// counted rows of that part hour are read from the log: for the thirty
/// days they are rows the first part left out, for the two shorter windows
/// rows it has counted, but not as theirs. Last, every row past `counted`.
async fn window_cells(
    snapshot: &mut sqlx::PgConnection,
    counted: i64,
    newest: DateTime<Utc>,
) -> Result<Vec<(String, String, i64, i64, i64)>, String> {
    let start = |days| newest - chrono::Duration::days(days);
    sqlx::query_as(
        "SELECT to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD'), kind, SUM(rows)::BIGINT, \
         SUM(in_day)::BIGINT, SUM(in_week)::BIGINT FROM ( \
             SELECT hour AS at, kind, rows, \
                    CASE WHEN hour >= $4 THEN rows ELSE 0 END AS in_day, \
                    CASE WHEN hour >= $3 THEN rows ELSE 0 END AS in_week \
             FROM audit_log_hours WHERE $1 > 0 AND hour >= $2 \
             UNION ALL \
             SELECT timestamp, kind, 1, 0, 0 FROM audit_log WHERE id <= $1 \
                AND timestamp >= $2 AND timestamp < date_trunc('hour', $2 + $5, 'UTC') \
             UNION ALL \
             SELECT timestamp, kind, 0, 0, 1 FROM audit_log WHERE id <= $1 \
                AND timestamp >= $3 AND timestamp < date_trunc('hour', $3 + $5, 'UTC') \
             UNION ALL \
             SELECT timestamp, kind, 0, 1, 0 FROM audit_log WHERE id <= $1 \
                AND timestamp >= $4 AND timestamp < date_trunc('hour', $4 + $5, 'UTC') \
             UNION ALL \
             SELECT timestamp, kind, 1, (timestamp >= $4)::INT, (timestamp >= $3)::INT \
             FROM audit_log WHERE id > $1 AND timestamp >= $2 \
         ) AS parts GROUP BY 1, 2",
    )
    .persistent(false)
    .bind(counted)
    .bind(start(30))
    .bind(start(7))
    .bind(start(1))
    // To the next whole hour, and nowhere from a whole one.
    .bind(chrono::Duration::hours(1) - chrono::Duration::microseconds(1))
    .fetch_all(snapshot)
    .await
    .map_err(|e| e.to_string())
}

/// `GET /api/events/stats` — the same door as the tail: operator or
/// auditor tier, or a role with global read.
async fn stats(State(state): State<AuditTailState>, CurrentUser(user): CurrentUser) -> Response {
    if !observed_audit_read(&user, state.role_guards.as_deref(), "audit-stats-read") {
        return (
            StatusCode::FORBIDDEN,
            "operator tier or executive role required",
        )
            .into_response();
    }
    match audit_stats(&state.pool).await {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

/// The shared health body, so the read names the build that answered
/// (backlog 56f88ada). The tail reads `audit_log` through its pool, so
/// its storage is always postgres.
async fn events_health() -> Json<boss_core::startup::HealthResponse> {
    Json(boss_core::startup::health_response(
        "boss-events-api",
        env!("CARGO_PKG_VERSION"),
        "postgres",
    ))
}

/// Recent rows of ONE exact kind, newest first — the crate-level read
/// other services call so the SQL against `audit_log` stays in the
/// crate that owns the table (this router's own header names that
/// ownership). First consumer: boss-jobs' estate readers (d471a8ce) —
/// the estate loop's events were observable only through an in-pod
/// port-forward, which left two satisfied proven arbiters with no
/// surface a recorded probe could re-run against.
///
/// EXACT kind, deliberately not the tail's ILIKE substring: a reader
/// serving one declared kind must not grow neighbours when a new kind
/// shares a prefix.
///
/// `scope` narrows to one series within that kind, and does it IN THE
/// WHERE CLAUSE — the rule [`TailQuery::simulated`] states for the
/// same reason. One kind carries series at wildly different cadences
/// (the estate observer records `kubernetes-nodes` every 15 minutes,
/// `codebase` once a night), so a LIMIT taken across all of them is
/// spent entirely by the fastest and the slow series is unreadable
/// through its own reader. Filtering the returned page in Rust would
/// not fix that: by then the slow rows are already gone.
///
/// `since` (inclusive) and `until` (exclusive) bound the series in time
/// — the half-open window [`TailQuery`] states — and sit in the same
/// WHERE clause for the same reason (backlog bf362f25). A reader that
/// could only ever see the newest page could not answer a post-mortem:
/// thirty hours after an incident the oldest reachable estate row was
/// already past the window it needed, while every row was still in the
/// log. `until` is the before-cursor: the oldest timestamp on one page
/// is the `until` of the next.
///
/// `total` is the count of the WINDOW, not of the page, so a caller can
/// tell a whole answer (rows == total) from the head of a longer one —
/// the comparison a bare `limit=` read never makes (e7cf78c6). Both come
/// from one statement, so from one state of the log.
///
/// One statement per question with nullable binds rather than the
/// tail's dynamic composition — `$n IS NULL` says "no filter" without
/// building SQL by hand.
///
/// `latest_per` reduces the window to the newest row of each distinct
/// `payload->>key`, and `total` to the number of those groups (backlog
/// 725532ab). The grouping is in the same statement as the WHERE and
/// BEFORE the LIMIT, for the reason the scope filter is: measured
/// 2026-09-25, `scope=host&limit=50` held 50 of 768 host rows, all
/// forge's, because forge compares every fifteen minutes and boss-gcp
/// once a day. Collapsing that page per host in the reader still has
/// no boss-gcp row to collapse. A row with no such key is in the one
/// NULL group, so rows == total is a whole answer here too. The group is
/// [`group_by`]'s, so `host` groups by [`ROW_HOST`] and an observation is
/// its first node's row, not the NULL group's (4579f9b5).
///
/// `event_id` breaks a timestamp tie so the same log always answers the
/// same rows (determinism).
pub async fn recent_by_kind(
    pool: &PgPool,
    kind: &str,
    window: &KindWindow<'_>,
    limit: i64,
) -> Result<KindPage, String> {
    let sql = kind_page_sql(window.latest_per.is_some());
    let query = sqlx::query(&sql)
        .bind(kind)
        .bind(window.scope)
        .bind(window.since)
        .bind(window.until)
        .bind(window.host)
        .bind(limit);
    let found = match window.latest_per {
        Some(key) => query.bind(key),
        None => query,
    }
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut page = KindPage {
        rows: Vec::with_capacity(found.len()),
        total: 0,
    };
    for row in &found {
        page.total = row.try_get("total").map_err(|e| e.to_string())?;
        // An empty page is one row that carries the total and no event.
        let event: Option<Uuid> = row.try_get("event_id").map_err(|e| e.to_string())?;
        if event.is_some() {
            page.rows
                .push(AuditEntry::from_row(row).map_err(|e| e.to_string())?);
        }
    }
    Ok(page)
}

/// The statement [`recent_by_kind`] runs, `grouped` when it is asked for
/// `latest_per`.
///
/// THE KIND'S OWN ROWS ARE FOUND FIRST, by `audit_log_kind`, and only then
/// put in order (backlog aad6c5db). As one `ORDER BY timestamp LIMIT` the
/// page was read down the whole log by time until it was full, and a
/// series younger or rarer than its page never fills it: measured live
/// 2026-12-28, the 41 rows of a scope one night old took 3 to 9 s to
/// answer `limit=20` or `limit=50`, and 0.8 s under `latest_per`, which
/// reads every row of the kind. MATERIALIZED holds the planner to it:
/// left to choose, it supposes a scope is spread evenly through the log
/// and cannot know that it is not.
///
/// The total needs every row of the window in any case, so it is counted
/// from the same pass instead of a second one. That pass carries ids, not
/// payloads; the page's own are fetched last, by primary key.
fn kind_page_sql(grouped: bool) -> String {
    let (group, newest, kept) = if grouped {
        (
            group_by("$7"),
            ", newest AS (SELECT DISTINCT ON (grp) id, timestamp, event_id FROM own \
             ORDER BY grp, timestamp DESC, event_id DESC)",
            "newest",
        )
    } else {
        ("NULL".to_string(), "", "own")
    };
    // `$5` is the host (backlog 111996f5), read as [`ROW_HOST`].
    format!(
        "WITH own AS MATERIALIZED ( \
             SELECT id, timestamp, event_id, {group} AS grp FROM audit_log \
             WHERE kind = $1 \
               AND ($2::text IS NULL OR payload->>'scope' = $2) \
               AND ($3::timestamptz IS NULL OR timestamp >= $3) \
               AND ($4::timestamptz IS NULL OR timestamp < $4) \
               AND ($5::text IS NULL OR {ROW_HOST} = $5) \
         ){newest}, \
         page AS (SELECT id FROM {kept} ORDER BY timestamp DESC, event_id DESC LIMIT $6) \
         SELECT (SELECT COUNT(*) FROM {kept}) AS total, \
                found.event_id, found.timestamp, found.source, found.kind, found.payload \
         FROM (SELECT) AS once \
         LEFT JOIN (page JOIN audit_log found ON found.id = page.id) ON true \
         ORDER BY found.timestamp DESC, found.event_id DESC"
    )
}

/// A row's host, as every read of [`recent_by_kind`] takes it: its
/// `host` stamp, or, on a row with none — every estate observation —
/// its first node's id, the identity compare_host stamps a comparison
/// from (111996f5). ONE expression for the `host` filter and the
/// `latest_per=host` group, because the two disagreed: the filter fell
/// back to the node and the group read the bare key, so
/// `/api/estate/observations?scope=host&latest_per=host` put every
/// observation in the one NULL group and answered total 1 for a two-host
/// estate while comparisons answered 2 (backlog 4579f9b5, measured
/// 2026-09-26 and still so 2026-11-19).
const ROW_HOST: &str = "COALESCE(payload->>'host', payload->'nodes'->0->>'id')";

/// What `latest_per` groups by, `param` naming the bind that carries the
/// key: the payload's own top-level key, except `host`, which is
/// [`ROW_HOST`]. The key stays a bind, never spliced into the SQL.
fn group_by(param: &str) -> String {
    format!("(CASE WHEN {param}::text = 'host' THEN {ROW_HOST} ELSE payload->>{param}::text END)")
}

/// Which rows of one kind [`recent_by_kind`] reads: an exact payload
/// `scope`, and a half-open `[since, until)` window on `timestamp`.
/// Every field absent reads the whole kind. `latest_per`, a top-level
/// payload key, reduces the window to the newest row per distinct
/// value of that key (backlog 725532ab); `latest_per=host` groups by
/// the row's host as `host` reads it (4579f9b5). `host` selects one
/// host's series — the payload's `host`, or its first node's `id` on a
/// row with no `host` stamp, as every estate observation is (111996f5).
#[derive(Debug, Clone, Copy, Default)]
pub struct KindWindow<'a> {
    pub scope: Option<&'a str>,
    pub host: Option<&'a str>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub latest_per: Option<&'a str>,
}

/// One page of a kind's rows, newest first, and how many rows its
/// window holds in all.
#[derive(Debug, Clone)]
pub struct KindPage {
    pub rows: Vec<AuditEntry>,
    pub total: i64,
}

/// One `(job kind, step kind, spec slug, authority role)` cell of the
/// station flow cube: how many obligations of that exact shape became
/// READY and how many were COMPLETED inside a wall-clock window.
///
/// Why this read exists at all: `GET /api/stations/load` answers a
/// station's depth, and its own header says depth is close to
/// meaningless without a drain rate. The rate needs no new stamp —
/// `step.ready.<kind>` and `step.done.<kind>` are already the two
/// transitions a step-waiting station's membership turns on. This is
/// the read that counts them; `boss-jobs`' `station_flow` module maps
/// the cells onto stations using each station's own predicate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct StepFlowRow {
    pub job_kind: String,
    pub step_kind: String,
    pub spec_slug: String,
    pub authority_role: String,
    pub arrived: i64,
    pub served: i64,
}

/// The flow cube over `[since, now]` — wall clock, deliberately.
///
/// `created_at`, NEVER `timestamp`. Event time is sim-authoritative on
/// a demo deployment, where the epoch runs 366 sim-days in about nine
/// real hours; a ten-minute triage measured on it reads as a week.
/// `boss-views/src/flow.rs` owns the doctrine and the incident behind
/// it, and this obeys it. `created_at` is a plain write instant nothing
/// overwrites, and the epoch trim DELETEs simulated rows rather than
/// rewriting survivors, so a real packet's wall-clock history is intact
/// across laps.
///
/// The join into `steps` / `jobs` is not decoration: the log's
/// `step.ready` payload carries neither the Job's kind nor the step's
/// `spec_slug`, so the two coordinates a station predicate needs most
/// have to come from the projection. DISTINCT on the step id, because
/// a step re-promoted to ready records a second event and is still one
/// obligation.
///
/// ITS ONE READER is `GET /api/stations/flow?basis=step-events`. The IT
/// map counted this cube over two windows in one statement (backlog
/// 29f7e897) until item ab09f1af's car 2 (2026-10-20) moved it onto the
/// packet-membership basis; the two-window statement went with it.
pub async fn step_flow_cube(
    pool: &PgPool,
    since: DateTime<Utc>,
) -> Result<Vec<StepFlowRow>, String> {
    sqlx::query_as::<_, StepFlowRow>(STEP_FLOW_CUBE_SQL)
        .bind(since)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())
}

/// The statement [`step_flow_cube`] runs, `$1` the window's opening
/// instant — public so its plan can be pinned against a real database
/// (boss-jobs `station_flow_pg`).
///
/// THE WINDOW'S STEP ID IS READ AS A UUID, so `steps` is probed by its
/// primary key once per window row. It was joined as
/// `s.id::text = sid` until backlog 17959b76 (2026-10-17), and no index
/// can answer a cast of the key: every execution read, joined and sorted
/// every step and job however short the window — measured live at ~25
/// executions a minute, up to 51.9 s each, beside stalled job reads and
/// COMMITs. Only the canonical spelling is cast — the one
/// `s.id::text` produces — and anything else becomes NULL and joins
/// nothing, so an upper-case or malformed id in the log counts nothing
/// and refuses nothing, exactly as under the text join (a bare `::uuid`
/// would fail the whole read on one malformed payload). `CASE` because
/// it is the one construct that orders the test before the cast.
pub const STEP_FLOW_CUBE_SQL: &str = "WITH win AS (
             SELECT CASE WHEN payload->>'step_id'
                              ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                         THEN (payload->>'step_id')::uuid
                    END AS sid,
                    kind LIKE 'step.ready.%' AS is_arrival
             FROM audit_log
             WHERE created_at > $1::timestamptz
               AND (kind LIKE 'step.ready.%' OR kind LIKE 'step.done.%')
               AND payload->>'step_id' IS NOT NULL
         )
         SELECT j.kind AS job_kind,
                s.kind AS step_kind,
                COALESCE(NULLIF(s.spec_slug, ''), '') AS spec_slug,
                COALESCE(s.metadata->>'authority_role', '') AS authority_role,
                COUNT(DISTINCT win.sid) FILTER (WHERE win.is_arrival)::BIGINT AS arrived,
                COUNT(DISTINCT win.sid) FILTER (WHERE NOT win.is_arrival)::BIGINT AS served
         FROM win
         JOIN steps s ON s.id = win.sid
         JOIN jobs j ON j.id = s.job_id
         GROUP BY 1, 2, 3, 4";

/// The log's head: its highest id, 0 on an empty log. The one read the
/// yard's mover (boss-jobs `moves`, design e765b3fc §3) takes on a quiet
/// second — the primary key's own maximum, constant-time.
pub async fn log_head(pool: &PgPool) -> Result<i64, String> {
    sqlx::query_scalar("SELECT COALESCE(MAX(id), 0)::BIGINT FROM audit_log")
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())
}

/// One log row that names a packet, as the mover cites it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct PacketEventRow {
    pub id: i64,
    pub event_id: Uuid,
    pub created_at: DateTime<Utc>,
    pub kind: String,
    /// `payload.job_id` (a step's events), else `payload.id` (the job's
    /// own lifecycle events).
    pub packet: String,
}

/// The rows after `after` up to and including `upto` that name a
/// packet — the job and step state events (`jobs.job.*`, `jobs.step.*`)
/// and the step markers (`step.*`) — oldest first, at most `limit`.
/// Bounded on the primary key, so a tick reads exactly its slice of the
/// log however long the log is. `created_at`, never `timestamp`: event
/// time is sim-authoritative on a demo deployment (see
/// [`step_flow_cube`]), and a move is stamped with the wall instant it
/// was written.
pub async fn packet_events(
    pool: &PgPool,
    after: i64,
    upto: i64,
    limit: i64,
) -> Result<Vec<PacketEventRow>, String> {
    sqlx::query_as::<_, PacketEventRow>(
        "SELECT id, event_id, created_at, kind, \
                COALESCE(payload->>'job_id', payload->>'id') AS packet \
         FROM audit_log \
         WHERE id > $1 AND id <= $2 \
           AND (kind LIKE 'jobs.job.%' OR kind LIKE 'jobs.step.%' OR kind LIKE 'step.%') \
           AND COALESCE(payload->>'job_id', payload->>'id') IS NOT NULL \
         ORDER BY id LIMIT $3",
    )
    .bind(after)
    .bind(upto)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

/// Everything the log holds about ONE job, oldest first — the
/// per-packet audit read behind boss-jobs' `GET /api/jobs/{id}/events`
/// (c17871fe). Lives here for the same reason [`recent_by_kind`] does:
/// the SQL against `audit_log` stays in the crate that owns the table.
///
/// A job's slice is every row whose payload names it: step events
/// carry the job under `job_id`, the job's own lifecycle events carry
/// it as `id`. Both are expression-indexed (migration 202609081700).
///
/// `limit` is applied to the NEWEST rows (`ORDER BY id DESC LIMIT`)
/// and the page is then reversed, so a packet with a long history
/// answers with its most recent `limit` events in the order they
/// happened — not its first `limit`, which would hide the completion
/// the reader came for.
pub async fn recent_for_job<'e, E>(
    executor: E,
    job_id: &str,
    limit: i64,
) -> Result<Vec<AuditEntry>, String>
where
    E: sqlx::PgExecutor<'e>,
{
    let mut rows = sqlx::query_as::<_, AuditEntry>(
        "SELECT event_id, timestamp, source, kind, payload FROM audit_log \
         WHERE payload->>'job_id' = $1 OR payload->>'id' = $1 \
         ORDER BY id DESC LIMIT $2",
    )
    .bind(job_id)
    .bind(limit)
    .fetch_all(executor)
    .await
    .map_err(|e| e.to_string())?;
    rows.reverse();
    Ok(rows)
}

// $1 the run id, $2 the containment shape, $3 the partition. The state
// event kinds are literals and the run key is the indexed expression, so
// the partial indexes of migration 20261213161500 serve each source
// (backlog c6a95b41: the bare containment scanned both logs for its whole
// 5 s budget). The key is bounded to a UUID's length so a legacy payload
// cannot overflow an index entry; containment and the full admission id
// remain the proof of identity.
const BUILDER_HISTORY_SQL: &str = "WITH history AS (
             SELECT count(DISTINCT payload->>'id') AS matched FROM (
                 SELECT payload FROM audit_log
                 WHERE kind IN ('jobs.job.created', 'jobs.job.updated')
                     AND payload #>> '{metadata,agent_run}' IS NOT NULL
                     AND left(payload #>> '{metadata,agent_run}', 36) = $1
                     AND payload @> $2
                 UNION ALL
                 SELECT payload FROM event_outbox
                 WHERE kind IN ('jobs.job.created', 'jobs.job.updated')
                     AND payload #>> '{metadata,agent_run}' IS NOT NULL
                     AND left(payload #>> '{metadata,agent_run}', 36) = $1
                     AND payload @> $2
             ) AS records
             WHERE CASE
                 WHEN payload->>'_partition' IN ('real', 'simulated', 'shadow')
                     THEN payload->>'_partition'
                 WHEN payload->'_simulated' = 'true'::jsonb THEN 'simulated'
                 ELSE 'real'
             END = $3
         )
         SELECT CASE WHEN matched > 0 OR ($3 <> 'simulated' AND EXISTS (
             SELECT 1 FROM audit_log WHERE kind = 'jobs.job.created' AND payload->>'id' = $1
             UNION ALL
             SELECT 1 FROM event_outbox WHERE kind = 'jobs.job.created'
                 AND left(payload->>'id', 36) = $1 AND payload->>'id' = $1
         )) THEN matched END FROM history";

/// Count distinct jobs whose committed state once named this builder run.
/// The outbox covers state changes that committed before the audit relay copied them.
/// A zero requires the observed run's retained admission, and simulated histories
/// that can be trimmed at epoch reset cannot prove a zero.
pub async fn count_jobs_in_builder_history(
    pool: &PgPool,
    kind: &str,
    run: &boss_core::job::JobId,
    partition: boss_core::partition::Partition,
    deadline: tokio::time::Instant,
) -> Result<Option<i64>, String> {
    let mut transaction = tokio::time::timeout_at(deadline, pool.begin_with("BEGIN READ ONLY"))
        .await
        .map_err(|_| "metadata history read deadline expired".to_string())?
        .map_err(|error| error.to_string())?;
    crate::statement_budget::StatementBudget::until(deadline)
        .refresh(&mut transaction)
        .await?;
    let count = count_jobs_in_builder_history_on(&mut transaction, kind, run, partition).await?;
    transaction
        .rollback()
        .await
        .map_err(|error| error.to_string())?;
    Ok(count)
}

/// [`count_jobs_in_builder_history`] on the caller's connection, for one
/// that counts under its own locks and sets its own statement budget.
pub async fn count_jobs_in_builder_history_on(
    conn: &mut sqlx::PgConnection,
    kind: &str,
    run: &boss_core::job::JobId,
    partition: boss_core::partition::Partition,
) -> Result<Option<i64>, String> {
    let shape = serde_json::json!({ "kind": kind, "metadata": { "agent_run": run } });
    sqlx::query_scalar(BUILDER_HISTORY_SQL)
        .bind(run.to_string())
        .bind(shape)
        .bind(partition.as_str())
        .fetch_one(conn)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod builder_history_plan_tests {
    use super::BUILDER_HISTORY_SQL;

    // Backlog c6a95b41: measured live on 2026-12-09, every read of this
    // history spent its whole 5 s budget scanning payload containment and
    // answered unread. A generic plan over thousands of unrelated state rows
    // in both logs must reach each source through an index, never a scan.
    #[tokio::test(flavor = "multi_thread")]
    async fn zero_proof_uses_exact_lookup_paths_in_both_logs() {
        let db = boss_testing::TestDb::new().await;
        let mut connection = db.pool.acquire().await.unwrap();
        let run = uuid::Uuid::new_v4();

        sqlx::raw_sql(
            "INSERT INTO event_outbox(event_id, timestamp, source, kind, payload)
             SELECT gen_random_uuid(), now(), 'jobs', 'jobs.job.updated',
                 jsonb_build_object('id', gen_random_uuid(), 'kind', 'ship-a-change',
                     'metadata', jsonb_build_object('agent_run', gen_random_uuid()))
             FROM generate_series(1, 20000);
             INSERT INTO event_outbox(event_id, timestamp, source, kind, payload)
             SELECT gen_random_uuid(), now(), 'jobs', 'jobs.job.created',
                 jsonb_build_object('id', gen_random_uuid(), 'kind', 'agent-run')
             FROM generate_series(1, 20000);
             INSERT INTO audit_log(event_id, timestamp, source, kind, payload)
             SELECT event_id, timestamp, source, kind, payload FROM event_outbox;",
        )
        .execute(&mut *connection)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO event_outbox(event_id, timestamp, source, kind, payload)
             VALUES (gen_random_uuid(), now(), 'jobs', 'jobs.job.created',
                 jsonb_build_object('id', $1::uuid, 'kind', 'agent-run'))",
        )
        .bind(run)
        .execute(&mut *connection)
        .await
        .unwrap();
        sqlx::raw_sql("ANALYZE audit_log; ANALYZE event_outbox;")
            .execute(&mut *connection)
            .await
            .unwrap();

        drop(connection);
        let mut transaction = db.pool.begin().await.unwrap();
        // The pool's prepared statement goes generic after five executions;
        // the plan pinned is the one production keeps reusing.
        sqlx::query("SET LOCAL plan_cache_mode = force_generic_plan")
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::query(&format!(
            "PREPARE builder_history_probe AS {BUILDER_HISTORY_SQL}"
        ))
        .execute(&mut *transaction)
        .await
        .unwrap();
        let query = format!(
            "EXECUTE builder_history_probe('{run}', \
             '{{\"kind\":\"ship-a-change\",\"metadata\":{{\"agent_run\":\"{run}\"}}}}', 'real')"
        );
        let plan: serde_json::Value =
            sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {query}"))
                .fetch_one(&mut *transaction)
                .await
                .unwrap();
        let zero: Option<i64> = sqlx::query_scalar(&query)
            .fetch_one(&mut *transaction)
            .await
            .unwrap();
        assert_eq!(zero, Some(0));
        let plan = serde_json::to_string_pretty(&plan).unwrap();
        assert!(!plan.contains("Seq Scan"), "a source is scanned: {plan}");
        for index in [
            "audit_log_builder_history_run",
            "event_outbox_builder_history_run",
            "audit_log_payload_id",
            "event_outbox_job_admission_id",
        ] {
            assert!(plan.contains(index), "expected {index}: {plan}");
        }
    }
}

/// One recorded status transition of a packet.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct StatusTransitionRow {
    pub id: i64,
    pub event_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub source: String,
    pub old_status: Option<String>,
    pub new_status: Option<String>,
}

/// What the log holds about a packet's status, reduced in the database so
/// its size does not grow with the packet's history.
#[derive(Debug, Clone)]
pub struct StatusHistory {
    /// Oldest first, at most the limit asked for.
    pub transitions: Vec<StatusTransitionRow>,
    /// The newest event that carries the packet's state.
    pub newest_state: Option<AuditEntry>,
    /// A state event after the last returned transition names another
    /// status than that transition's.
    pub state_disagrees_since: bool,
}

// MATERIALIZED on both: the packet's own rows are found by its id first
// (`audit_log_payload_id`). Without the fence, ORDER BY id LIMIT lets the
// planner walk the primary key through the whole log for one packet.
const STATUS_TRANSITIONS_SQL: &str = "WITH own AS MATERIALIZED (
             SELECT id, event_id, timestamp, source,
                    payload->>'old_status' AS old_status,
                    payload->>'new_status' AS new_status
             FROM audit_log WHERE payload->>'id' = $1 AND kind = $2
         )
         SELECT * FROM own ORDER BY id LIMIT $3";

// $3 the last transition's log id, $4 the status it moved to.
const NEWEST_STATE_SQL: &str = "WITH own AS MATERIALIZED (
             SELECT id, payload->>'status' AS status
             FROM audit_log WHERE payload->>'id' = $1 AND kind = ANY($2)
         )
         SELECT newest.event_id, newest.timestamp, newest.source, newest.kind, newest.payload,
                EXISTS (SELECT 1 FROM own WHERE own.id > $3 AND own.status IS DISTINCT FROM $4)
                    AS disagrees
         FROM audit_log newest WHERE newest.id = (SELECT MAX(id) FROM own)";

/// The packet's status as the log tells it (backlog 76754cd7): its first
/// `limit` transitions of `transition_kind`, and its newest event among
/// `state_kinds`. On the caller's connection, so it can share a snapshot
/// with the packet's row and the outbox.
pub async fn status_history(
    conn: &mut sqlx::PgConnection,
    packet: &str,
    transition_kind: &str,
    state_kinds: &[&str],
    limit: i64,
) -> Result<StatusHistory, String> {
    let transitions: Vec<StatusTransitionRow> = sqlx::query_as(STATUS_TRANSITIONS_SQL)
        .bind(packet)
        .bind(transition_kind)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    let last = transitions.last();
    let newest = sqlx::query(NEWEST_STATE_SQL)
        .bind(packet)
        .bind(state_kinds)
        .bind(last.map_or(i64::MAX, |row| row.id))
        .bind(last.and_then(|row| row.new_status.clone()))
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| e.to_string())?;
    let (newest_state, state_disagrees_since) = match newest {
        None => (None, false),
        Some(row) => (
            Some(<AuditEntry as sqlx::FromRow<_>>::from_row(&row).map_err(|e| e.to_string())?),
            sqlx::Row::try_get(&row, "disagrees").map_err(|e| e.to_string())?,
        ),
    };
    Ok(StatusHistory {
        transitions,
        newest_state,
        state_disagrees_since,
    })
}

#[cfg(test)]
mod status_history_plan_tests {
    use super::{NEWEST_STATE_SQL, STATUS_TRANSITIONS_SQL};

    /// One packet's status is read once per closed run by a pass over
    /// thousands of them (12,984 closed agent-runs on 2026-12-15), so each
    /// read reaches its rows by the packet's id, never by a scan.
    #[tokio::test(flavor = "multi_thread")]
    async fn one_packets_status_is_reached_by_its_id() {
        let db = boss_testing::TestDb::new().await;
        sqlx::raw_sql(
            "INSERT INTO audit_log(event_id, timestamp, source, kind, payload)
             SELECT gen_random_uuid(), now(), 'jobs',
                 CASE WHEN n % 4 = 0 THEN 'jobs.job.status_changed' ELSE 'jobs.job.updated' END,
                 jsonb_build_object('id', gen_random_uuid(), 'status', 'open')
             FROM generate_series(1, 20000) AS n;
             ANALYZE audit_log;",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let mut tx = db.pool.begin().await.unwrap();
        // The pool's prepared statement goes generic after five executions.
        sqlx::query("SET LOCAL plan_cache_mode = force_generic_plan")
            .execute(&mut *tx)
            .await
            .unwrap();
        let packet = uuid::Uuid::new_v4();
        for (name, sql, arguments) in [
            (
                "transitions_probe",
                STATUS_TRANSITIONS_SQL,
                format!("'{packet}', 'jobs.job.status_changed', 65"),
            ),
            (
                "state_probe",
                NEWEST_STATE_SQL,
                format!("'{packet}', ARRAY['jobs.job.created', 'jobs.job.updated'], 1, 'closed'"),
            ),
        ] {
            sqlx::query(&format!("PREPARE {name} AS {sql}"))
                .execute(&mut *tx)
                .await
                .unwrap();
            let plan: serde_json::Value = sqlx::query_scalar(&format!(
                "EXPLAIN (FORMAT JSON) EXECUTE {name}({arguments})"
            ))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            let plan = serde_json::to_string_pretty(&plan).unwrap();
            assert!(!plan.contains("Seq Scan"), "{name} scans the log: {plan}");
            assert!(plan.contains("audit_log_payload_id"), "{name}: {plan}");
        }
    }
}

/// Read the exact committed event, including one the relay still owes
/// the audit log. Both retain the same immutable fact; a disagreement
/// is unavailable provenance, never a receipt chosen arbitrarily.
pub async fn recorded_event(pool: &PgPool, id: Uuid) -> Result<Option<AuditEntry>, String> {
    let mut rows = sqlx::query_as::<_, AuditEntry>(
        "SELECT event_id, timestamp, source, kind, payload FROM audit_log WHERE event_id = $1 \
         UNION SELECT event_id, timestamp, source, kind, payload FROM event_outbox WHERE event_id = $1",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    if rows.len() > 1 {
        return Err("recorded event copies disagree".into());
    }
    Ok(rows.pop())
}

#[derive(Debug, Deserialize, Default)]
pub struct TailQuery {
    /// Exact-match filter on the `source` column (e.g. "jobs").
    pub source: Option<String>,
    /// Case-insensitive substring match on `kind` (e.g. "step" matches
    /// both `job.step.created` and `job.step.updated`).
    pub kind: Option<String>,
    /// Only rows with `timestamp >= since`.
    pub since: Option<DateTime<Utc>>,
    /// Only rows with `timestamp < until`.
    pub until: Option<DateTime<Utc>>,
    /// Max rows to return. Clamped to [1, 500]; default 100.
    pub limit: Option<i64>,
    /// Provenance filter: `real` hides simulated traffic, `sim` shows
    /// only it, absent shows everything.
    ///
    /// This exists because the audit log is overwhelmingly synthetic —
    /// 328,255 of 370,033 rows carried `_simulated: true` when this
    /// was written, 89%. Filtering client-side would have meant
    /// fetching a page and discarding nine rows in ten, so a
    /// 100-row page showed about eleven real events. The filter has to
    /// be where the LIMIT is applied or it does not really filter.
    ///
    /// The flag lives in the payload rather than a column
    /// (`payload->>'_simulated'`), so this reads it there. `real`
    /// COALESCEs: a row predating the flag is real, because the
    /// simulator did not exist to have written it.
    pub simulated: Option<String>,
    /// Exact match on who acted — `payload->>'_actor'`, the stamp every
    /// writer puts on its payload (backlog 03f79eca). park-a-job,
    /// rotate-a-credential and ship-a-change each state that the log
    /// answers "who and when"; until this, the tail could answer only
    /// "when", and who acted was visible only by opening a row's JSON.
    /// Exact, not the kind filter's substring: `agent-claude` must not
    /// also return `agent-claude-2`. A row predating the stamp has no
    /// actor and matches no actor filter.
    pub actor: Option<String>,
}

/// The actor clause, shared by the three reads that take one — tail,
/// export and stream — so the lens a page sets is the lens all three
/// apply. That the three reads each composed their own WHERE is how
/// the provenance lens came to be honoured by one of them and ignored
/// by two (34ea2ae0); a new filter does not repeat it.
fn push_actor(actor: Option<&String>, sql: &mut String, binds: &mut Vec<Bind>) {
    if let Some(actor) = actor {
        binds.push(Bind::Str(actor.clone()));
        sql.push_str(&format!(" AND payload->>'_actor' = ${}", binds.len()));
    }
}

/// The provenance clause — [`TailQuery::simulated`] — shared by tail,
/// export and stream for the reason [`push_actor`] states. Until
/// 2026-09-24 only the tail applied it: the stream declared no
/// `simulated` and the export's WHERE never read the one it parsed, so
/// live mode (the page's default) and Save .jsonl both served synthetic
/// rows under a select reading "Real only" (backlog 34ea2ae0).
///
/// No bind: the two spellings are a closed set decided here, never
/// caller text reaching SQL. An unrecognised value filters nothing,
/// which keeps a typo in a URL from silently hiding the log.
fn push_simulated(simulated: Option<&str>, sql: &mut String) {
    match simulated {
        Some("real") => {
            sql.push_str(" AND COALESCE(payload->>'_simulated', 'false') <> 'true'");
        }
        Some("sim") => sql.push_str(" AND payload->>'_simulated' = 'true'"),
        _ => {}
    }
}

async fn tail(
    State(state): State<AuditTailState>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<TailQuery>,
) -> Response {
    if !observed_audit_read(&user, state.role_guards.as_deref(), "audit-tail-read") {
        return (
            StatusCode::FORBIDDEN,
            "operator tier or executive role required",
        )
            .into_response();
    }

    let limit = q.limit.unwrap_or(100).clamp(1, 500);

    // Dynamic WHERE composition — each filter contributes one AND
    // clause + one bind. Postgres' query planner handles the
    // timestamp DESC index via `audit_log_timestamp`.
    let mut sql =
        String::from("SELECT event_id, timestamp, source, kind, payload FROM audit_log WHERE 1=1");
    let mut binds: Vec<Bind> = Vec::new();
    if let Some(source) = &q.source {
        binds.push(Bind::Str(source.clone()));
        sql.push_str(&format!(" AND source = ${}", binds.len()));
    }
    if let Some(kind) = &q.kind {
        // Case-insensitive substring — ILIKE with wrapped %.
        binds.push(Bind::Str(format!("%{kind}%")));
        sql.push_str(&format!(" AND kind ILIKE ${}", binds.len()));
    }
    if let Some(since) = q.since {
        binds.push(Bind::Ts(since));
        sql.push_str(&format!(" AND timestamp >= ${}", binds.len()));
    }
    if let Some(until) = q.until {
        binds.push(Bind::Ts(until));
        sql.push_str(&format!(" AND timestamp < ${}", binds.len()));
    }
    push_actor(q.actor.as_ref(), &mut sql, &mut binds);
    push_simulated(q.simulated.as_deref(), &mut sql);
    binds.push(Bind::Int(limit));
    sql.push_str(&format!(" ORDER BY timestamp DESC LIMIT ${}", binds.len()));

    let mut query = sqlx::query_as::<_, AuditEntry>(&sql);
    for bind in binds {
        query = match bind {
            Bind::Str(s) => query.bind(s),
            Bind::Ts(t) => query.bind(t),
            Bind::Int(i) => query.bind(i),
        };
    }

    match query.fetch_all(state.pool.as_ref()).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Operator-on-demand audit_log export. Streams matching rows as
/// JSON Lines (one event per line) with
/// `Content-Disposition: attachment` so the browser saves the
/// response as a `.jsonl` file the operator can grep / jq / load
/// into a log tool.
///
/// JSON Lines (rather than CSV or a wrapped JSON array) was the
/// natural choice for audit_log:
/// - Each row is self-contained — parseable line-by-line by
///   standard tooling (jq, fluentbit, awk, splunk forwarder).
/// - Nested payloads stay intact; CSV would force lossy escaping
///   of the JSONB column.
/// - Append-only-friendly — the same shape the audit_log table
///   has on the writer side.
///
/// Filters mirror /api/events/tail (source, kind, since, until, actor,
/// simulated).
/// Cap is higher (50,000 rows) and the response is streamed so a
/// long-range export doesn't pin server memory.
///
/// Same auth gate as `tail` — operator/auditor tier or
/// has_global_read role. The audit_log carries every domain
/// payload (HR + financial + operational), so downloads are
/// privileged.
async fn export(
    State(state): State<AuditTailState>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<TailQuery>,
) -> Response {
    use axum::body::Body;
    use axum::http::header;
    use futures::stream::StreamExt;

    if !observed_audit_read(&user, state.role_guards.as_deref(), "audit-export-read") {
        return (
            StatusCode::FORBIDDEN,
            "operator tier or executive role required",
        )
            .into_response();
    }

    let limit = q.limit.unwrap_or(50_000).clamp(1, 50_000);

    let mut sql =
        String::from("SELECT event_id, timestamp, source, kind, payload FROM audit_log WHERE 1=1");
    let mut binds: Vec<Bind> = Vec::new();
    if let Some(source) = &q.source {
        binds.push(Bind::Str(source.clone()));
        sql.push_str(&format!(" AND source = ${}", binds.len()));
    }
    if let Some(kind) = &q.kind {
        binds.push(Bind::Str(format!("%{kind}%")));
        sql.push_str(&format!(" AND kind ILIKE ${}", binds.len()));
    }
    if let Some(since) = q.since {
        binds.push(Bind::Ts(since));
        sql.push_str(&format!(" AND timestamp >= ${}", binds.len()));
    }
    if let Some(until) = q.until {
        binds.push(Bind::Ts(until));
        sql.push_str(&format!(" AND timestamp < ${}", binds.len()));
    }
    push_actor(q.actor.as_ref(), &mut sql, &mut binds);
    push_simulated(q.simulated.as_deref(), &mut sql);
    binds.push(Bind::Int(limit));
    sql.push_str(&format!(" ORDER BY timestamp ASC LIMIT ${}", binds.len()));

    // Streaming query — sqlx fetches in pages under the hood so we
    // don't materialize all 50k rows at once. Each row gets
    // serialized to JSONL + pushed through a channel; the response
    // body is a ReceiverStream draining that channel. Errors land
    // as one-shot text frames (an aborted download is rare enough
    // not to warrant a structured error envelope).
    let pool = state.pool.clone();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(32);
    tokio::spawn(async move {
        let mut q = sqlx::query_as::<_, AuditEntry>(&sql);
        for bind in &binds {
            q = match bind {
                Bind::Str(s) => q.bind(s.clone()),
                Bind::Ts(t) => q.bind(*t),
                Bind::Int(i) => q.bind(*i),
            };
        }
        let mut rows = q.fetch(pool.as_ref());
        while let Some(row) = rows.next().await {
            let frame = match row {
                Ok(entry) => match serde_json::to_string(&entry) {
                    Ok(mut s) => {
                        s.push('\n');
                        Ok(axum::body::Bytes::from(s))
                    }
                    Err(e) => Err(std::io::Error::other(e.to_string())),
                },
                Err(e) => Err(std::io::Error::other(e.to_string())),
            };
            if tx.send(frame).await.is_err() {
                // Client hung up.
                return;
            }
        }
    });
    let body_stream = tokio_stream::wrappers::ReceiverStream::new(rx);

    // Filename hint reflects the window the operator selected,
    // falling back to "all" + current UTC instant when not pinned.
    let from_label = q
        .since
        .map(|t| t.format("%Y%m%d").to_string())
        .unwrap_or_else(|| "all".to_string());
    // `now` label avoids calling Utc::now() at the SQL handler
    // layer (which the no-wallclock lint catches). Filename ends
    // up as audit-log-{since}-now.jsonl when the operator
    // didn't pin an until — fine, the bundled rows still carry
    // their original timestamps in payload.
    let to_label = q
        .until
        .map(|t| t.format("%Y%m%d").to_string())
        .unwrap_or_else(|| "now".to_string());
    let filename = format!("audit-log-{from_label}-{to_label}.jsonl");

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())
}

/// Public companion to [`tail`] — unauth, restricted to a curated
/// demo-friendly topic set, capped at 50 rows. The landing page
/// polls this every ~2-3s to render a right-rail event tail of
/// "what the operating company just did" alongside its existing
/// `/api/jobs/live` snapshot.
///
/// **Curated topic set** (allow-list, anything else is filtered
/// out so visitors don't see internal noise):
/// - `jobs.job.opened` / `jobs.job.closed` — Job lifecycle.
/// - `jobs.step.completed` — Step transitions (the load-bearing
///   "coordination event between people" signal).
/// - `commerce.invoice.issued` / `commerce.invoice.paid` —
///   the commercial heartbeat.
/// - `inventory.item_received` / `inventory.item_consumed` —
///   physical-flow signals.
/// - `delivery.tracking_*` — the courier counterparty chain.
/// - `accounts.account.created` — new customer signals.
///
/// **Sanitization**: payload is returned as-is for now; the
/// curated topic set is the privacy gate. Future revisions may
/// strip per-row sensitive fields (e.g. customer email on
/// commerce.invoice.issued) — captured as a follow-up if a
/// real tenant wires sensitive payloads through these topics.
async fn public_tail(
    State(state): State<AuditTailState>,
    Query(q): Query<PublicTailQuery>,
) -> Response {
    const PUBLIC_TOPICS: &[&str] = &[
        "jobs.job.opened",
        "jobs.job.closed",
        "jobs.step.completed",
        "commerce.invoice.issued",
        "commerce.invoice.paid",
        "inventory.item_received",
        "inventory.item_consumed",
        "delivery.tracking_in_transit",
        "delivery.tracking_out_for_delivery",
        "delivery.tracking_delivered",
        "accounts.account.created",
        "asset.received",
        "shipping.shipment.created",
    ];
    let limit = q.limit.unwrap_or(30).clamp(1, 50);

    // ANY($1) makes the topic allow-list a single bind — postgres
    // expands the array efficiently against the (timestamp DESC)
    // index. Adding new topics is one line above; no SQL change.
    let topics: Vec<String> = PUBLIC_TOPICS.iter().map(|s| s.to_string()).collect();
    let sql = "SELECT event_id, timestamp, source, kind, payload \
               FROM audit_log \
               WHERE kind = ANY($1) \
               ORDER BY timestamp DESC \
               LIMIT $2";
    let rows = sqlx::query_as::<_, AuditEntry>(sql)
        .bind(&topics)
        .bind(limit)
        .fetch_all(state.pool.as_ref())
        .await;
    match rows {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct PublicTailQuery {
    /// Max rows to return. Clamped to [1, 50]; default 30.
    pub limit: Option<i64>,
}

/// Small sum-type to carry the heterogeneous bind values through the
/// dynamic-SQL loop. Keeps the typing honest without needing a macro.
enum Bind {
    Str(String),
    Ts(DateTime<Utc>),
    Int(i64),
}

#[derive(Debug, Deserialize, Default)]
pub struct StreamQuery {
    /// Exact-match filter on the `source` column.
    pub source: Option<String>,
    /// Case-insensitive substring match on `kind`.
    pub kind: Option<String>,
    /// Exact match on `payload->>'_actor'` — [`TailQuery::actor`].
    pub actor: Option<String>,
    /// Provenance lens — [`TailQuery::simulated`]. Absent until
    /// 2026-09-24, so the page's default live mode painted synthetic
    /// rows into a "Real only" view (backlog 34ea2ae0).
    pub simulated: Option<String>,
}

/// SSE companion to `/api/events/tail`. Pushes new audit_log rows
/// as they land, keyed off the table's monotonic id column. Filters
/// (source, kind, actor, simulated) match the tail endpoint's shape.
///
/// Server-side polls the audit_log every 2s for `id > last_seen`,
/// dedupes by id, pushes each new row as one SSE `data` frame. A read
/// that fails sends one `event: failed` frame, `{"error": "..."}`, and
/// ends the stream — silence means a quiet log and nothing else.
/// Same auth gate as `tail` — operator/auditor tier or ceo/cto
/// role. Per the SSE policy doc (docs/design/sse-policy.md) this
/// view is "every event matters" → SSE-push, since the 5s poll
/// loses ordering guarantees a stream preserves.
async fn stream(
    State(state): State<AuditTailState>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<StreamQuery>,
) -> Response {
    use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
    use std::convert::Infallible;
    use std::time::Duration;

    if !observed_audit_read(&user, state.role_guards.as_deref(), "audit-stream-read") {
        return (
            StatusCode::FORBIDDEN,
            "operator tier or executive role required",
        )
            .into_response();
    }

    let pool = state.pool.clone();
    let source_filter = q.source;
    let kind_filter = q.kind;
    let actor_filter = q.actor;
    let simulated_filter = q.simulated;

    // A failed read of the log is ONE named frame, and then the stream
    // ends (backlog 260879f5, page audit 65a273d5). It used to be
    // `Err(_) => continue`: the connection stayed open, keep-alives
    // kept flowing and no frame ever came, which to the page is exactly
    // a log where nothing is happening. Named `failed` rather than
    // sent as a plain `data:` frame so the page's row handler never
    // reads it as a row; ended rather than retried so a reconnect is
    // the page's decision, made in words it can show.
    fn read_failed(read: &str, e: &sqlx::Error) -> Result<SseEvent, Infallible> {
        let body = serde_json::json!({ "error": format!("{read}: {e}") });
        Ok(SseEvent::default().event("failed").data(body.to_string()))
    }

    let stream = async_stream::stream! {
        // First: anchor the cursor at the current MAX(id). The
        // operator gets rows arriving AFTER they connect, not a
        // history dump (the tail endpoint is the right tool for
        // history). MAX is constant-time on the audit_log_id_pk
        // index. A failed anchor used to read as cursor 0, so a read
        // that recovered on the next tick replayed the whole log as
        // if it were landing now.
        let anchor = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM audit_log")
            .fetch_one(pool.as_ref())
            .await;
        let mut cursor: i64 = match anchor {
            Ok(id) => id,
            Err(e) => {
                yield read_failed("anchoring the stream at the log's newest row", &e);
                return;
            }
        };

        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(
            tokio::time::MissedTickBehavior::Delay,
        );
        loop {
            tick.tick().await;

            // Dynamic WHERE: id > cursor + optional source/kind
            // filters. Cap at 500 rows per tick — a wider gap
            // means the stream client missed a window; serving
            // the next 500 and updating the cursor catches up
            // naturally on the next tick.
            let mut sql = String::from(
                "SELECT event_id, timestamp, source, kind, payload, id \
                 FROM audit_log WHERE id > $1",
            );
            let mut binds: Vec<Bind> = vec![Bind::Int(cursor)];
            if let Some(source) = &source_filter {
                binds.push(Bind::Str(source.clone()));
                sql.push_str(&format!(" AND source = ${}", binds.len()));
            }
            if let Some(kind) = &kind_filter {
                binds.push(Bind::Str(format!("%{kind}%")));
                sql.push_str(&format!(" AND kind ILIKE ${}", binds.len()));
            }
            push_actor(actor_filter.as_ref(), &mut sql, &mut binds);
            push_simulated(simulated_filter.as_deref(), &mut sql);
            sql.push_str(" ORDER BY id ASC LIMIT 500");

            #[derive(sqlx::FromRow)]
            struct Row {
                event_id: Uuid,
                timestamp: DateTime<Utc>,
                source: String,
                kind: String,
                payload: serde_json::Value,
                id: i64,
            }
            let mut q = sqlx::query_as::<_, Row>(&sql);
            for bind in binds {
                q = match bind {
                    Bind::Str(s) => q.bind(s),
                    Bind::Ts(t) => q.bind(t),
                    Bind::Int(i) => q.bind(i),
                };
            }
            let rows = match q.fetch_all(pool.as_ref()).await {
                Ok(r) => r,
                Err(e) => {
                    yield read_failed("reading rows past the stream's cursor", &e);
                    return;
                }
            };
            for row in rows {
                cursor = row.id;
                let entry = AuditEntry {
                    event_id: row.event_id,
                    timestamp: row.timestamp,
                    source: row.source,
                    kind: row.kind,
                    payload: row.payload,
                };
                if let Ok(json) = serde_json::to_string(&entry) {
                    yield Ok::<_, Infallible>(SseEvent::default().data(json));
                }
            }
        }
    };

    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}
