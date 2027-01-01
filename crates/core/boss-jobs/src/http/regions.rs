//! `GET /api/yard/regions?window=24h` — the IT system map's KPI read
//! (design 0524fc95, decided 2026-09-19; car 1).
//!
//! Nine regions — dock, gates, track, shed, arrivals, garage,
//! receiving, marshalling, shop-floor — each with a count, a
//! clear/attention/troubled
//! state and a trend over the window, computed ONCE here from the rows
//! this process already reads for the yard status, so the map (car 2),
//! the yard and `boss orient` answer with one voice. The aggregation is
//! [`crate::regions::regions`], pure and unit-tested; this handler is
//! the adapter that reads the rows.
//!
//! THE SAME PASS AS THE YARD STATUS. The status and the map used to be
//! two client-side derivations of six reads; here the map is a function
//! of the status's own pass ([`super::yard::read_yard`]) plus the
//! windowed tails the trends need — the closed trains, cars and
//! gate-runs of the last two windows, the receiving yard's inbound
//! packets, the marshalling stations' load and flow, and the shop
//! floor's runs, crews and declared capacity. Every read
//! that cannot answer states so (`None` → a troubled region with
//! `count: null`), never an empty region that reads as clear.

use super::*;

use crate::regions::{self, RegionInputs, RunnerHost, StationReading};
use crate::station_window::{WindowPacket, station_window_flow};
use crate::yard;

use super::yard::rows_with_steps;

/// How many rows each windowed tail may hold. A limit is not a filter:
/// the reads narrow in the query (`closed_since`, `metadata_contains`)
/// and this only caps the page. Measured 2026-09-19 at ~17 arrivals a
/// day and ~112 gate-runs in two days, a week-wide window (the maximum,
/// two weeks of tail) fits under it.
const TAIL_WINDOW: i64 = 400;

/// Both map surfaces from one completed, caller-bound read. Its instant
/// belongs to the reading, including while a replacement is being built.
pub struct MapReading {
    pub(super) regions: serde_json::Value,
    borders: serde_json::Value,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct RegionsQuery {
    window: Option<String>,
}

pub(super) async fn yard_regions<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Query(q): axum::extract::Query<RegionsQuery>,
) -> Response {
    // A window that cannot be read is refused, not defaulted: a map
    // asked for a week that answered a day would be a confident wrong
    // trend.
    let window_hours = match regions::parse_window(q.window.as_deref()) {
        Ok(h) => h,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    match shared_map(&state, &user, window_hours).await {
        Ok((reading, failure)) => Json(map_value(&reading.regions, failure)).into_response(),
        Err(resp) => resp,
    }
}

async fn render_regions<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: Arc<JobsApiState<R, B>>,
    user: boss_policy_client::User,
    rows: &MapRows,
    now: chrono::DateTime<chrono::Utc>,
    window_hours: i64,
) -> Result<serde_json::Value, Response> {
    let mut map = regions::Regions {
        outranks: rows.outranks(now),
        next_up: Some(read_next_up(&state, rows, now).await),
        ..regions::regions(&rows.inputs(now, window_hours))
    };
    let sensor =
        super::sensor_regions::read(&state, &user, now, window_hours, rows.reads_every_packet)
            .await;
    let main_overdue = if rows.reads_every_packet {
        main_gate_priority(&state, &rows.read.open_trains, now).await
    } else {
        None
    };
    map.regions = map
        .regions
        .into_iter()
        .map(|mut r| {
            if r.name == "sensors" {
                sensor.clone()
            } else {
                if r.name == "gates" && main_overdue.is_some() {
                    r.why.push_str("; ");
                    r.why.push_str(crate::full_gate_on_main::OVERDUE_PLACE);
                }
                if r.name == "shop-floor" {
                    r.kpi.extend_from_slice(&rows.account_slot_measures);
                }
                r
            }
        })
        .collect();
    // THE OBSERVED-UNDECLARED READING (design e765b3fc §2b; M1 read it,
    // R2 made it judge): every route the moves record saw taken in this
    // window, judged against the routes derived now from the protocols
    // and the declared hand-offs. The window ends at this read's `now`,
    // the injected clock's, as `/api/yard/moves` reads the same crossings
    // (#1190) and as `with_undeclared` below already judged them: until
    // backlog 5fb858ea it started at the machine's clock minus the
    // window, so under a frozen test clock it read nothing once the real
    // clock ran a window past the fixture. A failed read of either
    // leaves the reading null and judges nothing —
    // never an empty list, which would say every move took a declared
    // route.
    //
    // A caller whose scope reads no packets — a request with no
    // identity is one — gets it NOT READ, null like an unwired record
    // (backlog e5f7b51e, its note of 2026-09-27). The moves record is
    // not scoped by packet, so until this such a caller was answered
    // the empty map with every undeclared crossing hung on it, count
    // and last instant: the half-a-gate the borders' machine firings
    // were withheld for.
    //
    // AND SO DOES A CALLER WHOSE SCOPE READS SOME PACKETS BUT NOT ALL
    // (backlog 070de88c, item 2). The record counts routes, not packets:
    // a crossing cannot be narrowed to the caller's packets without a
    // read per move, so below a full scope the reading is withheld,
    // exactly as `/api/yard/moves` refuses such a caller its rows.
    //
    // The routes are derived ONCE for both readings that judge against
    // them: this one and the automation reading below. The crossings
    // are read FIRST, because a dispatch among them may name a version
    // its packet is pinned to, and the routes walk that version too
    // (backlog df62a1eb).
    let crossings = match state.yard_moves.as_ref() {
        Some(feed) if rows.reads_every_packet => {
            let since = now - chrono::Duration::hours(window_hours);
            Some(feed.store.crossings(since).await.ok())
        }
        _ => None,
    };
    let pinned = crate::routes_every_stand::pinned_versions(
        crossings
            .iter()
            .flatten()
            .flatten()
            .map(|c| c.dispatch.as_ref()),
    );
    let routes = super::routes::derived(&state, None, &pinned).await.ok();
    let map = match crossings {
        Some(crossings) => crate::moves::with_undeclared(map, crossings, routes.as_ref(), now),
        None => map,
    };
    // WHO MOVED THE WORK (backlog 9ca41c08, design 393bdef6 car 1): per
    // region downstream of the shop floor, the completions in the window
    // of the steps that leave it, by the class of actor that completed
    // each. Read off the caller's own rows — scoped as every other count
    // here is — plus the steps of the gate-runs that closed in the
    // window, which the map's pass reads as rows only and whose
    // `record-verdict` is how a packet leaves the gates.
    let w = regions::Windows::of(now, window_hours);
    let verdicts = match gate_run_steps(&state, &rows.gate_runs, &w).await {
        Ok(v) => v,
        Err(resp) => return Err(resp),
    };
    let stepped: Vec<&(Job, Vec<Step>)> = rows
        .read
        .open_trains
        .iter()
        .chain(&rows.closed_trains)
        .chain(&rows.cars)
        .chain(rows.publish_packets.iter().flatten())
        .chain(&verdicts)
        .collect();
    let map = regions::automation::with_automation(map, routes.as_ref(), &stepped, &w);
    // LAST, over the states as they finally stand (design 1ef7c771). A
    // caller who reads only some packets gets no plan at all: a zero
    // would say no plan was found where the packet is only withheld.
    let planned = read_plans(&state, rows).await;
    let map = regions::plans::with_plans(map, planned.as_deref());
    let unplaced = planned
        .as_deref()
        .map(|jobs| regions::plans::unplaced_plans(&map, jobs))
        .unwrap_or_default();
    let mut v = with_now(map, now);
    if let Some(obj) = v.as_object_mut() {
        if !unplaced.is_empty() {
            obj.insert("plans_unplaced".to_string(), serde_json::json!(unplaced));
        }
        obj.insert("flow_as_of".to_string(), serde_json::json!(rows.flow_as_of));
        obj.insert(
            "stranded_builds".to_string(),
            serde_json::json!({
                "coverage": "urgent-and-emergency-backlog-builds",
                "reading": rows.stranded_builds(),
            }),
        );
    }
    Ok(v)
}

/// EVERY OPEN PACKET CARRYING A PLAN, on inbound work, a car, a gate-run
/// or a train: a garage alarm is a car's failed gate, so its plan is
/// written there (a7f94c8e). One read of its own, narrowed to the packets
/// that carry the key and paged to the total. The rows the map holds are
/// pages of 400 gate-runs and 1000 cars, and a plan past either read as
/// no plan at all (review 99f079cd F1). `None` when it was not read.
async fn read_plans<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    rows: &MapRows,
) -> Option<Vec<Job>> {
    if !rows.reads_every_packet {
        return None;
    }
    let mut kinds = rows.inbound_kinds.clone()?;
    kinds.extend(["ship-a-change", "gate-run", "pr-train"].map(String::from));
    let filter = JobFilter {
        kinds: Some(kinds),
        status: Some(JobStatus::Open),
        metadata_has: Some(regions::plans::ALARM_REGION.to_string()),
        partition: Some(boss_core::partition::Partition::Real),
        ..Default::default()
    };
    list_every(state, &filter).await.ok()
}

async fn main_gate_priority<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    open_trains: &[(Job, Vec<Step>)],
    now: chrono::DateTime<chrono::Utc>,
) -> Option<crate::full_gate_on_main::Overdue> {
    use crate::full_gate_on_main as full;
    let gates = JobFilter {
        kind: Some("gate-run".into()),
        metadata_contains: Some(serde_json::json!({"branch": full::BRANCH})),
        ..Default::default()
    };
    let trains = JobFilter {
        kind: Some("pr-train".into()),
        status: Some(JobStatus::Closed),
        metadata_contains: Some(serde_json::json!({"outcome": "arrived"})),
        ..Default::default()
    };
    let ((gates, gates_total), (trains, trains_total)) = tokio::try_join!(
        state.jobs.list_jobs(&gates, full::PAGE as i64, 0),
        state.jobs.list_jobs(&trains, full::ARRIVALS_PAGE as i64, 0),
    )
    .ok()?;
    if gates.len() as i64 != gates_total.min(full::PAGE as i64)
        || trains.len() as i64 != trains_total.min(full::ARRIVALS_PAGE as i64)
    {
        return None;
    }
    let (gates, trains) = tokio::try_join!(
        super::yard::rows_with_steps(state.jobs.as_ref(), gates),
        super::yard::rows_with_steps(state.jobs.as_ref(), trains),
    )
    .ok()?;
    let packet = |(job, steps): &(Job, Vec<Step>)| regions::packet_value(job, steps);
    let gates: Vec<_> = gates.iter().map(packet).collect();
    let trains: Vec<_> = open_trains.iter().chain(&trains).map(packet).collect();
    full::overdue(&gates, &trains, now)
}

async fn response_reason(response: Response) -> String {
    let status = response.status();
    match axum::body::to_bytes(response.into_body(), usize::MAX).await {
        Ok(bytes) => format!(
            "map read failed ({status}): {}",
            String::from_utf8_lossy(&bytes)
        ),
        Err(error) => {
            format!("map read failed ({status}); its response could not be read: {error}")
        }
    }
}

async fn build_map_reading<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: Arc<JobsApiState<R, B>>,
    user: boss_policy_client::User,
    window_hours: i64,
) -> Result<MapReading, String> {
    let now = boss_clock_client::now_from(&state.clock).await;
    let rows = match read_map(&state, &user, now, window_hours).await {
        Ok(rows) => rows,
        Err(response) => return Err(response_reason(response).await),
    };
    let mut regions =
        match render_regions(state.clone(), user.clone(), &rows, now, window_hours).await {
            Ok(value) => value,
            Err(response) => return Err(response_reason(response).await),
        };
    let mut borders = super::borders::render_borders(state, &rows, now, window_hours).await;
    for value in [&mut regions, &mut borders] {
        if let Some(object) = value.as_object_mut() {
            object.insert("map_as_of".into(), serde_json::json!(now));
        }
    }
    Ok(MapReading { regions, borders })
}

/// The most packets a narrowed scope's census may hold before the map
/// refuses (503) rather than key on a truncated set — main's bound for
/// the replay's census, kept (review run 94784c1a, F1).
const MAP_CENSUS_BOUND: i64 = 250_000;

fn map_key(
    user: &boss_policy_client::User,
    scope: &JobScope,
    estate: &EstateRead,
    hours: i64,
) -> String {
    // THE AUTHORIZATION BINDING. A cached reading is served only to a
    // read that resolves to the same identity, the same packet scope and
    // the same estate decision. The scope is the policy's answer on THIS
    // read (`shared_map` asks it before keying), so a grant that narrows
    // between two reads of one caller lands on a different key and is
    // built afresh, never handed the wider scope's reading (pinned by
    // yard_regions_http `a_cached_map_is_never_served_across_a_narrowed_scope`).
    // For a narrowed scope `shared_map` also appends a digest of the SET
    // of packets the scope admits now, read by `scope_census` — the
    // membership replay's census until design 7b8ed079 car 2 retired the
    // replay (pinned by `a_packet_reassigned_away_is_not_served_from_the_cache`).
    // Every identity field can affect a scope or trust-tier decision.
    // The estate decision is re-read even on a cache hit.
    format!("{user:?}\u{1f}{scope:?}\u{1f}{estate:?}\u{1f}{hours}")
}

fn refresh_map<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    hours: i64,
    key: &str,
) {
    let (owned_state, owned_user) = (state.clone(), user.clone());
    state.map_readings.cache.refresh(key, move || {
        build_map_reading(owned_state, owned_user, hours)
    });
}

pub(super) async fn warm_map_for<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    hours: i64,
) -> Result<(), String> {
    let predicate = state
        .policy
        .scope_of(user, controls::READ_JOB)
        .await
        .map_err(|e| e.to_string())?;
    let scope = JobScope::from_predicate(user, &predicate);
    if scope == JobScope::None {
        return Ok(());
    }
    // The map counts its own flow in its pass (design 7b8ed079, car 1),
    // so warming it no longer starts a membership generation.
    shared_map(state, user, hours)
        .await
        .map_err(|response| format!("map warmer refused: {}", response.status()))?;
    Ok(())
}

pub(super) async fn shared_map<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    hours: i64,
) -> Result<(Arc<MapReading>, Option<String>), Response> {
    let predicate = state
        .policy
        .scope_of(user, controls::READ_JOB)
        .await
        .map_err(|e| e.into_response())?;
    let scope = JobScope::from_predicate(user, &predicate);
    let estate = if scope == JobScope::All {
        estate_read(state, user).await
    } else {
        EstateRead::Withheld
    };
    let mut key = map_key(user, &scope, &estate, hours);
    if !matches!(scope, JobScope::All | JobScope::None) {
        // THE SET THE SCOPE ADMITS, bound into the key (review run
        // 94784c1a of car dc7a2a00, F1). A narrowed scope stays the same
        // bytes while the packets it admits change — a reassignment takes
        // one out — so the scope alone served a cached map still counting
        // a packet the caller may no longer read. A census that cannot be
        // read answers 503: the guard fails closed, as it did when the
        // membership replay held it (design 7b8ed079).
        use sha2::{Digest, Sha256};
        let census = state
            .jobs
            .scope_census(&scope, MAP_CENSUS_BOUND)
            .await
            .map_err(|why| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({"why":why.to_string()})),
                )
                    .into_response()
            })?;
        let mut digest = Sha256::new();
        for id in census.iter().flatten() {
            digest.update(id.as_bytes());
            digest.update([0x1f]);
        }
        key.push('\u{1f}');
        key.push_str(&hex::encode(digest.finalize()));
    }
    if scope != JobScope::None {
        state.map_readings.remember(user, hours);
    }
    refresh_map(state, user, hours, &key);
    if let Some(reading) = state.map_readings.cache.latest(&key) {
        return Ok((reading, state.map_readings.cache.last_failure(&key)));
    }
    // A cold read may await the already owned flight briefly. Cancelling
    // this waiter never cancels the task that will publish the reading.
    let read = async {
        loop {
            if let Some(reading) = state.map_readings.cache.latest(&key) {
                break Ok::<_, String>(reading);
            }
            if let Some(why) = state.map_readings.cache.last_failure(&key) {
                break Err(why);
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    match tokio::time::timeout(std::time::Duration::from_secs(25), read).await {
        Ok(Ok(reading)) => Ok((reading, state.map_readings.cache.last_failure(&key))),
        Err(_) if state.map_readings.cache.last_failure(&key).is_none() => Err((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({"state":"building","why":"map reading pending; the server is building its first reading","map_as_of":null,"window_hours":hours})),
        ).into_response()),
        result => {
            let why = match result {
                Ok(Err(why)) => why,
                _ => state
                    .map_readings
                    .cache
                    .last_failure(&key)
                    .unwrap_or_else(|| {
                        "map reading pending; the server is building its first reading".into()
                    }),
            };
            Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"why":why,"map_as_of":null,"window_hours":hours})),
            )
                .into_response())
        }
    }
}

pub(super) fn map_value(value: &serde_json::Value, failure: Option<String>) -> serde_json::Value {
    let mut value = value.clone();
    if let Some(object) = value.as_object_mut() {
        object.insert("map_refresh_error".into(), serde_json::json!(failure));
    }
    value
}

pub(super) fn border_value(reading: &MapReading, failure: Option<String>) -> serde_json::Value {
    map_value(&reading.borders, failure)
}

/// The steps of each gate-run that CLOSED in the current window — the
/// only ones whose verdict step can have completed in it (completing
/// `record-verdict` is what closes a run). Read here, for the automation
/// reading alone, rather than in [`read_map_as`], which the borders and
/// the mover share and which needs the runs as rows only. A failed read
/// is refused like every step read of the map's pass, never a gate
/// region that reads as moved by nobody.
async fn gate_run_steps<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    gate_runs: &[Job],
    w: &regions::Windows,
) -> Result<Vec<(Job, Vec<Step>)>, Response> {
    let closed = gate_runs.iter().filter(|j| {
        j.status == JobStatus::Closed && regions::closed_at(j).is_some_and(|at| w.current(at))
    });
    rows_with_steps(state.jobs.as_ref(), closed.cloned().collect())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())
}

/// Everything ONE pass over the map's rows read, owned. Both
/// read-models over that pass — the regions (design 0524fc95) and the
/// borders (`super::borders`, design d2154293) — are functions of THESE
/// rows, never a second set of queries free to disagree with them
/// (which is the defect the regions read was built to end).
pub(super) struct MapRows {
    internal_protocols: Option<regions::PinnedProtocols>,
    read: super::yard::YardRead,
    closed_trains: Vec<(Job, Vec<Step>)>,
    cars: Vec<(Job, Vec<Step>)>,
    gate_runs: Vec<Job>,
    /// Every inbound row, open ones with their steps — see
    /// [`read_inbound`].
    inbound: Option<Vec<(Job, Vec<Step>)>>,
    /// The kinds those rows were asked for; `None` when the registry was
    /// not read.
    inbound_kinds: Option<Vec<String>>,
    stations: Option<Vec<StationReading>>,
    /// THE RUNNERS' EVIDENCE (design d2154293, car 5). A runner leaves
    /// no heartbeat this process can read — only the ops-requests it
    /// answered. `None` on any failed read, which the machine reports
    /// as unknown rather than as an idle runner.
    ops_requests: Option<Vec<(Job, Vec<Step>)>>,
    /// WHICH HOSTS SHOULD HAVE ONE (backlog 49ed87b4). The evidence
    /// above can only name the runners that HAPPENED to answer
    /// something, so a host that died is drawn nowhere — and an absent
    /// glyph is indistinguishable from a runner that does not exist.
    /// The estate registry is the independent statement of what should
    /// be there. `None` on a failed read: one unknown machine, never an
    /// estate with no runners in it.
    runner_hosts: Option<Vec<RunnerHost>>,
    /// THE SHOP FLOOR'S RUNS (backlog 94c6ffd0): the `agent-run`
    /// packets open or closed within reach. Steps ride the OPEN ones
    /// only — they are what says a run has finished without reporting —
    /// and there are at most a registry's worth of those.
    agent_runs: Option<Vec<(Job, Vec<Step>)>>,
    /// The crews standing on it: the open `work-session` packets.
    sessions: Option<Vec<Job>>,
    /// THE PUBLISH REGION'S PACKETS (design cb38d806): the newest
    /// `publish-to-github` packets with their steps — the pull request,
    /// its scan reading and the mirror heads that say whether anyone
    /// merged it. NOT windowed: a PR nobody merged is what the region
    /// exists to show, and it outlives every window. `None` on a failed
    /// read — a troubled region, never a mirror that reads as current.
    publish_packets: Option<Vec<(Job, Vec<Step>)>>,
    /// Whether `agent_runs` holds every OPEN run rather than a page cut
    /// at [`MAX_LIMIT`]: the top board reads a missing open run as a
    /// claim with no run, so it judges only a whole read (backlog
    /// 8e9d3723). The closed tail beside them is read apart and does
    /// not cut them (backlog e2519eca).
    agent_runs_whole: bool,
    /// The bound those runs are read against, from the agents registry.
    run_capacity: Option<usize>,
    /// Display-only capacity by registered model class from account pools.
    account_slot_measures: Vec<regions::Measure>,
    /// Every id an agent acts as — the agents registry's ids and their
    /// aliases (backlog 8e9d3723): the top board judges a claimed
    /// step's run only where an agent holds it. `None` when the registry
    /// is unwired or unread.
    agent_ids: Option<std::collections::BTreeSet<String>>,
    /// THE DOCK'S ORDERING EDGES (backlog 4142d821): each predecessor a
    /// parked car declares, read by id the way the conductor reads it —
    /// found, absent, or unreadable, one reading per id.
    predecessors: Vec<(String, crate::car::Predecessor)>,
    /// WHAT OUTRANKS REGULAR ORDER (backlog 74569e94, design ea906603
    /// Q1): the open real packets of each priority that drains before
    /// standard, with their steps — see [`read_outranking`]. `None` on
    /// a failed read: the board says it could not read the list, never
    /// that nothing outranks.
    outranking: Option<Vec<(Job, Vec<Step>)>>,
    /// The runs the outranking claims name on their `agent_run` edge that
    /// `agent_runs` does not carry, closed ones included
    /// ([`read_named_runs`], backlog 06a6a11a).
    named_runs: crate::outranks::NamedRuns,
    /// Whether the car and gate pages contained every row in the yard window.
    handoffs_whole: bool,
    /// THE CALLER'S POLICY SCOPE READS NO PACKETS (backlog e5f7b51e) —
    /// which is what a request with no identity is. The rows above are
    /// then the empty map; a read beside them that is not scoped by
    /// packet (the borders' machine firing records) must withhold its
    /// half from this caller too, or the empty map is only half a gate.
    /// Read off the TRANSLATED scope (`JobScope::None`), not the policy's
    /// answer: a department grant held outside its department is a
    /// predicate that reads no packets (review 500f8a23, backlog 0964ba80).
    pub(super) reads_no_packets: bool,
    /// THE CALLER'S POLICY SCOPE READS EVERY PACKET (backlog 070de88c):
    /// `JobScope::All`, which the mover's own pass is too. A read beside
    /// the rows that is not scoped by packet — the moves record's
    /// crossings, the estate registry's hosts — is made only for such a
    /// caller: a NARROWED scope gets its own packets in the rows above
    /// and nothing that would describe everyone else's.
    pub(super) reads_every_packet: bool,
    /// When the flow reading the stations count from was taken — `None`
    /// when none was read. Shared between map reads for its lifetime
    /// (backlog b852ec37), so both read-models state it beside `now`.
    pub(super) flow_as_of: Option<chrono::DateTime<chrono::Utc>>,
}

impl MapRows {
    /// The unassigned build steps MY WORK cannot see (dd49f300). Use the
    /// existing board reads, which cover urgent and emergency real work.
    /// A scoped or capped run list cannot establish that a run is gone.
    fn stranded_builds(&self) -> serde_json::Value {
        use serde_json::json;

        let (packets, runs) = match (&self.outranking, &self.agent_runs) {
            _ if !self.reads_every_packet => return json!({"state": "withheld"}),
            (Some(_), Some(_)) if !self.agent_runs_whole => {
                return json!({"state": "open-runs-capped"});
            }
            (Some(_), Some(_)) if !self.handoffs_whole => {
                return json!({"state": "handoffs-capped"});
            }
            (Some(packets), Some(runs)) => (packets, runs),
            _ => return json!({"state": "unread"}),
        };
        // A gate-run row binds the handoff to the builder that sent it.
        // Early cars already name a builder before launch, and an
        // adopted car can retain a prior builder's gate stamp. For
        // gates outside the window, use the exact run's durable stamp.
        let handed_off: std::collections::HashSet<_> = self
            .gate_runs
            .iter()
            .filter_map(|job| job.metadata[crate::agent_runs::EDGE_KEY].as_str())
            .collect();
        let mut count = 0;
        let mut unread = 0;
        for (job, steps) in packets.iter().filter(|(job, _)| job.kind == "backlog-item") {
            if build_wait_declared(&job.metadata) {
                continue;
            }
            let packet = job.id.to_string();
            for step in steps.iter().filter(|step| {
                step.status == boss_core::job::StepStatus::Active
                    && step.assignee_id.is_none()
                    && step.spec_slug.as_deref() == Some("build")
                    && !build_wait_declared(&step.metadata)
            }) {
                let edge = step.metadata[crate::agent_runs::EDGE_KEY].as_str();
                if edge.is_some_and(|edge| handed_off.contains(edge))
                    || runs.iter().any(|(run, _)| {
                        run.status == JobStatus::Open
                            && crate::outranks::run_names(run, &packet, step)
                    })
                {
                    continue;
                }
                let Some(edge) = edge.and_then(|edge| uuid::Uuid::parse_str(edge.trim()).ok())
                else {
                    unread += 1;
                    continue;
                };
                let run = runs
                    .iter()
                    .map(|(run, _)| run)
                    .chain(&self.named_runs.runs)
                    .find(|run| run.id == boss_core::job::JobId::from_uuid(edge));
                match run {
                    Some(run)
                        if run.kind == crate::agent_budget::RUN_KIND
                            && crate::outranks::run_names(run, &packet, step) =>
                    {
                        match run.status {
                            JobStatus::Closed | JobStatus::Cancelled
                                if !build_wait_declared(&run.metadata)
                                    && crate::gate_handoff::stamp_for(
                                        &run.metadata,
                                        &run.id.to_string(),
                                    )
                                    .is_none() =>
                            {
                                count += 1;
                            }
                            JobStatus::Draft => unread += 1,
                            _ => {}
                        }
                    }
                    _ => unread += 1,
                }
            }
        }
        json!({"state": "read", "count": count, "unread": unread})
    }

    /// The top board's first row, over this pass's own rows: the
    /// outranking packets, the stations the marshalling region was
    /// judged on for where each stands, and the shop floor's open runs
    /// for whether a claimed step is being worked (backlog 8e9d3723).
    ///
    /// The runs are handed over only when they were read whole AND by a
    /// caller who reads every packet: a run outside a narrowed scope, or
    /// past a cut page, would read as a claim with no run — a confident
    /// wrong "stalled". Otherwise every active step says the runs were
    /// unread. The agents registry is not scoped by packet, so it rides
    /// whenever it was read: it is what says whether a ready step with
    /// no agent block is held by a person (backlog e2519eca).
    pub(super) fn outranks(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Option<Vec<crate::outranks::Outrank>> {
        // The closed runs the floor's trend reads ride along; the board
        // reads only the open ones.
        let runs = match self.agent_runs.as_deref() {
            Some(open) if self.agent_runs_whole && self.reads_every_packet => {
                Some(crate::outranks::Runs {
                    open,
                    named: &self.named_runs,
                })
            }
            _ => None,
        };
        self.outranking.as_deref().map(|packets| {
            crate::outranks::outranks(
                packets,
                self.stations.as_deref(),
                runs,
                self.agent_ids.as_ref(),
                now,
            )
        })
    }

    /// The rows as the pure aggregations take them.
    pub(super) fn inputs(
        &self,
        now: chrono::DateTime<chrono::Utc>,
        window_hours: i64,
    ) -> RegionInputs<'_> {
        RegionInputs {
            internal_protocols: self.internal_protocols.as_ref(),
            status: &self.read.status,
            dock_reading: self.read.dock_reading,
            open_trains: &self.read.open_trains,
            closed_trains: &self.closed_trains,
            cars: &self.cars,
            gate_runs: &self.gate_runs,
            inbound: self.inbound.as_deref(),
            stations: self.stations.as_deref(),
            conductor: Some(&self.read.health),
            ops_requests: self.ops_requests.as_deref(),
            runner_hosts: self.runner_hosts.as_deref(),
            agent_runs: self.agent_runs.as_deref(),
            sessions: self.sessions.as_deref(),
            publish_packets: self.publish_packets.as_deref(),
            run_capacity: self.run_capacity,
            predecessors: &self.predecessors,
            now,
            window_hours,
        }
    }
}

fn build_wait_declared(metadata: &serde_json::Value) -> bool {
    let waiting_on = &metadata[crate::block::WAITING_ON];
    crate::block::waits_on(metadata).is_some()
        || crate::step_wait::Declaration::parse(waiting_on).is_some()
        || waiting_on["resource"]
            .as_str()
            .is_some_and(|resource| !resource.trim().is_empty())
        // The affected design-wait item recorded this legacy declaration
        // before the shared packet block carried a reason.
        || metadata
            .pointer("/completion_contract_design/design")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|design| uuid::Uuid::parse_str(design).is_ok())
}

/// The map's read sequence. A caller whose scope is empty gets an
/// empty, well-formed map rather than a 403 — the same read gate every
/// queue surface keeps — so this answers empty rows, not an error.
pub(super) async fn read_map<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    now: chrono::DateTime<chrono::Utc>,
    window_hours: i64,
) -> Result<MapRows, Response> {
    let predicate = match state.policy.scope_of(user, controls::READ_JOB).await {
        Ok(p) => p,
        Err(e) => {
            return Err(e.into_response());
        }
    };
    // THE TRANSLATED SCOPE DECIDES, not the policy's own answer (review
    // 500f8a23 of backlog 0964ba80). A department grant held outside its
    // department is a predicate, not `None`, and translates to an EMPTY
    // scope: it read no packets, but was handed the reads beside them
    // that are gated on reading none. `Predicate::None` translates to
    // the same empty scope, so one test covers both.
    let scope = JobScope::from_predicate(user, &predicate);
    if matches!(scope, crate::port::JobScope::None) {
        return Ok(MapRows {
            internal_protocols: Some(Default::default()),
            read: empty_read(),
            closed_trains: Vec::new(),
            cars: Vec::new(),
            gate_runs: Vec::new(),
            inbound: Some(Vec::new()),
            inbound_kinds: Some(Vec::new()),
            stations: Some(Vec::new()),
            ops_requests: Some(Vec::new()),
            runner_hosts: Some(Vec::new()),
            agent_runs: Some(Vec::new()),
            agent_runs_whole: true,
            sessions: Some(Vec::new()),
            publish_packets: Some(Vec::new()),
            run_capacity: None,
            account_slot_measures: Vec::new(),
            agent_ids: None,
            predecessors: Vec::new(),
            outranking: Some(Vec::new()),
            named_runs: crate::outranks::NamedRuns::default(),
            handoffs_whole: true,
            reads_no_packets: true,
            reads_every_packet: false,
            flow_as_of: None,
        });
    }
    // THE ESTATE'S OWN QUESTION (backlog 0964ba80): the registry's hosts
    // are drawn only for a caller `/api/estate/nodes` would answer — Read
    // on `estate` at scope all — and asked only of a caller who reads
    // every packet, the only one the hosts are drawn for at all.
    let estate = if matches!(scope, crate::port::JobScope::All) {
        estate_read(state, user).await
    } else {
        EstateRead::Withheld
    };
    let mut rows = read_map_as(
        state,
        user,
        scope,
        estate,
        now,
        window_hours,
        StationFlow::Counted,
    )
    .await?;
    // The dock counts its held cars by what each is OWED (backlog
    // 8493ca22), read here and not in `read_map_as`: the mover shares
    // that pass and reads none of it.
    super::release::with_owed(state, user, &mut rows.read.status).await;
    Ok(rows)
}

/// Whether a map read counts each station's flow. It is counted over the
/// step record — the steps that became ready and completed in this window
/// and the previous one ([`crate::station_window`], design 7b8ed079 car
/// 1) — and no longer read from the membership replay projection, which
/// went stale on 2026-10-30 and left 33 stations unjudged (b3572a26).
pub(super) enum StationFlow {
    /// Counted in this pass, from one read of the window's steps.
    Counted,
    /// Not read: the mover's placement reads station MEMBERSHIP, which
    /// comes from the open packets, and never `served`. Measured
    /// 2026-10-19, its readings were about a third of the map's reads,
    /// and each paid for two passes it discarded. Every station then
    /// reads `served: None` with no reason named — a reading no page
    /// draws, because no page reads the map this way.
    NotRead,
}

/// Whether the map may draw the estate registry's hosts for a caller.
#[derive(Debug)]
pub(super) enum EstateRead {
    /// Policy grants Read on `estate` at scope all — what the registry
    /// door itself requires. The mover, which reads as the service
    /// itself over the whole yard, reads it too.
    Granted,
    /// Refused — by the estate grant, or by a packet scope below full.
    /// The map draws no host: the empty list, never an unread estate.
    Withheld,
    /// The policy service could not be asked: which hosts should have a
    /// runner is unknown, and the plant says so.
    Unasked,
}

/// The open packets without the trains that closed since they were read.
/// `open_trains` is every open train, read later: a train it does not
/// hold has closed, and a refused board closes in seconds with no later
/// read to say so (backlog c7b94734).
fn trains_still_open(
    packets: Vec<(Job, Vec<Step>)>,
    open_trains: &[(Job, Vec<Step>)],
) -> Vec<(Job, Vec<Step>)> {
    packets
        .into_iter()
        .filter(|(job, _)| {
            job.kind != "pr-train" || open_trains.iter().any(|(train, _)| train.id == job.id)
        })
        .collect()
}

/// The estate grant, asked as `/api/estate/nodes` asks it — through
/// [`super::jobs::estate_read_refusal`], the one place that question is
/// written, so the map and the registry door cannot disagree about who
/// reads the estate. Its refusal is a 403; any other answer is the
/// policy service failing to answer.
async fn estate_read<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
) -> EstateRead {
    match super::jobs::estate_read_refusal(state, user, "the estate's runner hosts").await {
        None => EstateRead::Granted,
        Some(refusal) if refusal.status() == StatusCode::FORBIDDEN => EstateRead::Withheld,
        Some(_) => EstateRead::Unasked,
    }
}

/// The map's read sequence within a scope already decided — the caller's
/// ([`read_map`]), or the whole yard for the moves record's mover, which
/// reads as the service itself (`super::moves::run_mover`) so that its
/// placement is the partition every region is pinned to, not a policy
/// scope's slice of it.
pub(super) async fn read_map_as<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    scope: crate::port::JobScope,
    estate: EstateRead,
    now: chrono::DateTime<chrono::Utc>,
    window_hours: i64,
    flow: StationFlow,
) -> Result<MapRows, Response> {
    // Whether this caller reads every packet — the one answer every read
    // below that is not scoped by packet is gated on, and the value
    // `MapRows::reads_every_packet` carries to the read-models.
    let reads_every_packet = matches!(scope, crate::port::JobScope::All);
    // The cadence record's firings — the conductor machine's heartbeat
    // and NEXT UP's last board — only for a scope that reads every
    // packet, the rule `/api/yard/status` keeps (backlog d0058c92). The
    // mover reads as the service itself, at `All`, so its pass is whole.
    let firings = if reads_every_packet {
        super::yard::Firings::Read
    } else {
        super::yard::Firings::Withheld
    };
    let mut lap = Lap::start();
    // THE OPEN PACKETS, WITH THEIR STEPS, READ ONCE (design 62de32ae
    // decision 4) AND READ FIRST. The stations are judged over them, and
    // the same steps say which inbound packets have been taken in — the
    // line between receiving and marshalling — so the partition costs no
    // second read. Unread → `None`, which the stations report as unread;
    // the inbound read then fetches its own steps rather than guess.
    //
    // FIRST, because marshalling is the remainder: what stands at a
    // station and in no other region. Every later read is newer and wins
    // (`regions::Lookups::of`). Read after the yard's own lists, as they
    // were until backlog c7b94734, a gate-run or train opened in between
    // stood at a station and in no list, so the map drew it in
    // marshalling and then crossing to the gates — 20 moves a day that
    // no protocol declares, each within six seconds of the filing.
    let active = super::stations::active_rows(state.as_ref()).await;
    let open_packets =
        super::stations::resolved_open_packets(state.as_ref(), scope.clone(), &active)
            .await
            .ok();
    lap.mark("open_packets");
    // The tails reach back two windows: this one and the previous.
    let reach = (now - chrono::Duration::hours(2 * window_hours)).date_naive();
    let tail =
        |kind: &str, status: Option<JobStatus>, contains: Option<serde_json::Value>| JobFilter {
            kind: Some(kind.to_string()),
            status,
            closed_since: Some(reach),
            metadata_contains: contains,
            scope: scope.clone(),
            ..Default::default()
        };

    // THREE LANES SIDE BY SIDE (backlog aad6c5db). Read one after another,
    // everything below took 5.3 s in the middle on 2026-12-28, and its
    // longest chain, the yard and then the cars, about 2 s. Nothing in
    // one lane needs another's answer, and all three start after the open
    // packets, so every list here is still newer than they are. What needs
    // two lanes is read when all three are done.
    //
    // The yard holds three of the pool's connections at most and each
    // other lane one, so a pass holds five of the twenty.
    //
    // `join!` and not spawned tasks, as the yard's own lanes are: a caller
    // who goes away drops all three, and all three are waited for, so a
    // read that failed is answered in the order written here.
    let unread = |e: crate::port::JobsError| {
        (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
    };
    let closed = |rows: Vec<Job>| -> Vec<Job> {
        rows.into_iter()
            .filter(|j| j.status == JobStatus::Closed)
            .collect()
    };
    let yard_lane = async {
        let mut lap = Lap::start();
        let read = read_yard(state, user, scope.clone(), firings, now).await?;
        lap.mark("yard");

        // Cars: live OR closed within reach, in one read (`closed_since`
        // combines with `status` as OR), with steps — the shed is a step,
        // and so is the dock wait's start.
        let (car_rows, cars_total) = state
            .jobs
            .list_jobs(
                &tail("ship-a-change", Some(JobStatus::Open), None),
                MAX_LIMIT,
                0,
            )
            .await
            .map_err(unread)?;
        let cars = rows_with_steps(state.jobs.as_ref(), car_rows)
            .await
            .map_err(unread)?;

        // THE DOCK'S ORDERING EDGES (backlog 4142d821, design cf820810 Q7):
        // the predecessor each parked car declares, read by id — the question
        // the conductor asks before it boards the car, asked here so the dock
        // stops promising a train the conductor will refuse.
        let predecessors =
            read_predecessors(state, &scope, &regions::declared_edges(&read.status, &cars)).await;
        lap.mark("cars");
        Ok::<_, Response>((read, cars, cars_total, predecessors, lap))
    };
    let packets_lane = async {
        let mut lap = Lap::start();
        // The receiving yard's inbound packets: the kinds come from the
        // workflow registry (`regions::inbound_kinds`, the receiving page's
        // own rule), real partition only as that page reads them. No
        // registry, or a failed read → `None`: the region says it could not
        // be read rather than counting nothing.
        let inbound_kinds = match state.kind_registry.as_ref() {
            Some(reg) => reg.list_active(None).await.ok(),
            None => None,
        }
        .map(|specs| regions::inbound_kinds(&specs));
        let inbound = match &inbound_kinds {
            Some(kinds) => {
                let filter = JobFilter {
                    kinds: Some(kinds.clone()),
                    status: Some(JobStatus::Open),
                    closed_since: Some(reach),
                    partition: Some(boss_core::partition::Partition::Real),
                    scope: scope.clone(),
                    ..Default::default()
                };
                read_inbound(state, &filter, open_packets.as_deref()).await
            }
            None => None,
        };
        lap.mark("inbound");

        // WHAT OUTRANKS REGULAR ORDER (backlog 74569e94): narrowed in the
        // query, one priority at a time, every page of each.
        let outranking =
            read_outranking(state, scope.clone(), open_packets.as_deref(), &active).await;
        lap.mark("outranking");

        // The marshalling stations: every station but the dock (a region of
        // its own), bound to the caller as `/api/stations/load` binds them,
        // over the caller's open packets; and each station's counted flow in
        // this window and the previous, from ONE read of the steps that became
        // ready or completed in the two (design 7b8ed079, car 1) — or none,
        // for a reader that places packets only (`flow`). Its steps are
        // resolved against the active rows as the open packets' are, so a
        // station counts what it would hold. Unread → `None`.
        let window = match flow {
            StationFlow::Counted if state.stations.is_some() => Some(
                state
                    .jobs
                    .station_window_packets(now - chrono::Duration::hours(2 * window_hours), &scope)
                    .await
                    .map(|packets| resolved_window(packets, &active))
                    .map_err(|e| e.to_string()),
            ),
            _ => None,
        };
        //
        // Each standing step's wait is dated from its RECORDED ready flip —
        // the queue-age read's exact rows, never its `updated_at` lower bound
        // — so a station that served nothing can be judged on whether what
        // stands there is still inside its declared bound (backlog 6254e602).
        // A failed read keeps its error, so each standing step says the read
        // failed rather than that the record holds no onset (backlog
        // 35d29890: this read was `.ok()`, and blamed the record).
        let ready = state
            .jobs
            .queue_age(&scope)
            .await
            .map(|rows| {
                rows.into_iter()
                    .filter(|row| row.exact)
                    .map(|row| (row.step_id.to_string(), row.since))
                    .collect::<std::collections::BTreeMap<_, _>>()
            })
            .map_err(|e| e.to_string());
        lap.mark("window_and_queue_age");
        (inbound_kinds, inbound, outranking, window, ready, lap)
    };
    let floor_lane = async {
        let mut lap = Lap::start();
        // Closed trains: the arrivals, narrowed on `outcome` in the query
        // (the recent tail is overwhelmingly refused boards — see
        // `read_yard`'s arrived read), WITH steps for the time at CI and
        // the boarding instant; and the cancellations, rows only — the
        // arrivals region reads `boarded_jobs` and `closed_at` off the
        // metadata to tell a red train from a refused board.
        let trains = |outcome: &str| {
            tail(
                "pr-train",
                None,
                Some(serde_json::json!({ "outcome": outcome })),
            )
        };
        let (arrived, _) = state
            .jobs
            .list_jobs(&trains("arrived"), TAIL_WINDOW, 0)
            .await
            .map_err(unread)?;
        let mut closed_trains = rows_with_steps(state.jobs.as_ref(), closed(arrived))
            .await
            .map_err(unread)?;
        let (cancelled, _) = state
            .jobs
            .list_jobs(&trains("cancelled"), TAIL_WINDOW, 0)
            .await
            .map_err(unread)?;
        closed_trains.extend(closed(cancelled).into_iter().map(|j| (j, Vec::new())));
        lap.mark("closed_trains");

        // Gate-runs: rows only. `opened_at`, `closed_at` and `outcome` are
        // on the metadata, which is all the duration and the reds need.
        let (gate_runs, gates_total) = state
            .jobs
            .list_jobs(
                &tail("gate-run", Some(JobStatus::Open), None),
                TAIL_WINDOW,
                0,
            )
            .await
            .map_err(unread)?;
        lap.mark("gate_runs");

        // THE RUNNERS' EVIDENCE (design d2154293, car 5). A runner leaves
        // no heartbeat this process can read — only the ops-requests it
        // answered — so the newest request of each verb the map draws a
        // runner for is fetched here, with its steps (the `disposition`
        // rides the `execute` step). A failed read is `None`, which the
        // machine reports as unknown rather than as an idle runner.
        //
        // AND WHICH HOSTS SHOULD HAVE A RUNNER (backlog 49ed87b4): the
        // estate registry's own rows, so a host that has answered nothing
        // — including one that died — is still a machine on the map. The
        // evidence read above is widened to the newest request of each such
        // host, because ANY verb it answered proves the loop polled.
        //
        // ONLY FOR A CALLER WHO READS EVERY PACKET (backlog 0f462796 item 1,
        // on the car of 070de88c). The registry is not scoped by packet — it
        // names every host and what it runs — so a narrowed scope is drawn
        // no host from it, the empty list the empty map already carries:
        // its plant shows the runners its OWN ops-requests evidence, and
        // never "the estate could not be read", which would be a failure's
        // words for a refusal.
        //
        // AND ONLY FOR A CALLER THE ESTATE DOOR WOULD ANSWER (backlog
        // 0964ba80): reading every packet is not Read on `estate`, which
        // `/api/estate/nodes` asks before it names a host — so a full packet
        // scope the estate grant refuses is drawn none either.
        let runner_hosts = match estate {
            _ if !reads_every_packet => Some(Vec::new()),
            EstateRead::Withheld => Some(Vec::new()),
            EstateRead::Unasked => None,
            EstateRead::Granted => match state.jobs.list_estate_nodes().await {
                Ok(nodes) => Some(regions::runner_hosts_of(&nodes)),
                Err(_) => None,
            },
        };
        let host_ids: Vec<String> = runner_hosts
            .iter()
            .flatten()
            .map(|h| h.id.clone())
            .collect();
        let ops_requests = newest_ops_requests(state, scope.clone(), reach, &host_ids).await;
        lap.mark("runners");

        // THE SHOP FLOOR (backlog 94c6ffd0): the runs in flight and the
        // ones that closed within reach, the sessions that dispatched them,
        // and the bound the agents registry declares. Each read answers
        // `None` on failure — the region then says it could not be read,
        // rather than drawing a shop with nobody in it.
        let (agent_runs, agent_runs_whole) =
            match read_agent_runs(state, scope.clone(), reach).await {
                Some((rows, whole)) => (Some(rows), whole),
                None => (None, false),
            };
        let sessions = state
            .jobs
            .list_jobs(
                &JobFilter {
                    kind: Some(regions::SESSION_KIND.to_string()),
                    status: Some(JobStatus::Open),
                    scope: scope.clone(),
                    ..Default::default()
                },
                TAIL_WINDOW,
                0,
            )
            .await
            .ok()
            .map(|(rows, _)| rows);
        // THE FLOOR'S BOUND IS THE ROBOT POOLS' (backlog 3e927996): a pool
        // registry that could not be read and one with no robots pool are the
        // same drawing — no bound on the card — and neither is a number the
        // map would have to invent. The agents rows say whose runs draw an
        // account row's slots instead (backlog e97cb864), and which holders
        // are agents, for the top board (backlog 8e9d3723).
        let agent_rows = match state.agent_budget.as_ref() {
            Some(door) => door.agents.list().await.ok(),
            None => None,
        };
        let pool_rows = match state.pools.as_ref() {
            Some(pools) => pools.list_active().await.ok(),
            None => None,
        };
        let run_capacity = pool_rows
            .as_deref()
            .and_then(|pools| regions::run_capacity(pools, agent_rows.as_deref()));
        let account_slot_measures = match (
            reads_every_packet,
            pool_rows.as_deref(),
            agent_rows.as_deref(),
        ) {
            (true, Some(pools), Some(agents)) => regions::account_slot_measures(pools, agents),
            _ => Vec::new(),
        };
        let agent_ids = agent_rows.map(|rows| {
            rows.into_iter()
                .flat_map(|r| std::iter::once(r.id).chain(r.aliases))
                .collect::<std::collections::BTreeSet<String>>()
        });
        lap.mark("shop_floor");

        // THE PUBLISH REGION (design cb38d806): the newest publish packets,
        // with steps. No `closed_since` — a pull request nobody merged is
        // exactly what this region shows, and it outlives any window; the
        // page cap below is the only bound, and it is generous against a
        // DAILY cadence.
        let publish_packets = read_publish_packets(state, scope.clone()).await;
        lap.mark("publish");
        Ok::<_, Response>((
            (closed_trains, gate_runs, gates_total),
            (runner_hosts, ops_requests),
            (agent_runs, agent_runs_whole, sessions),
            (run_capacity, account_slot_measures, agent_ids),
            publish_packets,
            lap,
        ))
    };
    let (yard_lane, packets_lane, floor_lane) = tokio::join!(yard_lane, packets_lane, floor_lane);
    let (read, cars, cars_total, predecessors, yard_lap) = yard_lane?;
    let (inbound_kinds, inbound, outranking, window, ready, packets_lap) = packets_lane;
    let (
        (closed_trains, gate_runs, gates_total),
        (runner_hosts, ops_requests),
        (agent_runs, agent_runs_whole, sessions),
        (run_capacity, account_slot_measures, agent_ids),
        publish_packets,
        floor_lap,
    ) = floor_lane?;
    lap.take_lanes([yard_lap, packets_lap, floor_lap]);

    let handoffs_whole = usize::try_from(cars_total) == Ok(cars.len())
        && usize::try_from(gates_total) == Ok(gate_runs.len());

    let open_packets = open_packets.map(|packets| trains_still_open(packets, &read.open_trains));
    let stations = marshalling_stations(
        state,
        user,
        open_packets.as_deref(),
        ready.as_ref().map_err(String::as_str),
        window.map(|read| read.map(|packets| (packets, regions::Windows::of(now, window_hours)))),
    )
    .await;
    let (stations, flow_as_of) = match stations {
        Some((readings, as_of)) => (Some(readings), as_of),
        None => (None, None),
    };
    lap.mark("stations");

    let named_runs = match (&outranking, &agent_runs) {
        (Some(packets), Some(runs)) if agent_runs_whole && reads_every_packet => {
            read_named_runs(state, packets.iter().flat_map(|(_, s)| s), runs).await
        }
        _ => crate::outranks::NamedRuns::default(),
    };
    lap.mark("named_runs");

    // The open packets' pinned versions too: a step standing at a station
    // is judged against the bound ITS packet's protocol declares, never
    // today's active row (backlog 6254e602).
    let internal_protocols = read_internal_protocols(
        state.kind_registry.as_deref(),
        cars.iter()
            .map(|(job, _)| job)
            .chain(gate_runs.iter())
            .chain(open_packets.iter().flatten().map(|(job, _)| job)),
    )
    .await;
    lap.mark("protocols");
    lap.report_if_slow();
    Ok(MapRows {
        internal_protocols,
        read,
        closed_trains,
        cars,
        gate_runs,
        inbound,
        inbound_kinds,
        stations,
        ops_requests,
        runner_hosts,
        agent_runs,
        agent_runs_whole,
        sessions,
        publish_packets,
        run_capacity,
        account_slot_measures,
        agent_ids,
        predecessors,
        outranking,
        named_runs,
        handoffs_whole,
        reads_no_packets: matches!(scope, crate::port::JobScope::None),
        reads_every_packet,
        flow_as_of,
    })
}

/// A map read slower than this names where its time went (backlog
/// b852ec37): on 2026-10-21 regions and borders ran 127-187 s and the
/// only way to find the cost was to time narrower endpoints from outside.
/// Silent below it, so a healthy map logs nothing per tick.
const SLOW_MAP_READ: std::time::Duration = std::time::Duration::from_secs(5);

/// Each phase of one map pass and its elapsed milliseconds — the
/// per-read profile the slow-read line carries.
pub(super) struct Lap {
    started: std::time::Instant,
    last: std::time::Instant,
    phases: Vec<(&'static str, u128)>,
}

impl Lap {
    pub(super) fn start() -> Self {
        let now = std::time::Instant::now();
        Self {
            started: now,
            last: now,
            phases: Vec::new(),
        }
    }

    pub(super) fn mark(&mut self, phase: &'static str) {
        let now = std::time::Instant::now();
        self.phases
            .push((phase, now.duration_since(self.last).as_millis()));
        self.last = now;
    }

    /// The phases of lanes that ran side by side, ended now. Their times
    /// overlap, so the phases of such a pass add up to more than `total`.
    pub(super) fn take_lanes<const N: usize>(&mut self, lanes: [Lap; N]) {
        self.phases
            .extend(lanes.into_iter().flat_map(|lane| lane.phases));
        self.last = std::time::Instant::now();
    }

    /// The profile as a payload carries it: every phase's milliseconds
    /// by name, and the `total` so far.
    pub(super) fn phases_ms(&self) -> serde_json::Value {
        let mut out: serde_json::Map<String, serde_json::Value> = self
            .phases
            .iter()
            .map(|(phase, ms)| ((*phase).to_string(), serde_json::json!(*ms as u64)))
            .collect();
        out.insert(
            "total".into(),
            serde_json::json!(self.started.elapsed().as_millis() as u64),
        );
        serde_json::Value::Object(out)
    }

    pub(super) fn report_if_slow(&self) {
        let total = self.started.elapsed();
        if total >= SLOW_MAP_READ {
            tracing::warn!(
                total_ms = total.as_millis() as u64,
                phases = ?self.phases,
                "a yard map read was slow; phases name where its time went"
            );
        }
    }
}

/// The open REAL packets whose priority outranks regular order
/// ([`crate::outranks::outranking_ranges`]: every band whose
/// `outranks_standard` flag is set, by its range over the number), each
/// with its steps.
///
/// Narrowed in the query — `JobFilter::priority_range` since backlog
/// 9ca42fe5; it asked for `emergency` and `urgent` by exact priority
/// before, and so never fetched a 750, which is Critical (review
/// 7014e0c5 of car b1a0a277). The exact-priority filter was the one the
/// Postgres adapter ignored until this read became its first caller —
/// and read
/// to the last page ([`list_every`]): measured 2026-09-27, 17 of 460 open
/// packets were urgent, and a board drawn off one page of the open set
/// would be a floor that does not say it is one. Real partition only: a
/// simulated emergency is the sim's work, not the operator's. The steps
/// come from `open`, the pass's resolved open packets, where that page
/// carried the packet; a packet past it is read on its own and resolved
/// against `active` the way that pass resolves its own, so whether a
/// ready step carries an agent block (backlog e2519eca) is one answer
/// whichever read carried it. `None` on any failed read.
async fn read_outranking<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    scope: crate::port::JobScope,
    open: Option<&[(Job, Vec<Step>)]>,
    active: &std::collections::BTreeMap<String, crate::registry::WorkflowSpec>,
) -> Option<Vec<(Job, Vec<Step>)>> {
    let steps_of: std::collections::HashMap<String, &Vec<Step>> = open
        .into_iter()
        .flatten()
        .map(|(j, s)| (j.id.to_string(), s))
        .collect();
    let mut out = Vec::new();
    // A registry that does not validate leaves the board unread (`None`),
    // never an empty board that says nothing outranks.
    for range in crate::outranks::outranking_ranges()? {
        let filter = JobFilter {
            status: Some(JobStatus::Open),
            priority_range: Some(range),
            partition: Some(boss_core::partition::Partition::Real),
            scope: scope.clone(),
            ..Default::default()
        };
        for job in list_every(state, &filter).await.ok()? {
            let steps = match steps_of.get(&job.id.to_string()) {
                Some(steps) => (*steps).clone(),
                None => crate::agent_spec::resolved_steps(
                    &state.jobs.list_steps(&job.id).await.ok()?,
                    active.get(&job.kind),
                ),
            };
            out.push((job, steps));
        }
    }
    Some(out)
}

/// NEXT UP (backlog 74569e94, design ea906603 Q3): the yard status this
/// pass built — the boarding block and the trains — plus the credentials
/// registry, folded by [`crate::next_up::next_up`].
///
/// The registry failing, or not wired, is a row saying so — never a row
/// missing. A caller whose scope reads no packets gets the empty map's
/// empty row and the registry is not read for it: it is not scoped by
/// packet, so reading it would be half a gate (e5f7b51e).
///
/// NOR FOR ONE WHOSE SCOPE READS SOME PACKETS BUT NOT ALL (backlog
/// 0964ba80) — the rule the crossings and the estate hosts keep
/// (070de88c). The registry names every credential and where it is
/// stored, and does not narrow to a caller's packets. Such a caller keeps
/// the rows its own packets give, and the registry stands as a row saying
/// WITHHELD.
async fn read_next_up<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    rows: &MapRows,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<crate::next_up::NextEvent> {
    if rows.reads_no_packets {
        return Vec::new();
    }
    if !rows.reads_every_packet {
        return crate::next_up::next_up(&crate::next_up::NextUpInputs {
            yard: &rows.read.status,
            credentials: &Ok(Vec::new()),
            withheld: Some(NEXT_UP_WITHHELD),
            now,
        });
    }
    let credentials = match state.credentials.as_ref() {
        Some(registry) => registry
            .list()
            .await
            .map_err(|e| format!("reading the credentials registry: {e}")),
        None => Err("no credentials registry is wired to this jobs API".to_string()),
    };
    crate::next_up::next_up(&crate::next_up::NextUpInputs {
        yard: &rows.read.status,
        credentials: &credentials,
        withheld: None,
        now,
    })
}

/// Why NEXT UP withholds the credentials registry from a narrowed scope
/// (backlog 0964ba80).
const NEXT_UP_WITHHELD: &str = "this caller's policy scope does not read every packet, and \
                                this source is not scoped by packet";

/// Each declared predecessor, read the way the conductor reads it
/// (`edge_hold` in boss-cli's conductor): a row that came back is
/// `Found` with its steps, a row the store does not hold is `Absent`,
/// and every failure is `Unreadable` — which the dock, like the
/// conductor, counts as HELD and says it could not read (backlog
/// c303aa90). One failed read therefore never fails the map, and never
/// reads as "no such car" either.
///
/// READ BY ID, JUDGED AGAINST THE CALLER'S SCOPE (review 500f8a23 of
/// backlog 0964ba80). The id comes off the caller's own car, but the row
/// it names may be another owner's, and the hold reason names a found
/// predecessor by branch and says where it stands. A row the caller's
/// scope does not admit is `Unscoped`: judged by the same predicates, so
/// the car still reads as held, and described by nothing.
async fn read_predecessors<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    scope: &crate::port::JobScope,
    ids: &[String],
) -> Vec<(String, crate::car::Predecessor)> {
    use crate::car::Predecessor;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let reading = match parse_job_id(id) {
            // The edge is ref-checked and prefix-normalised at the write,
            // so a stored value that is not an id is a malformed stamp: a
            // fact about the stored reference that no retry clears, so it
            // is the hold a person fixes, beside the id the store does not
            // hold (design 87c7a624 D3) — never an unread wait.
            None => Predecessor::Absent,
            Some(job_id) => match state.jobs.get_job(&job_id).await {
                Ok(None) => Predecessor::Absent,
                Err(e) => Predecessor::Unreadable(e.to_string()),
                Ok(Some(job)) => match state.jobs.list_steps(&job.id).await {
                    Ok(steps) if scope.admits(&job) => {
                        Predecessor::Found(regions::packet_value(&job, &steps))
                    }
                    Ok(steps) => Predecessor::Unscoped(regions::packet_value(&job, &steps)),
                    Err(e) => Predecessor::Unreadable(e.to_string()),
                },
            },
        };
        out.push((id.clone(), reading));
    }
    out
}

/// How many publish packets the map reads. The cadence is daily, so
/// this is a season of them — and a limit is not a filter: the merge
/// test below reads every mirror head in the page, and a page that
/// ended mid-history could call a merged PR open. Well clear of that.
const PUBLISH_TAIL: i64 = 60;

/// The publish packets, newest first, with their steps — the pull
/// request and its snapshot ride `open-pr`, the scan reading rides
/// `read-checks`, and the judgement is `judge-checks`'s status. `None`
/// on any failed read: the region then says the read failed rather
/// than drawing a mirror with nothing outstanding.
async fn read_publish_packets<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    scope: crate::port::JobScope,
) -> Option<Vec<(Job, Vec<Step>)>> {
    let filter = JobFilter {
        kind: Some(regions::PUBLISH_KIND.to_string()),
        scope,
        ..Default::default()
    };
    let (rows, _) = state.jobs.list_jobs(&filter, PUBLISH_TAIL, 0).await.ok()?;
    rows_with_steps(state.jobs.as_ref(), rows).await.ok()
}

/// EVERY ROW A FILTER MATCHES, page after page, each id once — the
/// shared [`crate::list_every::list_every`] at the jobs API's own page
/// size. A limit is not a filter. The receiving read took ONE page of
/// `MAX_LIMIT` and counted what came back: measured 2026-09-24, 565
/// backlog-items had closed in two days and ~230 stood open, so a week's
/// window was past the page and the region's count was a floor that did
/// not say it was one (the receiving yard's own board said so in words —
/// "only 500 were read; the counts below are floors"; design 62de32ae
/// decision 4). The loop that answers it lived here until the station
/// reads needed it too (backlog f71d1e81), and is now the one copy.
async fn list_every<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    filter: &JobFilter,
) -> Result<Vec<Job>, crate::port::JobsError> {
    crate::list_every::list_every(state.jobs.as_ref(), filter, MAX_LIMIT).await
}

/// The receiving yard's inbound packets — every one the filter matches,
/// never a page of them ([`list_every`]) — with the steps of each OPEN
/// one: [`regions::taken_in`] reads them to say whether the packet is
/// still in receiving or has crossed into marshalling (design 62de32ae
/// decision 4). The steps come from `open`, the open packets this pass
/// already read; a row that page did not carry is read on its own, so a
/// packet is never judged on steps nobody read. A CLOSED row (every one
/// closed within two windows) carries its steps too: it stands in no
/// region, but its intake step's completion is a crossing of the
/// receiving -> marshalling border ([`regions::taken_in_at`]), and a
/// packet taken in and closed inside the window would otherwise be a
/// crossing nobody counted — the rail used to count the close instead,
/// a different event on most kinds (design 62de32ae). `None` on any
/// failed read: an unread intake is troubled, never an empty one.
async fn read_inbound<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    filter: &JobFilter,
    open: Option<&[(Job, Vec<Step>)]>,
) -> Option<Vec<(Job, Vec<Step>)>> {
    let rows = list_every(state, filter).await.ok()?;
    let steps_of: std::collections::HashMap<String, &Vec<Step>> = open
        .into_iter()
        .flatten()
        .map(|(j, s)| (j.id.to_string(), s))
        .collect();
    let carried = |job: &Job| match steps_of.get(&job.id.to_string()) {
        Some(steps) if job.status == JobStatus::Open => Some((*steps).clone()),
        _ => None,
    };
    // Every row that page did not carry, in one read: asked one at a time,
    // each packet closed in two windows was a statement (backlog aad6c5db).
    let missing = rows.iter().filter(|job| carried(job).is_none());
    let mut read: std::collections::HashMap<_, _> =
        rows_with_steps(state.jobs.as_ref(), missing.cloned().collect())
            .await
            .ok()?
            .into_iter()
            .map(|(job, steps)| (job.id, steps))
            .collect();
    Some(
        rows.into_iter()
            .map(|job| {
                let steps = carried(&job)
                    .or_else(|| read.remove(&job.id))
                    .unwrap_or_default();
                (job, steps)
            })
            .collect(),
    )
}

/// The shop floor's runs: open ones WITH their steps (a run that
/// finished without reporting is a `building` done over a `reported`
/// still open), plus the ones that closed within reach as rows — the
/// trend reads its two instants off the metadata. `None` on any failed
/// read: an unread floor is troubled, never empty. Beside the rows,
/// whether the OPEN runs are every one the filter matched — the top
/// board must not read a run past a cut page as no run at all (backlog
/// 8e9d3723).
///
/// TWO READS, EACH WITH ITS OWN TOTAL (backlog e2519eca item 4). The
/// open runs and the departed ones were one page of [`TAIL_WINDOW`],
/// so two busy days of FINISHED runs cut the page and every claim on
/// the board read unread — measured 2026-10-10 05:10Z at 9 open and 288
/// closed within reach, 297 of the 400. The open runs are bounded by
/// the agents registry's cap, so a page of [`MAX_LIMIT`] holds them;
/// the departed tail, which only the trend reads, keeps its window.
async fn read_agent_runs<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    scope: crate::port::JobScope,
    reach: chrono::NaiveDate,
) -> Option<(Vec<(Job, Vec<Step>)>, bool)> {
    let (mut out, whole) = read_open_runs(state, scope.clone()).await?;
    let closed = closed_runs(state.jobs.as_ref(), scope, reach).await.ok()?;
    out.extend(closed.into_iter().map(|job| (job, Vec::new())));
    Some((out, whole))
}

/// What the map reads off a run that has closed: its two instants (the
/// trend), the packet and step it was opened on, its wait and its
/// hand-off to a gate (`stranded_builds`), and its review (a claim's
/// `delivered`). A reader that needs another key adds it here.
const CLOSED_RUN_KEYS: [&str; 8] = [
    "opened_at",
    "closed_at",
    "packet",
    "step",
    crate::block::WAITING_ON,
    "completion_contract_design",
    crate::gate_handoff::KEY,
    crate::car_release::REVIEW_KEY,
];

/// The runs that closed within reach, cut to [`CLOSED_RUN_KEYS`]. A run
/// carries the brief it was given: read whole, 400 of them were 45 MB on
/// 2026-12-29, 2.4 s of every map, and the map reads none of it (backlog
/// aad6c5db).
async fn closed_runs<R: JobsRepository>(
    jobs: &R,
    scope: crate::port::JobScope,
    reach: chrono::NaiveDate,
) -> Result<Vec<Job>, crate::port::JobsError> {
    let departed = JobFilter {
        kind: Some(crate::agent_budget::RUN_KIND.to_string()),
        scope,
        terminal: Some(true),
        closed_since: Some(reach),
        ..Default::default()
    };
    let (closed, _) = jobs
        .list_jobs_keeping(&departed, Some(&CLOSED_RUN_KEYS), TAIL_WINDOW, 0)
        .await?;
    Ok(closed)
}

/// The OPEN `agent-run` packets with their steps, and whether the page
/// held every one the filter matched — the half of the shop floor a
/// claim's run is judged on ([`crate::outranks::claim_run`]). The top
/// board reads it here and the caller's own queue (`assignments?for=me`,
/// backlog e2519eca item 2) reads it through the same function, so both
/// judge a claim over one read. `None` on any failed read.
pub(super) async fn read_open_runs<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    scope: crate::port::JobScope,
) -> Option<(Vec<(Job, Vec<Step>)>, bool)> {
    let (rows, whole) = list_open_runs(state, scope).await?;
    Some((
        rows_with_steps(state.jobs.as_ref(), rows).await.ok()?,
        whole,
    ))
}

/// The OPEN runs with their steps only when the page held every one —
/// `None` for a cut page, as for a failed read — for a reader that
/// judges nothing on a cut page (the caller's own queue). Wholeness is
/// decided from the list's total BEFORE any run's steps are read
/// (backlog 1927aca5, landed-review da21596d): reading them first cost
/// one sequential read per run on the page, up to [`MAX_LIMIT`], on
/// every `for=me` with an active row, to answer unread. The top board
/// keeps [`read_open_runs`], since the shop floor draws a cut page too.
pub(super) async fn read_whole_open_runs<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    scope: crate::port::JobScope,
) -> Option<Vec<(Job, Vec<Step>)>> {
    let (rows, whole) = list_open_runs(state, scope).await?;
    if !whole {
        return None;
    }
    rows_with_steps(state.jobs.as_ref(), rows).await.ok()
}

/// The runs `steps` name on their `agent_run` edge that `open` does not
/// carry, read by id whatever their status
/// ([`crate::outranks::named_runs`]): the top board and the caller's own
/// queue both read them here, so a reviewer that recorded its verdict and
/// closed reads `delivered` in every section or in none (backlog
/// 06a6a11a).
///
/// A FAILED READ IS UNREAD, NOT ABSENT (review run 5839100c, CHANGES at
/// 85beb6d2). This first answered a storage error with no runs, so each
/// claim it covered read `no-run` and printed STALLED — a delivered
/// current-head review back in the false alarm this read exists to
/// remove. One query reads them all; when it fails, each id is read on
/// its own, so one bad row unreads only its own claim, and an id whose
/// read fails again lands in [`crate::outranks::NamedRuns::unread`]. A
/// read that answers and finds no such run is not unread: that claim
/// outlived its run and still reads `no-run`.
pub(super) async fn read_named_runs<'a, R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    steps: impl IntoIterator<Item = &'a Step>,
    open: &[(Job, Vec<Step>)],
) -> crate::outranks::NamedRuns {
    let ids = crate::outranks::named_runs(steps, open);
    if ids.is_empty() {
        return crate::outranks::NamedRuns::default();
    }
    let error = match state.jobs.get_jobs(&ids).await {
        Ok(runs) => {
            return crate::outranks::NamedRuns {
                runs,
                unread: Vec::new(),
            };
        }
        Err(e) => e,
    };
    tracing::warn!(
        ids = ids.len(),
        error = %error,
        "the runs claims name failed their read together; reading each on its own"
    );
    let mut named = crate::outranks::NamedRuns::default();
    for id in ids {
        match state.jobs.get_job(&id).await {
            Ok(Some(run)) => named.runs.push(run),
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(run = %id, error = %e, "a run a claim names is unread");
                named.unread.push(id);
            }
        }
    }
    named
}

/// One page of the OPEN runs, and whether it held every one the filter
/// matched.
async fn list_open_runs<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    scope: crate::port::JobScope,
) -> Option<(Vec<Job>, bool)> {
    let open = JobFilter {
        kind: Some(crate::agent_budget::RUN_KIND.to_string()),
        status: Some(JobStatus::Open),
        scope,
        ..Default::default()
    };
    let (rows, total) = state.jobs.list_jobs(&open, MAX_LIMIT, 0).await.ok()?;
    let whole = usize::try_from(total).is_ok_and(|t| t <= rows.len());
    Some((rows, whole))
}

/// The empty pass: every read answered, nothing in it.
fn empty_read() -> super::yard::YardRead {
    super::yard::YardRead {
        status: yard::build_status(yard::YardInputs::default()),
        dock_reading: yard::Reading::Read,
        health: yard::conductor_health(None, None, None, None, None),
        gate_runs_truncated: false,
        open_trains: Vec::new(),
        rules: Vec::new(),
        cadence_reading: yard::Reading::Read,
        lap: Lap::start(),
    }
}

/// The newest ops-request of each verb [`regions::runner_verbs`] names
/// and of each host the estate registry declares a runner on, with its
/// steps, and every open request a run is to review, so the run's move is
/// judged from the request it was dispatched on. One windowed read, then
/// one read of the steps of the requests it kept. `None` on ANY failure: an unread runner is not an idle one.
async fn newest_ops_requests<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    scope: crate::port::JobScope,
    reach: chrono::NaiveDate,
    hosts: &[String],
) -> Option<Vec<(Job, Vec<Step>)>> {
    let filter = JobFilter {
        kind: Some("ops-request".to_string()),
        status: Some(JobStatus::Open),
        closed_since: Some(reach),
        scope,
        ..Default::default()
    };
    let (rows, _) = state.jobs.list_jobs(&filter, TAIL_WINDOW, 0).await.ok()?;
    let opened = |j: &Job| {
        j.metadata
            .get("opened_at")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let mut out: Vec<Job> = Vec::new();
    for verb in regions::runner_verbs() {
        let newest = rows
            .iter()
            .filter(|j| j.metadata.get("verb").and_then(serde_json::Value::as_str) == Some(verb))
            .max_by_key(|j| opened(j));
        out.extend(newest.cloned());
    }
    // The same rows again, newest per HOST — whatever verb it was. A
    // request already collected for its verb is not fetched twice.
    for host in hosts {
        let newest = rows
            .iter()
            .filter(|j| {
                j.metadata.get("host").and_then(serde_json::Value::as_str) == Some(host.as_str())
            })
            .max_by_key(|j| opened(j));
        out.extend(
            newest
                .filter(|job| !out.iter().any(|j| j.id == job.id))
                .cloned(),
        );
    }
    let reviewed = |j: &&Job| {
        j.status == JobStatus::Open
            && j.metadata.get("requires_review") == Some(&serde_json::Value::Bool(true))
    };
    for job in rows.iter().filter(reviewed) {
        if !out.iter().any(|j| j.id == job.id) {
            out.push(job.clone());
        }
    }
    rows_with_steps(state.jobs.as_ref(), out).await.ok()
}

/// The station readings the marshalling region is judged on, or `None`
/// when the registry (or the packets under it) could not be read.
///
/// `packets` are the caller's open packets with their steps, resolved
/// against each kind's active row — the SAME member set the load and
/// the queue count (this read listed steps raw until backlog 6c06ef65,
/// so the map drew the agent station 43 short). [`read_map`] reads them
/// once and hands them here and to the inbound read.
///
/// `ready` is each outstanding step's RECORDED ready flip, by step id
/// (the queue-age read's exact rows): the onset a standing step's wait
/// is dated from. `Err` with the read's error when that read failed —
/// every standing step is then undated, says so, and none can be shown
/// to be inside its bound.
///
/// `window` is the packets the two windows touched, with the windows
/// themselves — `None` when flow was not asked, `Err` with the read's
/// error when it failed, which every station then names.
///
/// Beside the readings, the instant the flow was counted at: this pass's
/// own `now`, the end of its window, and `None` when no flow was read.
async fn marshalling_stations<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    packets: Option<&[(Job, Vec<Step>)]>,
    ready: Result<&std::collections::BTreeMap<String, chrono::DateTime<chrono::Utc>>, &str>,
    window: Option<Result<(Vec<Arc<WindowPacket>>, regions::Windows), String>>,
) -> Option<(Vec<StationReading>, Option<chrono::DateTime<chrono::Utc>>)> {
    let reg = state.stations.as_ref()?;
    let specs = effective_stations(state.as_ref(), reg).await.ok()?;
    let packets = packets?;
    let flow_as_of = window
        .as_ref()
        .and_then(|read| read.as_ref().ok())
        .map(|(_, w)| w.now());
    let readings = Some(
        specs
            .iter()
            .filter(|spec| spec.name != "loading-dock")
            .filter_map(|spec| {
                let bound = spec.bind_self(self_id(user))?;
                let packets_here: Vec<&(Job, Vec<Step>)> = packets
                    .iter()
                    .filter(|(job, steps)| bound.predicate.matches(job, steps))
                    .collect();
                let standing: Vec<&Job> = packets_here.iter().map(|(job, _)| job).collect();
                let members: Vec<String> = standing.iter().map(|job| job.id.to_string()).collect();
                // The marshalling KPI's ages (design 62de32ae, decision 9),
                // per member, so the partition can narrow them.
                let opened = standing
                    .iter()
                    .filter_map(|job| Some((job.id.to_string(), regions::opened_at(job)?)))
                    .collect();
                // Served is what departed: the steps that completed at
                // the station in each window, counted over the same bound
                // predicate the members were. A failed read is that
                // failure on every station, never a zero.
                let (served, flow_unread, previous_served) = match window.as_ref() {
                    None => (None, None, None),
                    Some(Err(why)) => (None, Some(why.clone()), None),
                    Some(Ok((touched, w))) => {
                        let count = |inside: &dyn Fn(chrono::DateTime<chrono::Utc>) -> bool| {
                            i64::try_from(
                                station_window_flow(&bound.predicate, touched, inside).departed,
                            )
                            .ok()
                        };
                        (count(&|t| w.current(t)), None, count(&|t| w.previous(t)))
                    }
                };
                Some(StationReading {
                    name: bound.name.clone(),
                    members,
                    served,
                    flow_unread,
                    // No projection generation is read, so none can be
                    // stale; car 2 of 7b8ed079 retires the field.
                    flow_stale_since: None,
                    previous_served,
                    // Every station is counted, so none is folded with
                    // unknown spans (backlog 55477878's case is gone).
                    flow_folded: false,
                    opened,
                    standing: standing_steps(&bound.predicate, &packets_here, ready),
                    // Each member's recorded block, judged against the
                    // same open-packet read (backlog 59dfc67e).
                    blocked: packets_here
                        .iter()
                        .filter_map(|(job, _)| {
                            Some((job.id.to_string(), regions::packet_block(job, packets)?))
                        })
                        .collect(),
                })
            })
            .collect(),
    );
    readings.map(|r| (r, flow_as_of))
}

/// THE STEPS THAT PUT EACH PACKET AT A STATION (backlog 6254e602): every
/// step of a member that satisfies the station's step clause — the same
/// [`crate::station_queue::StepMatch::matches`] the membership asked, so
/// the two cannot disagree — with its owner and its recorded onset. A
/// station with no step clause names no step, and so none can qualify a
/// wait there.
fn standing_steps(
    predicate: &crate::station_queue::StationPredicate,
    packets: &[&(Job, Vec<Step>)],
    ready: Result<&std::collections::BTreeMap<String, chrono::DateTime<chrono::Utc>>, &str>,
) -> Vec<regions::StandingStep> {
    let Some(clause) = predicate.step.as_ref() else {
        return Vec::new();
    };
    packets
        .iter()
        .flat_map(|(job, steps)| {
            steps
                .iter()
                .filter(|step| clause.matches(step))
                .map(move |step| regions::StandingStep {
                    packet: job.id.to_string(),
                    kind: job.kind.clone(),
                    version: job.workflow_version,
                    title: job.title.clone(),
                    step: step.spec_slug.clone(),
                    finished: matches!(
                        step.status,
                        boss_core::job::StepStatus::Completed | boss_core::job::StepStatus::Skipped
                    ),
                    assignee: step.assignee_id.clone(),
                    role: step
                        .metadata
                        .get("authority_role")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    since: ready
                        .map(|r| r.get(&step.id.to_string()).copied())
                        .map_err(str::to_string),
                })
        })
        .collect()
}

/// The map with the clock instant attached — the same `now` field the
/// yard status returns, so a client renders elapsed times against the
/// server's clock rather than its own.
fn with_now(map: regions::Regions, now: chrono::DateTime<chrono::Utc>) -> serde_json::Value {
    let mut v = serde_json::to_value(map).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert("now".to_string(), serde_json::json!(now));
    }
    v
}

async fn read_internal_protocols<'a>(
    registry: Option<&dyn crate::registry::WorkflowRegistry>,
    jobs: impl IntoIterator<Item = &'a Job>,
) -> Option<regions::PinnedProtocols> {
    let pinned = jobs
        .into_iter()
        .map(|job| (job.kind.clone(), job.workflow_version))
        .collect::<std::collections::BTreeSet<_>>();
    if pinned.is_empty() {
        return Some(Default::default());
    }
    let registry = registry?;
    let rows = futures::future::join_all(pinned.into_iter().map(async |(kind, version)| {
        let reading = if version <= 0 {
            Err(format!(
                "{kind}@{version}: no exact pinned version; latest active is not a substitute"
            ))
        } else {
            match registry.get_version(&kind, version).await {
                Ok(spec) if spec.kind == kind && spec.version == version => Ok(spec),
                Ok(_) => Err(format!(
                    "{kind}@{version}: registry returned a different binding"
                )),
                Err(error) => Err(format!("{kind}@{version}: {error}")),
            }
        };
        ((kind, version), reading)
    }))
    .await;
    Some(rows.into_iter().collect())
}

#[cfg(test)]
mod pinned_protocol_tests {
    use super::*;
    #[tokio::test]
    async fn no_visible_packets_need_no_registry_but_required_packets_do() {
        assert!(
            read_internal_protocols(None, std::iter::empty::<&Job>())
                .await
                .unwrap()
                .is_empty()
        );
        let packet = Job::new(
            "ship-a-change",
            boss_core::job::Subject::new("custom", "subject"),
            "review",
            "owner",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 9, 19).unwrap(),
        );
        assert!(read_internal_protocols(None, [&packet]).await.is_none());
    }

    #[tokio::test]
    async fn an_unpinned_packet_cannot_resolve_to_the_active_protocol() {
        let registry = crate::registry::InMemoryWorkflows::for_fixture();
        registry
            .seed(crate::registry::WorkflowSpec::platform_seed(
                "ship-a-change",
                "Change",
                "platform",
                vec!["custom".into()],
                vec![],
            ))
            .unwrap();
        let mut packet = Job::new(
            "ship-a-change",
            boss_core::job::Subject::new("custom", "subject"),
            "review",
            "owner",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 9, 19).unwrap(),
        );
        packet.workflow_version = 0;
        let rows = read_internal_protocols(Some(&registry), [&packet, &packet])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            rows[&(packet.kind, 0)]
                .as_ref()
                .unwrap_err()
                .contains("latest active is not a substitute")
        );
    }

    #[tokio::test]
    async fn an_unread_protocol_does_not_discard_another_packets_pinned_version() {
        let registry = crate::registry::InMemoryWorkflows::for_fixture();
        let mut old = crate::registry::WorkflowSpec::platform_seed(
            "ship-a-change",
            "Change",
            "platform",
            vec!["custom".into()],
            vec![crate::registry::StepSpec {
                title: "review".into(),
                duration_hours: Some(2.0),
                ..Default::default()
            }],
        );
        old.status = crate::registry::WorkflowStatus::Retired;
        registry.seed(old.clone()).unwrap();
        let mut newer = old.clone();
        newer.version = 2;
        newer.status = crate::registry::WorkflowStatus::Active;
        newer.steps[0].duration_hours = Some(0.25);
        registry.seed(newer).unwrap();
        let packet_of = |kind| {
            Job::new(
                kind,
                boss_core::job::Subject::new("custom", "subject"),
                "review",
                "owner",
                boss_core::job::Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 9, 19).unwrap(),
            )
        };
        let mut packet = packet_of("ship-a-change");
        packet.workflow_version = 1;
        let missing = packet_of("missing-protocol");
        let rows = read_internal_protocols(Some(&registry), [&packet, &missing])
            .await
            .expect("one failed key must not discard an independently read protocol");
        let recorded = rows
            .get(&(packet.kind.clone(), 1))
            .unwrap()
            .as_ref()
            .unwrap();
        assert!(
            rows.get(&(missing.kind.clone(), 1))
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("missing-protocol@1")
        );
        assert_eq!(
            recorded.steps[0].duration_hours,
            Some(2.0),
            "never substitute the active version"
        );
    }
}

/// THE MOVER'S READING WITHOUT THE FLOW IS THE MOVER'S READING (backlog
/// 29f7e897). The mover stopped paying for the flow read on the ground
/// that placement reads station membership and never `served`; this
/// holds that ground — the same rows read both ways place every packet
/// identically — and pins what the counted read asks of the adapter.
#[cfg(test)]
mod station_flow_tests {
    use super::*;
    use crate::{InMemoryJobs, JobsRepository};
    use boss_core::job::{Priority, StepStatus, Subject};
    use boss_core::port::EventBus;
    use boss_core::publisher::DomainPublisher;

    fn task_station() -> crate::StationSpec {
        let mut s = crate::StationSpec::draft(
            "q.platform-admin.task",
            "Ready tasks",
            crate::StationKind::Constraint,
            crate::station_queue::StationPredicate {
                status: Some(JobStatus::Open),
                step: Some(crate::station_queue::StepMatch {
                    kind: Some("task".into()),
                    status_in: vec![StepStatus::Ready],
                    ..Default::default()
                }),
                ..Default::default()
            },
            chrono::Utc::now(),
        );
        s.status = crate::registry::WorkflowStatus::Active;
        s
    }

    fn packet(kind: &str, status: JobStatus) -> Job {
        Job {
            status,
            ..Job::new(
                kind,
                Subject::new("custom", "bosspipeline"),
                "a packet",
                "emp-david",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            )
        }
    }

    fn step(job: &Job, slug: &str, kind: &str, status: StepStatus) -> Step {
        Step {
            spec_slug: Some(slug.into()),
            status,
            ..Step::new(job.id, kind, slug, 0)
        }
    }

    /// `s` completed at `at`, through the adapter's own step write.
    async fn complete(jobs: &InMemoryJobs, s: &Step, at: chrono::DateTime<chrono::Utc>) {
        let done = Step {
            status: StepStatus::Completed,
            completed_at: Some(at),
            ..s.clone()
        };
        jobs.update_step_at(&done, at, &[]).await.unwrap();
    }

    /// A STATION IS JUDGED AND FLOWING WITH NO MEMBERSHIP GENERATION
    /// (design 7b8ed079, car 1). The map counts what a station served
    /// over the steps that completed there in each window, so with no
    /// membership history read at all — the in-memory adapter has none,
    /// and production's projection has been stale since 2026-10-30 — the
    /// station reads a count in both windows, the region judges every
    /// station, and its machine runs. The placing read beside it counts
    /// nothing and places every packet the same.
    #[tokio::test]
    async fn a_station_is_judged_and_flowing_with_no_membership_generation() {
        let jobs = Arc::new(InMemoryJobs::new());
        let now = chrono::Utc::now();
        let hours = |h: i64| now - chrono::Duration::hours(h);
        let at = hours(72);
        // A triaged backlog-item waiting on its build: marshalling's. Its
        // triage became ready three hours ago and was served two hours ago.
        let item = packet("backlog-item", JobStatus::Open);
        jobs.create_job_at(&item, at, &[]).await.unwrap();
        let mut filed = step(&item, "filed", "trigger", StepStatus::Completed);
        filed.kind = crate::regions::TRIGGER_STEP_KIND.into();
        jobs.add_step_at(&filed, at, &[]).await.unwrap();
        let triage = step(&item, "triage", "task", StepStatus::Ready);
        jobs.add_step_at(&triage, hours(3), &[]).await.unwrap();
        complete(&jobs, &triage, hours(2)).await;
        let build = step(&item, "build", "task", StepStatus::Ready);
        jobs.add_step_at(&build, hours(1), &[]).await.unwrap();
        // A closed packet whose task was served in the PREVIOUS window.
        let done = packet("backlog-item", JobStatus::Closed);
        jobs.create_job_at(&done, at, &[]).await.unwrap();
        let served = step(&done, "triage", "task", StepStatus::Ready);
        jobs.add_step_at(&served, hours(30), &[]).await.unwrap();
        complete(&jobs, &served, hours(26)).await;

        let kinds = Arc::new(crate::registry::InMemoryWorkflows::for_fixture());
        for spec in crate::registry::seedable_platform_workflows() {
            kinds.seed(spec).unwrap();
        }
        let stations = Arc::new(crate::stations::InMemoryStations::new());
        stations.seed(task_station()).unwrap();
        let bus = boss_testing::RecordingEventBus::new();
        let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
        let state = Arc::new(JobsApiState {
            stations: Some(stations),
            kind_registry: Some(kinds.clone() as Arc<dyn crate::registry::WorkflowRegistry>),
            ..JobsApiState::minimal(
                jobs.clone(),
                bus,
                publisher,
                Arc::new(boss_policy_client::FakePolicyClient::builder().build()),
                Arc::new(boss_clock_client::WallClockClient),
            )
        });
        let actor = boss_policy_client::User {
            id: super::super::moves::MOVER_ACTOR.into(),
            role: "automation".into(),
            access_tier: boss_policy_client::AccessTier::User,
            territory_account_ids: Vec::new(),
            direct_report_ids: Vec::new(),
            department: None,
        };
        let read = |flow| {
            read_map_as(
                &state,
                &actor,
                crate::port::JobScope::All,
                EstateRead::Granted,
                now,
                regions::DEFAULT_WINDOW_HOURS,
                flow,
            )
        };
        let counted = read(StationFlow::Counted).await.ok().unwrap();
        let placed = read(StationFlow::NotRead).await.ok().unwrap();
        assert_eq!(
            jobs.flow_cube_passes(),
            0,
            "the map never reads the step-events cube"
        );

        let station = |rows: &MapRows| {
            let stations = rows.stations.as_ref().unwrap();
            stations
                .iter()
                .find(|s| s.name == "q.platform-admin.task")
                .unwrap_or_else(|| panic!("no task station among {stations:?}"))
                .clone()
        };
        // Served in each window is the task that completed there in it:
        // the item's triage in this one, the closed packet's in the last.
        let task = station(&counted);
        assert_eq!(
            (
                task.served,
                task.previous_served,
                task.flow_unread.as_deref()
            ),
            (Some(1), Some(1), None),
            "{task:?}"
        );
        assert_eq!(task.flow_stale_since, None, "no generation to be stale");
        assert_eq!(task.members, vec![item.id.to_string()]);
        assert_eq!(
            station(&placed).served,
            None,
            "the placing read does not count"
        );
        assert_eq!(station(&placed).flow_unread, None);
        assert_eq!(station(&counted).members, station(&placed).members);

        // JUDGED: the region counts no station it cannot judge, and the
        // station's machine runs on what it served.
        let map = regions::regions(&counted.inputs(now, regions::DEFAULT_WINDOW_HOURS));
        let unjudged = map
            .regions
            .iter()
            .flat_map(|r| &r.kpi)
            .find(|m| m.name == "stations unjudged")
            .expect("marshalling states how many stations it cannot judge");
        assert_eq!(unjudged.value, Some(0.0), "{}", unjudged.text);
        let machine = map
            .regions
            .iter()
            .flat_map(|r| &r.machines)
            .find(|m| m.id == "station:q.platform-admin.task")
            .expect("the station is a machine on the map");
        assert_eq!(
            machine.state,
            regions::MachineState::Running,
            "{}",
            machine.why
        );

        let specs = kinds.list_active(None).await.unwrap();
        let snapshot = |rows: &MapRows| {
            crate::moves::Snapshot::of_with_registry(
                &rows.inputs(now, regions::DEFAULT_WINDOW_HOURS),
                &specs,
            )
        };
        assert_eq!(
            snapshot(&counted).place(&item.id.to_string()),
            crate::moves::Where::At("marshalling"),
            "the fixture places a packet in marshalling, or it proves nothing"
        );
        assert_eq!(snapshot(&placed), snapshot(&counted));
    }

    /// A cadence registry that files packets when its rules are read,
    /// which the yard does after it has read the trains.
    struct FilesDuringTheYardRead {
        jobs: Arc<InMemoryJobs>,
        filed: Vec<(Job, Step)>,
    }

    #[async_trait::async_trait]
    impl crate::cadence::CadenceRepository for FilesDuringTheYardRead {
        async fn active_rules(
            &self,
        ) -> Result<Vec<crate::cadence::CadenceRuleRow>, crate::cadence::CadenceError> {
            let now = chrono::Utc::now();
            for (job, step) in &self.filed {
                self.jobs.create_job_at(job, now, &[]).await.unwrap();
                self.jobs.add_step_at(step, now, &[]).await.unwrap();
            }
            Ok(Vec::new())
        }

        async fn last_firing(
            &self,
            _rule: &str,
        ) -> Result<Option<crate::cadence::LastFiring>, crate::cadence::CadenceError> {
            Ok(None)
        }

        async fn claim_firing(
            &self,
            _new: &crate::cadence::NewFiring,
        ) -> Result<bool, crate::cadence::CadenceError> {
            Ok(false)
        }

        async fn record_outcome(
            &self,
            _firing_id: &str,
            _outcome: &crate::cadence::FiringOutcome,
        ) -> Result<(), crate::cadence::CadenceError> {
            Ok(())
        }
    }

    /// A PACKET FILED WHILE THE MAP IS READ IS NEVER DRAWN IN MARSHALLING
    /// (backlog c7b94734). A train filed after the trains were read is on
    /// no list yet, so this reading does not place it; a gate-run filed
    /// before the gate lists were read stands at the gates.
    #[tokio::test]
    async fn a_packet_filed_while_the_map_is_read_is_not_drawn_in_marshalling() {
        let jobs = Arc::new(InMemoryJobs::new());
        let train = packet("pr-train", JobStatus::Open);
        let mut gate = packet("gate-run", JobStatus::Open);
        gate.metadata = serde_json::json!({ "branch": "fix/x" });
        let filed: Vec<(Job, Step)> = [&train, &gate]
            .into_iter()
            .map(|job| (job.clone(), step(job, "run", "task", StepStatus::Ready)))
            .collect();
        let kinds = Arc::new(crate::registry::InMemoryWorkflows::for_fixture());
        for spec in crate::registry::seedable_platform_workflows() {
            kinds.seed(spec).unwrap();
        }
        let stations = Arc::new(crate::stations::InMemoryStations::new());
        stations.seed(task_station()).unwrap();
        let bus = boss_testing::RecordingEventBus::new();
        let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
        let state = Arc::new(JobsApiState {
            stations: Some(stations),
            kind_registry: Some(kinds as Arc<dyn crate::registry::WorkflowRegistry>),
            cadence: Some(Arc::new(FilesDuringTheYardRead {
                jobs: jobs.clone(),
                filed,
            })),
            ..JobsApiState::minimal(
                jobs.clone(),
                bus,
                publisher,
                Arc::new(boss_policy_client::FakePolicyClient::builder().build()),
                Arc::new(boss_clock_client::WallClockClient),
            )
        });
        let actor = boss_policy_client::User {
            id: super::super::moves::MOVER_ACTOR.into(),
            role: "automation".into(),
            access_tier: boss_policy_client::AccessTier::User,
            territory_account_ids: Vec::new(),
            direct_report_ids: Vec::new(),
            department: None,
        };
        let now = chrono::Utc::now();
        let rows = read_map_as(
            &state,
            &actor,
            crate::port::JobScope::All,
            EstateRead::Granted,
            now,
            regions::DEFAULT_WINDOW_HOURS,
            StationFlow::NotRead,
        )
        .await
        .ok()
        .unwrap();
        let snapshot = crate::moves::Snapshot::of(&rows.inputs(now, regions::DEFAULT_WINDOW_HOURS));
        let marshalling = crate::moves::Where::At("marshalling");
        assert_ne!(snapshot.place(&train.id.to_string()), marshalling);
        assert_eq!(
            snapshot.place(&gate.id.to_string()),
            crate::moves::Where::At("gates")
        );
    }

    /// A train the later read no longer holds open has closed, and every
    /// other packet is kept as it was read.
    #[test]
    fn a_train_that_closed_since_the_open_packets_were_read_is_dropped() {
        let (kept, closed) = (
            packet("pr-train", JobStatus::Open),
            packet("pr-train", JobStatus::Open),
        );
        let item = packet("backlog-item", JobStatus::Open);
        let with_none = |job: &Job| (job.clone(), Vec::new());
        let left: Vec<_> = trains_still_open(
            vec![with_none(&kept), with_none(&closed), with_none(&item)],
            &[with_none(&kept)],
        )
        .into_iter()
        .map(|(job, _)| job.id)
        .collect();
        assert_eq!(left, vec![kept.id, item.id]);
    }

    /// EACH MEMBER'S BLOCK RIDES ITS STATION READING (backlog 59dfc67e),
    /// judged against the same open-packet read the members came from:
    /// a block on an open packet holds, naming it; one on a closed packet
    /// holds nothing; a member with no block is absent.
    #[tokio::test]
    async fn a_station_reading_carries_each_members_block_judged_against_the_open_read() {
        let jobs = Arc::new(InMemoryJobs::new());
        let now = chrono::Utc::now();
        let at = now - chrono::Duration::hours(72);
        let blocker = packet("design-doc", JobStatus::Open);
        let closed = packet("design-doc", JobStatus::Closed);
        let mut held = packet("backlog-item", JobStatus::Open);
        held.metadata =
            crate::block::block_patch(&blocker.id.to_string(), None, "seats first", "a", "t");
        let mut stale = packet("backlog-item", JobStatus::Open);
        stale.metadata = crate::block::block_patch(&closed.id.to_string(), None, "gone", "a", "t");
        let free = packet("backlog-item", JobStatus::Open);
        for job in [&blocker, &closed, &held, &stale, &free] {
            jobs.create_job_at(job, at, &[]).await.unwrap();
        }
        for job in [&held, &stale, &free] {
            let ready = step(job, "build", "task", StepStatus::Ready);
            jobs.add_step_at(&ready, at, &[]).await.unwrap();
        }
        let kinds = Arc::new(crate::registry::InMemoryWorkflows::for_fixture());
        for spec in crate::registry::seedable_platform_workflows() {
            kinds.seed(spec).unwrap();
        }
        let stations = Arc::new(crate::stations::InMemoryStations::new());
        stations.seed(task_station()).unwrap();
        let bus = boss_testing::RecordingEventBus::new();
        let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
        let state = Arc::new(JobsApiState {
            stations: Some(stations),
            kind_registry: Some(kinds as Arc<dyn crate::registry::WorkflowRegistry>),
            ..JobsApiState::minimal(
                jobs,
                bus,
                publisher,
                Arc::new(boss_policy_client::FakePolicyClient::builder().build()),
                Arc::new(boss_clock_client::WallClockClient),
            )
        });
        let actor = boss_policy_client::User {
            id: super::super::moves::MOVER_ACTOR.into(),
            role: "automation".into(),
            access_tier: boss_policy_client::AccessTier::User,
            territory_account_ids: Vec::new(),
            direct_report_ids: Vec::new(),
            department: None,
        };
        let rows = read_map_as(
            &state,
            &actor,
            crate::port::JobScope::All,
            EstateRead::Granted,
            now,
            regions::DEFAULT_WINDOW_HOURS,
            StationFlow::Counted,
        )
        .await
        .ok()
        .unwrap();
        let task = rows
            .stations
            .as_ref()
            .unwrap()
            .iter()
            .find(|s| s.name == "q.platform-admin.task")
            .unwrap()
            .clone();
        assert_eq!(task.members.len(), 3, "{task:?}");
        assert_eq!(
            task.blocked[&held.id.to_string()].blocker,
            Ok("open packet design-doc “a packet”".to_string())
        );
        assert_eq!(
            task.blocked[&held.id.to_string()].why.as_deref(),
            Some("seats first")
        );
        assert!(task.blocked[&stale.id.to_string()].blocker.is_err());
        assert!(!task.blocked.contains_key(&free.id.to_string()));
    }
}

#[cfg(test)]
mod closed_run_tests {
    use super::*;
    use crate::{InMemoryJobs, gate_handoff};
    use serde_json::json;

    /// A finished run is read without its brief, and every judgement the
    /// map makes of one comes out as it does over the whole run (backlog
    /// aad6c5db).
    #[tokio::test]
    async fn a_closed_run_is_read_without_its_brief_and_judged_the_same() {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let id = |n: u128| uuid::Uuid::from_u128(n).to_string();
        let mut whole = Job::new(
            crate::agent_budget::RUN_KIND,
            boss_core::job::Subject::new("custom", "s"),
            "a finished run",
            "emp-1",
            boss_core::job::Priority::Standard,
            day,
        );
        whole.status = JobStatus::Closed;
        whole.closed_on = Some(day);
        whole.metadata = json!({
            "brief": "long",
            "claim_receipt": {"id": id(9)},
            "opened_at": "2026-12-28T09:00:00Z",
            "closed_at": "2026-12-28T10:00:00Z",
            "packet": id(1),
            "step": "review",
            "waiting_on": id(2),
            "completion_contract_design": {"design": id(3)},
            "review": {"car": id(1), "verdict": "changes", "reviewed_sha": "abc"},
            "handed_to_gate": {
                "schema": gate_handoff::SCHEMA, "run": whole.id.to_string(),
                "gate_run": id(4), "command": id(5), "event_id": id(6),
                "receipt_event_id": id(7), "accepted_at": "2026-12-28T09:30:00Z",
                "accepted_by": "agent-claude",
            },
        });
        let jobs = InMemoryJobs::new();
        jobs.create_job(&whole).await.unwrap();

        let rows = closed_runs(&jobs, crate::port::JobScope::All, day)
            .await
            .unwrap();
        let [read] = rows.as_slice() else {
            panic!("one run closed: {rows:?}");
        };
        for left_out in ["brief", "claim_receipt"] {
            assert!(read.metadata.get(left_out).is_none(), "{left_out} is read");
        }
        assert_eq!((read.id, read.status), (whole.id, whole.status));

        let run = whole.id.to_string();
        let stamp = gate_handoff::stamp_for(&whole.metadata, &run);
        assert!(stamp.is_some(), "case error: the hand-off is malformed");
        assert_eq!(gate_handoff::stamp_for(&read.metadata, &run), stamp);
        for key in ["opened_at", "closed_at", "packet", "step", "review"] {
            assert_eq!(read.metadata[key], whole.metadata[key], "{key}");
        }
        // Either wait alone stands for one.
        for (wait, other) in [
            ("waiting_on", "completion_contract_design"),
            ("completion_contract_design", "waiting_on"),
        ] {
            let mut alone = read.metadata.clone();
            alone[other] = serde_json::Value::Null;
            assert!(build_wait_declared(&alone), "{wait} is a declared wait");
        }
    }
}

#[cfg(test)]
mod predecessor_read_tests {
    use super::*;
    use crate::InMemoryJobs;
    use crate::car::Predecessor;
    use boss_core::port::EventBus;
    use boss_core::publisher::DomainPublisher;

    /// EVERY OPEN REQUEST A RUN IS TO REVIEW IS READ, not only the newest
    /// of its verb and host: a run dispatched on an older one had no row to
    /// be judged by, so its move read as unknown (backlog 05228b0a).
    #[tokio::test]
    async fn an_older_request_waiting_for_its_review_is_read() {
        let jobs = Arc::new(InMemoryJobs::new());
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        let request = |at: &str, reviewed: bool, status: JobStatus| {
            let mut j = Job::new(
                "ops-request",
                boss_core::job::Subject::new("custom", "s"),
                at,
                "emp-1",
                boss_core::job::Priority::Standard,
                day,
            );
            j.status = status;
            j.closed_on = (status == JobStatus::Closed).then_some(day);
            j.metadata = serde_json::json!({
                "verb": "merge-tenant-main", "host": "forge", "opened_at": at,
                "requires_review": reviewed,
            });
            j
        };
        let waiting = request("2026-12-31T05:00:00Z", true, JobStatus::Open);
        let closed = request("2026-12-31T06:00:00Z", true, JobStatus::Closed);
        let plain = request("2026-12-31T07:00:00Z", false, JobStatus::Open);
        let newest = request("2026-12-31T08:00:00Z", false, JobStatus::Open);
        for j in [&waiting, &closed, &plain, &newest] {
            jobs.create_job(j).await.unwrap();
        }
        let bus = boss_testing::RecordingEventBus::new();
        let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
        let state = JobsApiState::minimal(
            jobs,
            bus,
            publisher,
            Arc::new(boss_policy_client::FakePolicyClient::builder().build()),
            Arc::new(boss_clock_client::WallClockClient),
        );
        let read = newest_ops_requests(
            &state,
            crate::port::JobScope::All,
            day,
            &["forge".to_string()],
        )
        .await
        .unwrap();
        let ids: Vec<_> = read.iter().map(|(j, _)| j.id).collect();
        assert_eq!(ids, [newest.id, waiting.id]);
    }

    /// A MALFORMED PREDECESSOR ID IS ABSENT, NOT UNREADABLE (backlog
    /// c303aa90, design 87c7a624 D3). A stored `boards_after` that is not
    /// a job id is a fact about the stored reference: retrying never
    /// clears it, so it is the hold a person must fix, beside the id the
    /// store does not hold. Read as unreadable it would wait forever on
    /// a next pass that can only answer the same.
    #[tokio::test]
    async fn a_malformed_predecessor_id_is_absent_not_unreadable() {
        let jobs = Arc::new(InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
        let state = Arc::new(JobsApiState::minimal(
            jobs,
            bus,
            publisher,
            Arc::new(boss_policy_client::FakePolicyClient::builder().build()),
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let missing = "dddddddd-1111-2222-3333-444444444444".to_string();
        let read = read_predecessors(
            &state,
            &crate::port::JobScope::All,
            &["not-a-job-id".to_string(), missing.clone()],
        )
        .await;
        assert_eq!(
            read,
            vec![
                ("not-a-job-id".to_string(), Predecessor::Absent),
                (missing, Predecessor::Absent),
            ]
        );
    }
}
