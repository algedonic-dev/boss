//! Job CRUD, the dashboard/landing read surfaces, and step-type
//! discovery.

use super::*;

use std::collections::HashMap;

use boss_core::job::JobId;
use boss_core::partition::Partition;

use crate::port::admission_differences;
use crate::tag_kinds;

use axum::extract::{Path, Query};

// ---------------------------------------------------------------------------
// Step type discovery
// ---------------------------------------------------------------------------

pub(super) async fn list_step_types<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
) -> Response {
    let types: Vec<_> = state.step_registry.all().into_iter().cloned().collect();
    Json(types).into_response()
}

// ---------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------

/// The admission tag-kind registry (backlog e5c3ed96, design 187ab077
/// D3), read once per router. Its error names the file that failed.
type TagKinds = Arc<Result<tag_kinds::Registry, String>>;

/// A registry that cannot be read is an error naming its file, never an
/// empty list (the decision record, "The tag-kind registry compiles its
/// registries in").
fn tag_registry_error(error: &str) -> Response {
    tracing::error!(%error, "could not read the admission tag-kind registry");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("the admission tag-kind registry is unreadable: {error}"),
    )
        .into_response()
}

/// The registry names the dimensions and where a filer obtains values.
pub(super) async fn jobs_tag_kinds<R: JobsRepository, B: EventBus>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Extension(tag_kinds): Extension<TagKinds>,
) -> Response {
    if let Err(refusal) = job_read_scope(&state, &user).await {
        return refusal;
    }
    match tag_kinds.as_ref() {
        Ok(registry) => Json(registry).into_response(),
        Err(error) => tag_registry_error(error),
    }
}

/// The listing's query — and, by `deny_unknown_fields`, the ONE list of
/// the parameters it accepts. Anything else is a 400 whose body names
/// the parameter and lists these fields (axum's query rejection carries
/// serde's "unknown field `x`, expected one of …"). Until 2026-09-23 an
/// unknown parameter was dropped without a word, and every weekly
/// department retro read `closed_since=<week start>` — which does not
/// exist — and was handed the all-time list as its week (backlog
/// 7f3e871a; the same shape as `department` before it existed,
/// cc76f755). A filter the server cannot apply must not answer as if
/// it had. Pinned in tests/jobs_list_refuses_an_unknown_parameter.rs.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListJobsQuery {
    /// Inclusive absolute RFC3339 frontier over any step completion.
    /// An invalid timestamp is refused by query deserialization; no
    /// domain-clock or date-only fallback can answer this predicate.
    step_completed_since: Option<chrono::DateTime<chrono::Utc>>,
    /// Exact slug of a ready step with no assignee on the packet. The
    /// selected identities and total are read from one snapshot, before
    /// the ordinary step enrichment. Claiming uses the claim door.
    unassigned_ready_step: Option<String>,
    /// Aggregate byte-budget counts for one authorized open or closed job page.
    #[serde(default)]
    budget_cohort: bool,
    limit: Option<i64>,
    offset: Option<i64>,
    kind: Option<String>,
    /// JSON string arrays; explicit empty inclusion matches no kinds.
    kinds: Option<String>,
    exclude_kinds: Option<String>,
    /// Opt-in admission-time ordering, applied before pagination.
    order: Option<String>,
    /// Prefix match on kind (e.g. `kind_prefix=refurb` returns both
    /// `refurb-used` and `refurb-oem-new` jobs).
    kind_prefix: Option<String>,
    status: Option<JobStatus>,
    owner_id: Option<String>,
    /// Filter by the Job's subject id, regardless of subject kind. One
    /// generic spelling for every kind — there are no per-kind aliases
    /// to pick the wrong one of.
    subject_id: Option<String>,
    /// Only jobs whose `metadata.waiting_on` names this Job (full id
    /// here; the stored value may be a >= 8-char prefix). The
    /// clear-on-close handler's query.
    waiting_on: Option<String>,
    /// Terminal retention window, in days. `closed_within=14` returns
    /// live packets plus anything closed in the last fortnight, and
    /// drops the rest — what a BOARD wants, since it must fetch
    /// terminal packets to place them in terminal columns but has no
    /// use for a year of them. The feedback board was pulling all 173
    /// user-feedback packets to show 14 live ones and was 27 short of
    /// silently truncating at its own limit.
    closed_within: Option<i64>,
    /// `terminal=true` keeps only closed or cancelled packets,
    /// `terminal=false` only draft or open ones; absent is both. It
    /// ANDs with `closed_within`, so `terminal=true&closed_within=30`
    /// is the last thirty days' departures and nothing live — the read
    /// a department page makes apart from its live packets, each with
    /// its own `total` (backlog a22311a1; `JobFilter::terminal`).
    terminal: Option<bool>,
    /// `partition=real|simulated|shadow` keeps ONE partition; absent
    /// is everything, so no existing caller moves. 87% of packets are
    /// simulated, so a surface that wants real work has to say so in
    /// the query rather than filter the page it got. Any other word is
    /// a 400 that names the vocabulary — an unknown partition that
    /// silently answered the unfiltered count would read as "every
    /// packet is in it".
    partition: Option<String>,
    /// The N-1 spelling, kept so old callers do not move:
    /// `simulated=false` is `partition=real` — so a caller that wants
    /// real work keeps excluding shadow packets without knowing the
    /// word — and `simulated=true` is `partition=simulated`, exactly
    /// the simulated company (the sim never sees the shadow lane, Q5
    /// of packet 508cc38c). `partition` wins when both are sent.
    simulated: Option<bool>,
    /// A URL-encoded flat JSON object of string values; the packet's
    /// metadata must CONTAIN it (`metadata @> $n`, the shape the port
    /// already handles for station predicates). `metadata={"branch":
    /// "feat/x"}` is the car, not a page that may or may not hold it.
    /// Anything else is a 400 that names the rule
    /// (`crate::metadata_containment`) — a nested document that
    /// silently matched nothing would read as "no such packet".
    metadata: Option<String>,
    /// A top-level key the packet must carry, whatever its value
    /// (`metadata ? $n`). Letters, digits, underscore; a dotted path
    /// is refused because `?` does not walk one.
    metadata_has: Option<String>,
    /// Filter backlog items by their company outcome slug, with
    /// unclassified items included in `company_outcome=upkeep`.
    company_outcome: Option<String>,
    /// `department=<code>` keeps the packets IN that department: those
    /// whose own `metadata.department` is `<code>`, and — when a packet
    /// names none — those of the kinds whose ACTIVE workflow row
    /// declares it (`crate::port::DepartmentFilter`; the packet's word
    /// counts since backlog 481d7939, when the retros and page-audits
    /// that name a department appeared on no department's view). A code
    /// nothing declares or names is `total: 0`, never the unfiltered
    /// count: measured on prod on 2026-09-18, `?department=sales`
    /// answered 1944 — every packet — because nothing read the
    /// parameter (backlog cc76f755). Needs the registry; without one it
    /// is a 503, not an answer.
    department: Option<String>,
    /// `lane=true` adds `lane: {lane, basis}` to each row — the input
    /// lane the SERVER read off it (`crate::channels::lane_of`), so a
    /// board draws the one rule rather than keeping its own (backlog
    /// 1eea4554; held by tests/a_listed_packet_reads_its_lane_when_asked.rs).
    /// Opt-in: no other reader meets a field it did not ask for.
    #[serde(default)]
    lane: bool,
    /// `origin=true` adds `origin: {source: {basis, kind, key, id,
    /// branch}, area}` to each row — where the item came from and its
    /// area, as the SERVER read them (`crate::origin::origin_of`), so the
    /// receiving board groups by the one rule the receiving region
    /// tallies (backlog 9b473d4a; held beside the lane in
    /// tests/a_listed_packet_reads_its_lane_when_asked.rs). Opt-in, like
    /// `lane`.
    #[serde(default)]
    origin: bool,
    /// `full=true` keeps every listed step WHOLE — its `metadata` and
    /// its `fields` ride too; `full=false` serves each step SLIM
    /// ([`SLIM_STEP_DROPS`]): design 3036296f mechanism D, backlog
    /// 9b473d4a — 200 open backlog-item rows weighed 3.6 MB, 2.2 MB of
    /// it those two keys, and truncated a reader twice. Absent is
    /// SLIM (backlog ea80b5fd). A reader that reads a listed step's
    /// metadata asks `full=true` by name; held by
    /// tests/a_listed_packet_carries_its_steps.rs.
    #[serde(default)]
    full: bool,
    /// `failed_verbs=true` puts the FAILED-verb note on each listed step
    /// that carries one, as `failed_verb` ([`FAILED_VERB_KEYS`] and
    /// nothing else), whole or slim — so the receiving yard reads a
    /// troubled step off a slim row instead of asking every step's
    /// metadata for four keys (backlog ea80b5fd). Opt-in, like `lane`.
    #[serde(default)]
    failed_verbs: bool,
    /// `pick=a,b.c` replaces each row's `metadata` with `picked`: only
    /// those paths, keyed as asked (`crate::pick`). `step_pick=` puts
    /// the same on every listed step, slim or whole. The factory's own
    /// throughput read — gate verdicts and per-check seconds, run
    /// outcomes without the brief — was ~3,500 detail reads or 96 MB
    /// before it (backlog 1b5a14fe; held by
    /// tests/a_listing_hands_back_only_what_it_was_asked_to_pick.rs).
    pick: Option<String>,
    step_pick: Option<String>,
    /// Thin human-required view over the SAME scoped job page. Every job
    /// identity stays in the window (including those with no qualifying
    /// steps), so total/offset retain their ordinary paging meaning.
    /// The canonical declaration is read here, never reparsed by a board.
    #[serde(default)]
    human_required_view: bool,
}

// EXPAND, THEN CONTRACT — CONTRACTED (backlog 9b473d4a, then ea80b5fd,
// 2026-09-27). An absent `full` is `false`: an unflagged read serves
// SLIM steps. The expand car (train #740) made the flag exist and moved
// every reader of a listed step's metadata onto `full=true`; this flip
// waited until every copy of those readers had converged past it — the
// conductor and the ops-runners run from host checkouts on their own
// timers, the dispatcher is its own deployment, recorded probes read
// through the forge's `boss-sor-read` — because a reader still on an
// old copy, served slim without asking, would have answered instead of
// erroring. Measured before the flip: forge and boss-gcp checkouts both
// at 950779f, 22 trains past #740.

/// The keys of the note `jobs.complete_linked_step` (and the sweep
/// judge) write on a step whose ops verb FAILED — the line, the exit,
/// the request that ran it and the alert filed for it — and the only
/// keys `failed_verbs=true` lifts off a listed step's metadata. The
/// writers are pinned to this list in boss-dispatcher-handlers'
/// tests/publish_pr_answer.rs (CLAUDE.md §9a); the web's one reader of
/// the note is `apps/web/src/steps/failedVerb.ts`.
pub const FAILED_VERB_KEYS: [&str; 4] = ["failed", "failed_exit", "failed_source", "alert"];

/// The failed-verb note on one step's metadata, or `None` when it
/// carries none. Only the line decides, as on the web: a step with a
/// non-empty string `failed` is a step whose verb failed; the other
/// three ride beside it when recorded.
fn failed_verb_of(metadata: &serde_json::Value) -> Option<serde_json::Value> {
    let line = metadata.get("failed").and_then(serde_json::Value::as_str)?;
    if line.is_empty() {
        return None;
    }
    Some(serde_json::Value::Object(
        FAILED_VERB_KEYS
            .iter()
            .filter_map(|k| metadata.get(*k).map(|v| ((*k).to_string(), v.clone())))
            .collect(),
    ))
}

/// The step keys a SLIM list row leaves out, and the only ones: a
/// step's `metadata` (a procedure's prose, a receipt, a plan — the
/// weight of the list) and its `fields` (the spec's schema, which the
/// workflow registry states once). Everything a board or a queue
/// selects and gates on — id, slug, title, kind, status, holder,
/// stamps, edges — stays, so a reader of those needs no flag. The key
/// is REMOVED rather than emptied: an absent key is not a step that
/// recorded nothing, and `full` on the envelope says which shape this
/// is.
pub(crate) const SLIM_STEP_DROPS: [&str; 2] = ["metadata", "fields"];

/// A listed row's `steps`, whole when `full`, else each without
/// [`SLIM_STEP_DROPS`] and marked [`boss_core::job::SLIM_STEP_MARKER`],
/// which a typed `Step` parse refuses (backlog ea80b5fd). With
/// `failed_verbs`, a step carrying the failed-verb note also carries it
/// as `failed_verb`.
fn listed_steps(
    steps: &[boss_core::job::Step],
    full: bool,
    failed_verbs: bool,
    step_pick: Option<&[String]>,
) -> serde_json::Value {
    serde_json::Value::Array(
        steps
            .iter()
            .map(|s| {
                let mut o = match serde_json::to_value(s).unwrap_or_default() {
                    serde_json::Value::Object(o) => o,
                    other => return other,
                };
                if failed_verbs && let Some(note) = failed_verb_of(&s.metadata) {
                    o.insert("failed_verb".into(), note);
                }
                if let Some(paths) = step_pick {
                    o.insert("picked".into(), crate::pick::picked(&s.metadata, paths));
                }
                if !full {
                    o.retain(|k, _| !SLIM_STEP_DROPS.contains(&k.as_str()));
                    o.insert(
                        boss_core::job::SLIM_STEP_MARKER.into(),
                        serde_json::Value::Bool(true),
                    );
                }
                serde_json::Value::Object(o)
            })
            .collect(),
    )
}

/// One thin view row, decided by the existing canonical declaration.
/// Ordinary list/assignment wire shapes and routing remain unchanged.
fn human_required_step(step: &boss_core::job::Step) -> Option<serde_json::Value> {
    (matches!(step.status, StepStatus::Ready | StepStatus::Active)
        && crate::human_only::declared(&step.metadata))
    .then(|| {
        serde_json::json!({
            "id": step.id, "kind": step.kind, "title": step.title,
            "status": step.status, "human_required": true,
        })
    })
}

/// Resolve `department=<code>` to the filter the port narrows on: the
/// code, and the active kinds declaring it
/// (`crate::department::kinds_declaring`), which may be empty — and
/// empty is a real filter (only the packets naming it), not no filter.
/// `None` when the param was not sent.
async fn department_filter<R: JobsRepository, B: EventBus>(
    code: Option<&str>,
    state: &JobsApiState<R, B>,
) -> Result<Option<DepartmentFilter>, Response> {
    let Some(code) = code else {
        return Ok(None);
    };
    let reg = super::kinds::kind_registry_or_503(state)?;
    let specs = reg.list_active(None).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("department: workflow registry read failed: {e}"),
        )
            .into_response()
    })?;
    Ok(Some(DepartmentFilter {
        code: code.to_string(),
        declaring_kinds: crate::department::kinds_declaring(&specs, code),
    }))
}

/// Parse `metadata=<json>` into the containment document the port
/// accepts, or the sentence the 400 carries.
///
/// The shape and its sentence are `crate::metadata_containment` — the
/// ONE copy `boss job list --where` builds by as well (backlog 88a3b072,
/// 2026-09-14). The TEXT goes to the rule, not a parsed value: a key
/// that appears twice is only visible before the parse keeps its last
/// value, and until 2026-09-14 this door kept it — `{"k":"1","k":"2"}`
/// narrowed on `"2"` with a 200 while the terminal refused the same
/// request (backlog 03852b47). What is this door's alone is the 400
/// naming the param and showing the url-encoded example, and an empty
/// object narrowing nothing as `None`.
fn metadata_containment_from_query(raw: Option<&str>) -> Result<Option<serde_json::Value>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let doc = crate::metadata_containment::parse(raw).map_err(|why| {
        format!("metadata {why}; e.g. metadata={{\"branch\":\"feat/x\"}} (url-encoded)")
    })?;
    Ok((!doc.is_empty()).then_some(serde_json::Value::Object(doc)))
}

/// Validate `metadata_has=<key>` as a plain identifier, or say why not.
///
/// The rule and its sentence are `crate::metadata_key` — the ONE copy
/// `boss job list --has` refuses by as well (backlog b46e9d8e,
/// 2026-09-14). This door adds only the name of its param, so the 400
/// names what to fix.
fn metadata_key_from_query(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(key) = raw else {
        return Ok(None);
    };
    crate::metadata_key::check(key)
        .map(|k| Some(k.to_string()))
        .map_err(|why| format!("metadata_has {why}"))
}

/// Resolve the two partition spellings to one filter, or say why not.
/// `partition=` wins; `simulated=false` is `real` and `simulated=true`
/// is `simulated` (the N-1 spelling — see `ListJobsQuery`). An unknown
/// word is refused: a server that ignored it would answer the
/// unfiltered count, and "0 shadow packets" and "every packet" must not
/// share a body.
pub(crate) fn partition_from_query(
    partition: Option<&str>,
    simulated: Option<bool>,
) -> Result<Option<Partition>, String> {
    match (partition, simulated) {
        (Some(word), _) => word
            .parse::<Partition>()
            .map(Some)
            .map_err(|e| format!("partition: {e}")),
        (None, Some(flag)) => Ok(Some(Partition::from_legacy_simulated(flag))),
        (None, None) => Ok(None),
    }
}

fn kind_set_from_query(value: Option<&str>, name: &str) -> Result<Option<Vec<String>>, String> {
    value
        .map(|raw| {
            let kinds: Vec<String> = serde_json::from_str(raw)
                .map_err(|_| format!("{name}: expected a JSON array of nonempty kind strings"))?;
            if kinds
                .iter()
                .any(|kind| kind.is_empty() || kind.trim() != kind)
            {
                return Err(format!(
                    "{name}: expected nonempty kind strings without surrounding whitespace"
                ));
            }
            Ok(kinds)
        })
        .transpose()
}

pub(super) async fn list_jobs<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Extension(tag_kinds): Extension<TagKinds>,
    Query(q): Query<ListJobsQuery>,
) -> Response {
    // Policy: compute the caller's read-scope Predicate. Denied →
    // return an empty collection so the UI shows a clean empty state
    // instead of a 403 noise. (If you need to know *why*, call /check
    // explicitly.)
    let predicate = match state.policy.scope_of(&user, controls::READ_JOB).await {
        Ok(p) => p,
        Err(e) => {
            return e.into_response();
        }
    };

    // Translate the Predicate into a JobScope the adapter can push
    // into SQL — shared with the station queue lens
    // (`JobScope::from_predicate`), so every packet read surface
    // passes through one policy path.
    let scope = JobScope::from_predicate(&user, &predicate);
    let cohort_status = if q.budget_cohort {
        if matches!(scope, JobScope::None) {
            return (StatusCode::FORBIDDEN, "budget_cohort: job read denied").into_response();
        }
        let status = q.status.unwrap_or(JobStatus::Open);
        if !matches!(status, JobStatus::Open | JobStatus::Closed) || q.closed_within.is_some() {
            return (
                StatusCode::BAD_REQUEST,
                "budget_cohort: use status=open or status=closed without a retention window",
            )
                .into_response();
        }
        if matches!(
            (status, q.terminal),
            (JobStatus::Open, Some(true)) | (JobStatus::Closed, Some(false))
        ) {
            return (
                StatusCode::BAD_REQUEST,
                "budget_cohort: terminal filter contradicts the selected status",
            )
                .into_response();
        }
        if q.lane
            || q.origin
            || q.full
            || q.failed_verbs
            || q.human_required_view
            || q.pick.is_some()
            || q.step_pick.is_some()
        {
            return (
                StatusCode::BAD_REQUEST,
                "budget_cohort: row display options are unavailable for aggregate counts",
            )
                .into_response();
        }
        Some(status)
    } else {
        None
    };
    if let Some(slug) = q.unassigned_ready_step.as_deref() {
        if slug.is_empty() || slug.trim() != slug || slug.chars().any(char::is_control) {
            return (
                StatusCode::BAD_REQUEST,
                "unassigned_ready_step: expected a nonempty step slug without surrounding whitespace or control characters",
            )
                .into_response();
        }
        // A batch reader needs to distinguish an empty scope from a denied read.
        if matches!(scope, JobScope::None) {
            return (
                StatusCode::FORBIDDEN,
                "unassigned_ready_step: job read denied",
            )
                .into_response();
        }
    }
    let kinds = match kind_set_from_query(q.kinds.as_deref(), "kinds") {
        Ok(value) => value,
        Err(error) => return (StatusCode::BAD_REQUEST, error).into_response(),
    };
    let excluded_kinds = match kind_set_from_query(q.exclude_kinds.as_deref(), "exclude_kinds") {
        Ok(value) => value,
        Err(error) => return (StatusCode::BAD_REQUEST, error).into_response(),
    };
    let oldest_first = match q.order.as_deref() {
        None | Some("newest") => false,
        Some("oldest") => true,
        Some(_) => {
            return (StatusCode::BAD_REQUEST, "order: expected oldest or newest").into_response();
        }
    };

    // The two metadata filters are refused at the boundary rather than
    // bound as-is: a document or key the SQL would accept and match
    // nothing with is a confident wrong answer, not an empty one.
    let metadata_contains = match metadata_containment_from_query(q.metadata.as_deref()) {
        Ok(doc) => doc,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    let metadata_has = match metadata_key_from_query(q.metadata_has.as_deref()) {
        Ok(key) => key,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    if q.company_outcome
        .as_deref()
        .is_some_and(|slug| !crate::company_outcome::is_slug(slug))
    {
        return (
            StatusCode::BAD_REQUEST,
            "company_outcome: expected a slug of up to 64 lowercase ASCII characters",
        )
            .into_response();
    }
    let partition = match partition_from_query(q.partition.as_deref(), q.simulated) {
        Ok(p) => p,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    let department = match department_filter(q.department.as_deref(), &state).await {
        Ok(d) => d,
        Err(resp) => return resp,
    };
    let (pick, step_pick) = match (
        crate::pick::parse(q.pick.as_deref(), "pick"),
        crate::pick::parse(q.step_pick.as_deref(), "step_pick"),
    ) {
        (Ok(pick), Ok(step_pick)) => (pick, step_pick),
        (Err(why), _) | (_, Err(why)) => {
            return (StatusCode::BAD_REQUEST, why).into_response();
        }
    };

    let filter = JobFilter {
        step_completed_since: q.step_completed_since,
        unassigned_ready_step: q.unassigned_ready_step,
        kind: q.kind,
        kinds,
        excluded_kinds,
        oldest_first,
        kind_prefix: q.kind_prefix,
        department,
        status: cohort_status.or(q.status),
        owner_id: q.owner_id,
        subject_id: q.subject_id,
        waiting_on: q.waiting_on,
        closed_since: closed_since_from(q.closed_within, &state).await,
        terminal: q.terminal,
        metadata_contains,
        metadata_has,
        company_outcome: q.company_outcome,
        scope,
        partition,
        ..Default::default()
    };
    // Whole-row events can approach a MiB each. Bound the diagnostic
    // independently of the display page and fetch one extra visible row
    // to determine coverage from the page's own snapshot.
    const BUDGET_COHORT_LIMIT: i64 = 32;
    let max_limit = if q.budget_cohort {
        BUDGET_COHORT_LIMIT
    } else {
        MAX_LIMIT
    };
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, max_limit);
    let offset = q.offset.unwrap_or(0).max(0);
    let fetch_limit = limit + i64::from(q.budget_cohort);

    // Scope is applied in the adapter — the returned `total` is the
    // DB-wide count of jobs matching the filter AND the caller's
    // policy scope, and every row in `jobs` is already visible to
    // them. No post-filter pass needed.
    let (jobs, total) = match state.jobs.list_jobs(&filter, fetch_limit, offset).await {
        Ok(r) => r,
        Err(e) if q.budget_cohort => {
            tracing::warn!(error = %e, "packet budget page read failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "budget_cohort: selected job page could not be read",
            )
                .into_response();
        }
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    };

    if let Some(status) = cohort_status {
        use crate::packet_budget::{BUDGET, NEAR_BUDGET, WARN_AT, count_current_job_updates};

        let actor = user
            .ambient_actor()
            .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
        let stamp = state.publisher.stamp_with_actor(actor).await;
        let examined = jobs.len().min(limit as usize);
        let has_more = jobs.len() > examined;
        let counts = match count_current_job_updates(jobs.into_iter().take(examined), &stamp) {
            Ok(counts) => counts,
            Err(e) => {
                tracing::warn!(error = %e, "packet budget page measurement failed");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "budget_cohort: selected job page could not be measured",
                )
                    .into_response();
            }
        };
        return Json(serde_json::json!({
            "event_kind": events::JOB_UPDATED,
            "status": status,
            "budget_bytes": BUDGET,
            "near_budget_from_bytes": NEAR_BUDGET,
            "warning_band_from_bytes": WARN_AT,
            "page": {"offset": offset, "limit": limit, "examined": examined, "has_more": has_more},
            "warning_band": counts.warning_band,
            "near_budget": counts.near_budget,
            "at_or_over_budget": counts.at_or_over_budget,
        }))
        .into_response();
    }

    // Enrich each job with its steps so the list view can show progress.
    // THIS IS A WIRE CONTRACT, NOT A CONVENIENCE (backlog d0ee20f8):
    // `infra/ops/ops-runner.sh` reads the `execute` step off each LISTED
    // row and skips a packet it cannot find one on, so removing this
    // loop stops the ops queue without erroring anywhere. It is also the
    // standing refutation of "write the fact at the request level so a
    // reader need not fetch steps" — the shortcut that put a second
    // spelling of the verb's exit on the request (50fede8b): a
    // request-level reader never had to fetch them. Held by
    // tests/a_listed_packet_carries_its_steps.rs. Every step rides; its
    // `metadata` and `fields` only when the read says `full=true`, as
    // the ops-runner does (backlog 9b473d4a; the default since ea80b5fd).
    //
    // So a failed steps read FAILS the list, naming the packet. It used
    // to answer `unwrap_or_default()`: the row went out with `steps: []`,
    // which is exactly the row the ops-runner skips as "has no execute
    // step" — a read failure the wire could not tell from a packet
    // without work (backlog f6c97006).
    let mut enriched: Vec<serde_json::Value> = Vec::with_capacity(jobs.len());
    let mut view_steps = std::collections::HashMap::<_, Vec<_>>::new();
    if q.human_required_view {
        // The HUD reads a page repeatedly. Reuse the existing batch port:
        // PgJobs reads this bounded ID set once, rather than once per job.
        let ids: Vec<_> = jobs.iter().map(|job| job.id).collect();
        let steps = match state.jobs.list_steps_for_jobs(&ids).await {
            Ok(steps) => steps,
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("human-required view steps unreadable: {error}"),
                )
                    .into_response();
            }
        };
        for step in steps {
            view_steps.entry(step.job_id).or_default().push(step);
        }
    }
    for job in &jobs {
        let steps = if q.human_required_view {
            // The successful batch established absence, not an error fallback.
            view_steps.remove(&job.id).unwrap_or_default()
        } else {
            match state.jobs.list_steps(&job.id).await {
                Ok(steps) => steps,
                Err(e) => return steps_unreadable(&job.id, &e),
            }
        };
        // The band the stored word falls in rides beside the word on
        // every row (design 67f17da0 D5, car 2a; `priority_bands`).
        let band = match super::priority_bands::band_value(job.priority) {
            Ok(band) => band,
            Err(why) => return super::priority_bands::unreadable_band(why),
        };
        if q.human_required_view {
            let mut human_steps: Vec<_> = steps.iter().filter_map(human_required_step).collect();
            // A reserved release the door would grant its actor is a
            // person's work too (design 58c72d95): one line, on the
            // review step, judged only when that step is open and
            // names a releaser. It replaces the step's plain line, so a
            // step id is listed once.
            if reserved_review(&steps).is_some()
                && let Some(line) = reserved_release_line(&state, &user, job, &steps).await
            {
                human_steps.retain(|s| s["id"] != line["id"]);
                human_steps.push(line);
            }
            // No job/step metadata or receipts ride this frequently read view.
            // Empty jobs remain: filtering them here would break offset/total.
            enriched.push(serde_json::json!({
                "id": job.id, "kind": job.kind, "title": job.title,
                "status": job.status, "priority": job.priority,
                "priority_band": band,
                "opened_on": job.opened_on, "steps": human_steps,
            }));
            continue;
        }
        let mut j = serde_json::to_value(job).unwrap_or_default();
        j["steps"] = listed_steps(&steps, q.full, q.failed_verbs, step_pick.as_deref());
        j["priority_band"] = band;
        // A picked row's `metadata` is REMOVED, not narrowed: a narrowed
        // one would read as a packet that recorded nothing else.
        if let (Some(paths), serde_json::Value::Object(o)) = (pick.as_deref(), &mut j) {
            o.remove("metadata");
            o.insert("picked".into(), crate::pick::picked(&job.metadata, paths));
        } else if job.kind == "backlog-item" {
            match tag_kinds.as_ref() {
                Ok(registry) => j["tag_values"] = serde_json::json!(registry.values(job)),
                Err(error) => return tag_registry_error(error),
            }
        }
        if q.lane {
            j["lane"] =
                serde_json::to_value(crate::channels::lane_of(&job.metadata)).unwrap_or_default();
        }
        if q.origin {
            j["origin"] =
                serde_json::to_value(crate::origin::origin_of(&job.metadata)).unwrap_or_default();
        }
        enriched.push(j);
    }
    // THE ENVELOPE IS A WIRE CONTRACT TOO (backlog 10eecbbc): shell,
    // Rust and the web read these four fields, and three of those
    // readers DEFAULT a missing `total` to the page's length or to 0 —
    // so dropping or reshaping it turns every truncated page into a
    // whole list without an error anywhere. `limit` echoes the limit
    // APPLIED (after the clamp), not the one asked for. The readers and
    // what each assumes are listed, and held, in
    // tests/the_list_envelope_holds_what_its_readers_assume.rs. `full`
    // echoes the step shape SERVED, so a reader holding a slim page can
    // see why a step has no metadata (backlog 9b473d4a). `pick` and
    // `step_pick` echo the paths applied, and only when sent, so no
    // other reader meets a field it did not ask for (1b5a14fe).
    let mut envelope = serde_json::json!({
        "data": enriched,
        "total": total,
        "limit": limit,
        "offset": offset,
        "full": q.full,
    });
    if let Some(slug) = filter.unassigned_ready_step {
        envelope["unassigned_ready_step"] = serde_json::json!(slug);
    }
    if q.human_required_view {
        // Even an empty answer qualifies its schema; an old API ignoring
        // the flag must never become a confident empty human-work board.
        envelope["human_required_view"] = serde_json::json!(1);
    }
    for (name, paths) in [("pick", pick), ("step_pick", step_pick)] {
        if let Some(paths) = paths {
            envelope[name] = serde_json::json!(paths);
        }
    }
    Json(envelope).into_response()
}

/// Resolve `closed_within=<days>` to a date on the authoritative
/// clock, not the process's wall time — the sim runs on boss-clock and
/// a board asking for "the last 14 days" must mean the same fortnight
/// the packets were closed in.
async fn closed_since_from<R: JobsRepository, B: EventBus>(
    days: Option<i64>,
    state: &JobsApiState<R, B>,
) -> Option<chrono::NaiveDate> {
    let days = days?;
    // Negative or absurd values are a caller mistake, not a filter:
    // clamp rather than return an empty board with no explanation.
    let days = days.clamp(0, 3650);
    let today = boss_clock_client::now_from(&state.clock).await.date_naive();
    Some(today - chrono::Duration::days(days))
}

#[derive(Deserialize)]
pub(super) struct AssignmentsQuery {
    /// Steps assigned to this employee are returned.
    assignee_id: Option<String>,
    /// Comma-separated role slugs. Matches include unassigned steps
    /// and active steps held by peers. A ready step assigned to a
    /// peer is excluded. Example: `roles=bookkeeper,head-brewer`.
    roles: Option<String>,
    /// Bulk mode: when true, ignore `assignee_id`/`roles` and return the
    /// entire assigned-and-workable backlog (every open-Job Ready/Active
    /// step that has an assignee) in one query. The sim workforce's pull.
    #[serde(default)]
    all_assigned: bool,
    /// `for=me`: the VIEWER's queue — their id and every id the agents
    /// registry ties to it, plus the roles they hold ([`crate::me`];
    /// backlog 74569e94, design ea906603 Q2). It is the only value, and
    /// it stands alone: beside `assignee_id`, `roles` or `all_assigned`
    /// it is refused, never silently one read or the other.
    #[serde(rename = "for")]
    for_whom: Option<String>,
    /// `held=own`, beside `for=me` only: the viewer's ids and aliases
    /// alone, without the roles they hold, and the answer's `for` block
    /// says so (`held: "own"`, `roles: []`). The urgent-first door counts
    /// only the caller's own rows, and paging the role half — 1452 rows
    /// for agent-claude-b on 2026-11-21, written between pages — refused
    /// every dispatch (backlog fa402f71). The echo lets a reader tell
    /// this answer from an older server's, which ignores the key.
    held: Option<String>,
    /// Opt in to the latest-editor predicate for visible car review
    /// rows. This observes independence only, for the viewer.
    #[serde(default)]
    review_independence: bool,
    limit: Option<i64>,
    /// Explicit viewer paging. Pages attest one complete, bounded,
    /// scope-filtered queue snapshot; legacy reads keep their cut flag.
    offset: Option<i64>,
}

/// The one value `for=` takes.
const FOR_ME: &str = "me";

/// The one value `held=` takes.
const HELD_OWN: &str = "own";

/// Pull surface for the "human-powered state machine" dispatcher:
/// open, workable steps (Ready | Active). The role-inclusive read
/// includes direct assignments, unassigned role work and active
/// peer-held role work. Use `for=me&held=own` for a personal queue.
/// The read does not determine authority to claim or complete a step.
/// Consumed by the SPA My Day surface and the sim's
/// workforce loop (which queries as each simulated employee). Returns
/// `{ data: [AssignmentRow], total, truncated }`: `total` is counted
/// before the limit cut, and `truncated` is true whenever `data` is not
/// the whole queue ([`cut_to`]; backlog 09074ada).
pub(super) async fn list_assignments<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<AssignmentsQuery>,
) -> Response {
    // Each row names a packet and carries its step, so the queue is a
    // packet read: refused to a caller denied Read on job, and cut to
    // the rows inside the caller's scope (backlog 046832d3 — until then
    // `all_assigned=true` handed the whole backlog to anyone, and
    // `assignee_id=` anybody's queue).
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    // `for=me` decides the selectors before any row is read.
    let me = match q.for_whom.as_deref() {
        None => None,
        Some(FOR_ME) if q.assignee_id.is_some() || q.roles.is_some() || q.all_assigned => {
            return (
                StatusCode::BAD_REQUEST,
                "for=me stands alone: it names its own assignees and roles, so it is refused \
                 beside assignee_id, roles or all_assigned rather than answering one of them",
            )
                .into_response();
        }
        Some(FOR_ME) => match resolve_me(&state, &user).await {
            Ok(me) => Some(me),
            Err(refusal) => return refusal,
        },
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("for={other:?} names nobody this endpoint knows; the one value is for=me"),
            )
                .into_response();
        }
    };
    // `held=own` narrows `for=me` to the viewer's own rows; anything
    // else is refused, never silently the whole queue (backlog fa402f71).
    let me = match (q.held.as_deref(), me) {
        (None, me) => me,
        (Some(HELD_OWN), Some((mut own, agents))) => {
            own.roles.clear();
            Some((own, agents))
        }
        (Some(other), _) => {
            return (
                StatusCode::BAD_REQUEST,
                format!(
                    "held={other:?} is refused: the one value is held=own, and only beside for=me"
                ),
            )
                .into_response();
        }
    };
    let held_own = q.held.is_some();
    if q.review_independence && me.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            "review_independence requires for=me",
        )
            .into_response();
    }
    // A limit is on the rows the caller is HANDED: a caller whose scope
    // cuts rows asks the store for the ceiling and takes its limit from
    // what survives the cut, or the limit is spent on rows it never sees
    // (review of 0c0405ac, finding #6).
    let cut = !matches!(scope, boss_policy_client::Scope::All);
    if let Some(offset) = q.offset
        && (me.is_none() || !(0..=BULK_ASSIGNED_LIMIT).contains(&offset))
    {
        return (
            StatusCode::BAD_REQUEST,
            "assignment offset requires for=me and a value within the bounded scan",
        )
            .into_response();
    }
    let fetch = |limit: i64, ceiling: i64| if cut { ceiling } else { limit };
    // THE WHOLE BACKLOG IS FOR A CALLER WHOSE SCOPE CUTS NOTHING (backlog
    // aba2bb26, the re-review of car 94469495). For anyone else the rule
    // above made the store read its 50,000-row ceiling and every one of
    // those packets before the cut — `all_assigned=true&limit=1` from any
    // `self`-scoped login — to answer a handful of rows the caller's own
    // selectors already reach. Its one reader is the sim workforce, which
    // the sim's policy grants every packet; a scoped caller is refused
    // and pointed at the queue that is its own.
    if q.all_assigned && cut {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "all_assigned reads every assigned step in the system, and your \
                          read scope does not reach every packet",
                "hint": "ask for your own queue: assignee_id=<you>&roles=<your role>",
            })),
        )
            .into_response();
    }
    // Bulk path: the whole assigned backlog in one query (sim workforce).
    if q.all_assigned {
        let limit = q
            .limit
            .unwrap_or(BULK_ASSIGNED_LIMIT)
            .clamp(1, BULK_ASSIGNED_LIMIT);
        // One row past the limit, so a full read is told from a whole
        // one (backlog 09074ada).
        return match state.jobs.list_assigned_workable(limit + 1).await {
            Ok(rows) => {
                let saturated = rows.len() as i64 > limit;
                let rows = match assignments_in_scope(&state, &user, &scope, rows).await {
                    Ok(rows) => rows,
                    Err(refusal) => return refusal,
                };
                let (rows, total, truncated) = cut_to(rows, limit, saturated);
                let now = state.clock.try_now().await.ok().map(|reading| reading.now);
                let rows: Vec<_> = rows
                    .iter()
                    .map(|row| assignment_window_json(row, now))
                    .collect();
                Json(serde_json::json!({ "data": rows, "total": total, "truncated": truncated }))
                    .into_response()
            }
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
    }
    let (ids, roles): (Vec<String>, Vec<String>) = match &me {
        Some((me, _)) => (me.ids.clone(), me.roles.clone()),
        None => (
            q.assignee_id.into_iter().collect(),
            q.roles
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        ),
    };
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    // No selector at all → empty (avoid returning the whole table).
    if ids.is_empty() && roles.is_empty() {
        return Json(serde_json::json!({ "data": [], "total": 0, "truncated": false }))
            .into_response();
    }
    // One store read per assignee — or one roles-only read when none is
    // named — each routed on its own, then each step once. Several ids
    // only under `for=me`, where one actor answers to several spellings.
    let selectors: Vec<Option<&str>> = if ids.is_empty() {
        vec![None]
    } else {
        ids.iter().map(|id| Some(id.as_str())).collect()
    };
    let mut rows: Vec<crate::port::AssignmentRow> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut waits = Vec::new();
    // Releases reserved for an assignee read here, by review step
    // (backlog ee9a627a).
    let mut releases: HashMap<String, serde_json::Value> = HashMap::new();
    // Whether any one read came back FULL: each asks one row past its
    // size, so a read that answers more held rows it never returned, and
    // the merged queue is then a floor, never the whole (backlog
    // 09074ada — under `for=me` the alias reads sort together, and the
    // newest nominations were the ones a full read dropped).
    let mut saturated = false;
    for who in &selectors {
        // Paging must see the complete selector union before slicing it.
        // Keep scoped scans at their existing ceiling; do not turn a
        // narrowed viewer into an all-assigned 50k packet scan.
        let asked = if q.offset.is_some() {
            if cut { MAX_LIMIT } else { BULK_ASSIGNED_LIMIT }
        } else {
            fetch(limit, MAX_LIMIT)
        };
        let got = match state.jobs.list_assignments(*who, &roles, asked + 1).await {
            Ok(got) => got,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
        saturated |= got.len() as i64 > asked;
        // A car's proof that waits on a named actor's act is that
        // actor's row and nobody else's (backlog fb286c15), routed by
        // the reader the shed uses, before the scope cut.
        let (got, owned) =
            match crate::owned_wait_queue::route(state.jobs.as_ref(), *who, got).await {
                Ok(routed) => routed,
                Err(e) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
                }
            };
        rows.extend(
            got.into_iter()
                .filter(|r| seen.insert(r.step.id.to_string())),
        );
        waits.extend(owned);
        let Some(who) = who else { continue };
        match reserved_for_assignee(&state, &user, &scope, who).await {
            Ok(reserved) => {
                for (row, wait) in reserved {
                    let step = row.step.id.to_string();
                    if seen.insert(step.clone()) {
                        rows.push(row);
                    }
                    releases.insert(step, wait);
                }
            }
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        }
    }
    // Several reads, one queue: in admission order, as each read was
    // (stable, so one packet's steps keep their protocol order).
    if selectors.len() > 1 || !releases.is_empty() {
        rows.sort_by_key(|r| r.opened_on);
    }
    let mut rows = match assignments_in_scope(&state, &user, &scope, rows).await {
        Ok(rows) => rows,
        Err(refusal) => return refusal,
    };
    // The explanation participates in page identity, but the sampling
    // instant does not: ordinary clock ticks keep a stable snapshot;
    // expiry or an unread clock must not silently mix different views.
    let recovery_now = state.clock.try_now().await.ok().map(|reading| reading.now);
    let (rows, total, truncated, paging) = if let Some(offset) = q.offset {
        if saturated || rows.len() as i64 > BULK_ASSIGNED_LIMIT {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "assignment paging cannot establish the whole queue within its scan bound",
            )
                .into_response();
        }
        // UUID tie breakers are fixed across selector reads and pages.
        rows.sort_by_key(|r| {
            (
                r.opened_on,
                r.job_id.to_string(),
                r.step.sort_order,
                r.step.id.to_string(),
            )
        });
        let total = rows.len();
        use sha2::{Digest, Sha256};
        let recovery_readings: Vec<_> = rows
            .iter()
            .map(|row| {
                row.recovery_window
                    .as_ref()
                    .map(|window| window.reading(recovery_now))
            })
            .collect();
        let bytes = match serde_json::to_vec(&(&rows, recovery_readings)) {
            Ok(bytes) => bytes,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
        let snapshot = hex::encode(Sha256::digest(bytes));
        let more = (offset as usize).saturating_add(limit as usize) < total;
        let page = rows
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();
        (
            page,
            total,
            more || offset > 0,
            Some(serde_json::json!({
                "offset": offset, "limit": limit, "has_more": more, "snapshot": snapshot,
            })),
        )
    } else {
        let (rows, total, truncated) = cut_to(rows, limit, saturated);
        (rows, total, truncated, None)
    };
    // WHETHER ANYONE IS ON EACH CLAIM (backlog e2519eca item 2): under
    // `for=me`, an ACTIVE row an agent holds carries the run the top
    // board reads for it — the one predicate, over the same open-run
    // read. Judged only for a caller who reads every packet and only on
    // a whole page, exactly as the board: a run outside a narrowed
    // scope or past a cut page would read as a confident wrong
    // "no-run". The runs are read only when some row is claimed.
    let claims = match &me {
        Some((_, agents)) if rows.iter().any(|r| r.step.status == StepStatus::Active) => {
            let runs = if cut {
                None
            } else {
                // A cut page is dropped before its steps are read
                // (backlog 1927aca5).
                super::regions::read_whole_open_runs(&state, crate::port::JobScope::All).await
            };
            // The runs the claims name by edge, closed ones included, so
            // a reviewer that delivered and closed is not read as gone
            // (backlog 06a6a11a); one whose read failed reads unread.
            let named = match &runs {
                Some(open) => {
                    super::regions::read_named_runs(&state, rows.iter().map(|r| &r.step), open)
                        .await
                }
                None => crate::outranks::NamedRuns::default(),
            };
            let now = boss_clock_client::now_from(&state.clock).await;
            Some((runs, named, agents.clone(), now))
        }
        _ => None,
    };
    // Read only the visible reviews on this page. Like the run
    // annotation above, this is a point-in-time observation, not part
    // of the assignment snapshot or a claim verdict.
    let independence = match &me {
        Some((me, _)) if q.review_independence && !cut => {
            match review_independence_for_page(state.jobs.as_ref(), &rows, me).await {
                Ok(readings) => readings,
                Err(error) => {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        format!("review independence could not be read: {error}"),
                    )
                        .into_response();
                }
            }
        }
        _ => HashMap::new(),
    };
    let data: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            let mut v = assignment_row_json(r, &state.step_registry, recovery_now);
            if q.review_independence && is_car_review(r) {
                let reading = independence
                    .get(&r.job_id)
                    .copied()
                    .unwrap_or(ReviewIndependence::Unread);
                v["review_independence"] = serde_json::json!(reading);
            }
            // The review's claim is its reviewer's: whether anyone is on it
            // says nothing about the release its releaser owes.
            let release = releases.get(&r.step.id.to_string());
            if let Some((runs, named, agents, now)) = &claims
                && release.is_none()
            {
                let reading = crate::outranks::claim_run(
                    &r.job_id.to_string(),
                    &r.step,
                    runs.as_deref()
                        .map(|open| crate::outranks::Runs { open, named }),
                    agents.as_ref(),
                    *now,
                );
                if let Some(reading) = reading {
                    v["run"] = serde_json::to_value(reading).unwrap_or_default();
                }
            }
            // The act's words and the car ride on the row, so the
            // owner's queue says what to do without a second read.
            if let Some(wait) = release {
                v[crate::owned_wait_queue::ROW_KEY] = wait.clone();
            } else if let Some((car, w)) = waits.iter().find(|(car, _)| *car == r.job_id) {
                v[crate::owned_wait_queue::ROW_KEY] = serde_json::json!({
                    "owner": w.owner.to_string(),
                    "on": w.on,
                    "car": car.to_string(),
                });
            }
            v
        })
        .collect();
    let mut body = serde_json::json!({ "data": data, "total": total, "truncated": truncated });
    if q.review_independence {
        body["review_independence"] = serde_json::json!(1);
    }
    if let Some(serde_json::Value::Object(paging)) = paging {
        for (key, value) in paging {
            body[&key] = value;
        }
    }
    // Whom `for=me` read for, so a surface can say "assigned to you (+
    // your alias)" from the answer rather than guess it.
    if let Some((me, _)) = &me {
        body["for"] = serde_json::to_value(me).unwrap_or_default();
        if held_own {
            body["for"]["held"] = serde_json::Value::from(HELD_OWN);
        }
    }
    Json(body).into_response()
}

fn is_car_review(row: &crate::port::AssignmentRow) -> bool {
    crate::eligibility::is_car_review(&row.workflow, &row.step)
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
enum ReviewIndependence {
    Independent,
    Refused { reason: ReviewIndependenceRefusal },
    // A scope-filtered viewer does not read other packets merely
    // because its assignment page mentions a related car.
    Unread,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ReviewIndependenceRefusal {
    LatestEditor,
    NoEditorRecorded,
}

async fn review_independence_for_page<R: JobsRepository>(
    jobs: &R,
    page: &[crate::port::AssignmentRow],
    viewer: &crate::me::Me,
) -> Result<HashMap<JobId, ReviewIndependence>, crate::JobsError> {
    use crate::eligibility::{NotOffered, RunFact, review_refusal};

    let reviews: HashMap<_, _> = page
        .iter()
        .filter(|row| is_car_review(row))
        .map(|row| (row.job_id, &row.step))
        .collect();
    if reviews.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<_> = reviews.keys().copied().collect();
    let cars = jobs.get_jobs(&ids).await?;
    let run_agents = super::stations::review_run_agents(jobs, &cars).await?;
    Ok(cars
        .iter()
        .filter_map(|car| {
            let step = *reviews.get(&car.id)?;
            let run = RunFact::Read(run_agents.get(&car.id.to_string()).map(String::as_str));
            let reason = match review_refusal(car, step, run, |id| {
                viewer.ids.iter().any(|alias| alias == id)
            }) {
                Some(NotOffered::IsLatestEditor(_)) => ReviewIndependence::Refused {
                    reason: ReviewIndependenceRefusal::LatestEditor,
                },
                Some(NotOffered::NoEditorRecorded) => ReviewIndependence::Refused {
                    reason: ReviewIndependenceRefusal::NoEditorRecorded,
                },
                None => ReviewIndependence::Independent,
            };
            Some((car.id, reason))
        })
        .collect())
}

/// Who `for=me` is, from the request's identity and the agents
/// registry ([`crate::me::me`]). Refused 401 when the request names
/// nobody — an empty queue would read as "nothing needs you" — and 503
/// when the registry cannot answer, because the viewer read alone would
/// drop every row on an alias without saying so. A deployment with no
/// registry wired has no aliases to expand, so its viewer is read alone.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
async fn resolve_me<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
) -> Result<(crate::me::Me, Option<crate::outranks::Agents>), Response> {
    let Some(id) = self_id(user) else {
        return Err((
            StatusCode::UNAUTHORIZED,
            "for=me names nobody: the request carried no identity (x-boss-user)",
        )
            .into_response());
    };
    let agents = match state.agent_budget.as_ref() {
        None => Vec::new(),
        Some(door) => door.agents.list().await.map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "for=me could not be expanded: the agents registry did not answer ({e}); \
                     reading the viewer alone would drop every step on an alias"
                ),
            )
                .into_response()
        })?,
    };
    let original = crate::me::me(id, &user.role, &agents);
    if let Some(reporter) = state.role_guards.as_ref() {
        reporter.observe_selection(
            "assignments-for-me-roles",
            user,
            &original.roles,
            |candidate| Some(crate::me::me(id, &candidate.role, &agents).roles),
        );
    }
    // Every id an agent acts as, for whether a claim's holder has a run
    // to read (backlog e2519eca item 2) — the set the top board builds
    // off the same registry rows. No registry wired: nobody can say.
    let agent_ids = state.agent_budget.as_ref().map(|_| {
        agents
            .into_iter()
            .flat_map(|r| std::iter::once(r.id).chain(r.aliases))
            .collect()
    });
    Ok((original, agent_ids))
}

/// The assignment rows `user` may see: those on a packet
/// inside `scope`, and those whose step is the caller's own work —
/// handed to them, or claimable by the role they hold
/// ([`step_is_callers`]) — even on a packet they do not own. It is the
/// rule the single-packet reads admit a packet by, so every row here
/// names a packet the caller can open. The packets of the other rows
/// are read in one batch ([`readable_job_ids`]).
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
async fn assignments_in_scope<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    rows: Vec<crate::port::AssignmentRow>,
) -> Result<Vec<crate::port::AssignmentRow>, Response> {
    // Every row is on an OPEN packet: `list_assignments` and
    // `list_assigned_workable` return only steps of open Jobs (port.rs),
    // which is the status the role half of `step_is_callers` asks for.
    let others = rows
        .iter()
        .filter(|r| !step_is_callers(user, true, &r.step))
        .map(|r| r.job_id);
    let readable = readable_job_ids(state, user, scope, others).await?;
    Ok(rows
        .into_iter()
        .filter(|r| {
            let original = readable.contains(&r.job_id) || step_is_callers(user, true, &r.step);
            match &state.role_guards {
                Some(report) => report.observe_captured(
                    "assignment-row-under-granted-scope",
                    "visibility",
                    user,
                    original,
                    |candidate| {
                        if matches!(scope, boss_policy_client::Scope::All)
                            || readable.contains(&r.job_id)
                            || step_is_callers(candidate, true, &r.step)
                        {
                            Some(true)
                        } else if !step_is_callers(user, true, &r.step) {
                            // The original read captured this packet's scope result.
                            Some(false)
                        } else {
                            // The original role shortcut skipped its packet read.
                            None
                        }
                    },
                ),
                None => original,
            }
        })
        .collect())
}

/// The first `limit` rows, the count they were cut from, and whether
/// the answer is a cut one (backlog 09074ada). The count is taken
/// BEFORE the cut: until then `total` was `rows.len()` after it, so a
/// queue cut at 1000 answered `total: 1000` and read as whole, and
/// `boss dispatch --next` reported "none nominated" with the caller's
/// newest nominations past the cut. `saturated` says a store read came
/// back full, so the count itself is a floor: the answer is cut then
/// even when the rows fit.
fn cut_to(
    rows: Vec<crate::port::AssignmentRow>,
    limit: i64,
    saturated: bool,
) -> (Vec<crate::port::AssignmentRow>, usize, bool) {
    let total = rows.len();
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    let truncated = saturated || total > keep;
    (rows.into_iter().take(keep).collect(), total, truncated)
}

/// One assignment row, plus the completion contract of its step kind.
///
/// WHY THE SERVER ANSWERS THIS. David, 2026-08-16: *"it probably makes
/// sense to have a special separation between jobs that are in a queue
/// with a human-only policy with jobs that agents are also eligible
/// for as a practical consideration"* — and, on why the distinction
/// matters at all: *"We intentionally do not want many protocols where
/// policy requires a human because that is slow."*
///
/// That separation is already data. `StepType::completion` is the
/// closed axis of the step alphabet: `human` means an operator holding
/// the `authority_role` completes it, `agent` means the dispatcher
/// executes it on `step.ready` and the human workforce never pulls it.
/// So the queue split needs no new field, no new policy concept, and
/// no list of kinds in the frontend — just the registry fact the
/// server already holds, carried on the row.
///
/// `null` when the StepType registry does not know the kind. That is
/// a real condition (a tenant protocol naming a kind this deployment
/// has not registered) and it is reported rather than smoothed over;
/// the reader's job is to treat an unknown contract as needing a
/// person, which is the safe direction — it puts the packet in front
/// of somebody instead of filing it under "an agent will get it".
fn assignment_window_json(
    row: &crate::port::AssignmentRow,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> serde_json::Value {
    let mut v = serde_json::to_value(row).unwrap_or_default();
    v["recovery_window"] = row
        .recovery_window
        .as_ref()
        .map(|window| window.reading(now))
        .unwrap_or(serde_json::Value::Null);
    v
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum ExpectedExecutor {
    Person,
    Agent,
    Automation,
    Unspecified,
}

/// The executor declared by the recorded step. A role is authority to
/// act. An unmarked checklist under that role does not identify who
/// moves it, even when its kind has a human completion contract.
pub(super) fn expected_executor(
    step: &boss_core::job::Step,
    kind: Option<&crate::step_registry::StepType>,
) -> ExpectedExecutor {
    use crate::step_registry::Completion;
    use boss_core::job::Assurance;

    let presence = step.assurance_required == Some(Assurance::Presence)
        || kind.is_some_and(|kind| kind.assurance_floor == Assurance::Presence);
    let sign_off = !step.sign_offs_required.is_empty()
        || kind.is_some_and(|kind| !kind.sign_offs_required.is_empty());
    if crate::human_only::declared(&step.metadata) || presence || sign_off {
        ExpectedExecutor::Person
    } else if crate::agent_spec::agent_takes(&step.metadata) {
        ExpectedExecutor::Agent
    } else if kind.is_some_and(|kind| kind.completion == Completion::Agent) {
        ExpectedExecutor::Automation
    } else {
        ExpectedExecutor::Unspecified
    }
}

fn assignment_row_json(
    row: &crate::port::AssignmentRow,
    steps: &crate::step_registry::StepRegistry,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> serde_json::Value {
    let mut v = assignment_window_json(row, now);
    let kind = steps.get(&row.step.kind);
    v["step"]["completion"] =
        serde_json::to_value(kind.map(|t| t.completion)).unwrap_or(serde_json::Value::Null);
    // The second registry fact the queues split on (291a73a7, option
    // c): is completing this step a DECISION? Same null-when-unknown
    // contract as `completion`, and the same safe direction for the
    // reader — an unknown kind is treated as a decision for a person.
    v["step"]["decision_shaped"] =
        serde_json::to_value(kind.map(|t| t.decision_shaped)).unwrap_or(serde_json::Value::Null);
    // The third, and the only one read off the STEP rather than its
    // kind (backlog 1dd6d7ad): does the step's own agent block hand it
    // to an agent? A `checklist` is human by kind, yet the publish
    // review step carrying an analyst block read to David as his.
    v["step"]["agent_takes"] =
        serde_json::Value::Bool(crate::agent_spec::agent_takes(&row.step.metadata));
    v["step"]["expected_executor"] = serde_json::json!(expected_executor(&row.step, kind));
    v
}

#[derive(Deserialize)]
pub(super) struct JobsSummaryQuery {
    status: Option<JobStatus>,
}

/// Lightweight counts-by-kind for the operating-model view.
///
/// Returns `{ "counts": {kind: n}, "total": N, "status": "open"? }`.
/// Unlike /api/jobs, this doesn't paginate — the result is O(kinds)
/// not O(jobs), and the caller uses it to light up per-phase
/// counts on a company-map view without pulling 5k+ rows of
/// Job JSON over the wire.
///
/// The counts are of the packets the CALLER may read (backlog
/// 19f08bd6). This took no caller at all and counted every packet —
/// closed totals included, through `?status=` — for anyone, a
/// headerless guest among them, while every sibling packet read had
/// gone through [`job_read_scope`] since 046832d3. Now it asks that
/// door: a caller the policy denies is refused 403, an outage is 503,
/// and an allowed caller's counts are taken under the scope the list
/// takes its rows under (the same `scope_to_predicate` →
/// [`JobScope::from_predicate`] translation), so they equal what
/// `/api/jobs?status=` totals for that caller. [`jobs_live`] asks the
/// same door.
pub(super) async fn jobs_summary<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<JobsSummaryQuery>,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let scope = JobScope::from_predicate(
        &user,
        &boss_policy_client::scope_to_predicate(&scope, &user),
    );
    match state.jobs.count_jobs_by_kind(q.status, &scope).await {
        Ok(pairs) => {
            let total: i64 = pairs.iter().map(|(_, n)| *n).sum();
            let counts: serde_json::Map<String, serde_json::Value> = pairs
                .into_iter()
                .map(|(k, n)| (k, serde_json::Value::from(n)))
                .collect();
            Json(serde_json::json!({
                "counts": counts,
                "total": total,
                "status": q.status.map(job_status_str_public),
            }))
            .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JobsDailyFlowQuery {
    kind: String,
    partition: Option<String>,
    days: Option<i64>,
    through: Option<chrono::NaiveDate>,
    opened_by: Option<String>,
}

/// What one kind took in and closed on each of `days` UTC days ending
/// `through` (default 7, at most 31, ending today), counted under the
/// scope the list takes its rows under (backlog eaa23544: on 2026-11-26
/// the backlog took about 50 filings a day and no surface put the day's
/// closures beside them).
///
/// When supplied, `opened_by` narrows both counts to packets whose
/// admission recorded that exact signer. The counts describe only the
/// packets visible to the caller.
///
/// POLICY ANSWERS BEFORE THE QUERY IS JUDGED, which is why the query
/// arrives as a `Result`: as a plain extractor a missing `kind` was a
/// 400 to a caller nobody had asked about, and gate-run 15672ed7 refused
/// the route for it.
pub(super) async fn jobs_daily_flow<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    query: Result<Query<JobsDailyFlowQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let scope = JobScope::from_predicate(
        &user,
        &boss_policy_client::scope_to_predicate(&scope, &user),
    );
    let Query(q) = match query {
        Ok(q) => q,
        Err(rejection) => {
            return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response();
        }
    };
    let partition = match partition_from_query(q.partition.as_deref(), None) {
        Ok(partition) => partition,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    let days = q.days.unwrap_or(7);
    if !(1..=31).contains(&days) || q.kind.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "daily-flow needs a kind and 1 to 31 days",
        )
            .into_response();
    }
    if q.opened_by
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        return (StatusCode::BAD_REQUEST, "opened_by needs a nonblank signer").into_response();
    }
    let through = q
        .through
        .unwrap_or_else(|| boss_clock_client::wall_now().date_naive());
    let Some(since) = through.checked_sub_signed(chrono::Duration::days(days - 1)) else {
        return (
            StatusCode::BAD_REQUEST,
            "daily-flow window is outside the date range",
        )
            .into_response();
    };
    match state
        .jobs
        .job_daily_flow(
            &q.kind,
            partition,
            &scope,
            since,
            through,
            q.opened_by.as_deref(),
        )
        .await
    {
        Ok(days) => Json(crate::port::JobFlowReport {
            kind: q.kind,
            partition: partition.map_or("all", |p| p.as_str()).to_owned(),
            days,
        })
        .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Every kind's packet ledger for the caller — `{ "kinds": [ { kind,
/// packets, open, open_by_version: {"<version>": n}, newest_terminal } ] }`,
/// sorted by kind, a kind with no packet in scope absent. /it/registry
/// reads it to say how many in-flight packets run a version below their
/// kind's active one and which kinds have never run (backlogs 112c0535,
/// 5eacf6db; page audit 9da74410).
///
/// Its own read, not the public window. The decision on 112c0535 named a
/// field beside `counts` on `/api/jobs/live`, but a tenant may declare
/// that path public, and packets-ever and the newest terminal are closed
/// history, which 19f08bd6 took out of an anonymous caller's reach on the
/// summary. So this asks the same door as [`jobs_summary`] and counts
/// under the same scope, on a path no tenant can declare.
pub(super) async fn jobs_kinds<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let scope = JobScope::from_predicate(
        &user,
        &boss_policy_client::scope_to_predicate(&scope, &user),
    );
    match state.jobs.kind_ledger(&scope).await {
        Ok(kinds) => Json(serde_json::json!({ "kinds": kinds })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Public landing-page surface. Returns a small bundle of
/// "what's the brewery doing right now": per-Workflow counts of
/// open Jobs + a list of the most recently-opened in-flight
/// Jobs with their current step.
///
/// A packet read like its siblings (design d9dd9123, backlog 9274e151,
/// 2026-11-30): the counts and the feed are both taken under the CALLER's
/// read scope, and a caller policy denies is refused 403, the headerless
/// one included. It took no caller at all until then, and answered anyone
/// who reached this port with every kind's open count and twelve titles.
/// A stranger on an instance whose tenant declares this path arrives as
/// `public:visitor` (boss-gateway public_reads.rs), reading what that
/// tenant's policy grants `public-window`; core grants it nothing.
pub(super) async fn jobs_live<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    use crate::port::JobFilter;
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let scope = JobScope::from_predicate(
        &user,
        &boss_policy_client::scope_to_predicate(&scope, &user),
    );
    // Counts by kind (open only — closed Jobs are history; the
    // landing wants in-flight).
    let by_kind = match state
        .jobs
        .count_jobs_by_kind(Some(boss_core::job::JobStatus::Open), &scope)
        .await
    {
        Ok(pairs) => pairs,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let total: i64 = by_kind.iter().map(|(_, n)| *n).sum();
    let counts: serde_json::Map<String, serde_json::Value> = by_kind
        .into_iter()
        .map(|(k, n)| (k, serde_json::Value::from(n)))
        .collect();

    // Latest 12 open Jobs as a "what's running right now" feed.
    let filter = JobFilter {
        status: Some(boss_core::job::JobStatus::Open),
        scope,
        // Every partition the scope admits. What a stranger sees of it is
        // the public-window grant's to narrow (design d9dd9123), and the
        // scope vocabulary has no word for a partition yet.
        ..Default::default()
    };
    let jobs = match state.jobs.list_jobs(&filter, 12, 0).await {
        Ok((jobs, _total)) => jobs,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    // Strip the heavy bits — the public surface only needs the
    // shape that lights up the landing's "in-flight" panel.
    let recent: Vec<serde_json::Value> = match jobs
        .into_iter()
        .map(|j| {
            Ok(serde_json::json!({
                "id": j.id.to_string(),
                "kind": j.kind,
                "title": j.title,
                "status": j.status,
                "priority": j.priority,
                // Beside the word, as every job read serves it (design
                // 67f17da0 D5, car 2a).
                "priority_band": super::priority_bands::band_value(j.priority)?,
                "subject_kind": boss_core::primitives::Subject::kind(&j.subject),
                "subject_id": boss_core::primitives::Subject::id(&j.subject),
                "opened_on": j.opened_on,
            }))
        })
        .collect::<Result<_, String>>()
    {
        Ok(recent) => recent,
        Err(why) => return super::priority_bands::unreadable_band(why),
    };

    Json(serde_json::json!({
        "counts": counts,
        "open_total": total,
        "recent": recent,
        // Sim_clock snapshot drives the public landing's
        // "simulated time: 2026-07-09" indicator + the /workflows
        // header. Derived from clock-api directly, so the date the
        // SPA shows always matches the timestamp events stamp.
        "sim_clock": sim_clock_state_from_clock(state.clock.as_ref()).await,
    }))
    .into_response()
}

/// Return the public kebab-case string for a JobStatus.
/// Mirrors the DB storage format used by the adapters.
pub(super) fn job_status_str_public(s: JobStatus) -> &'static str {
    match s {
        JobStatus::Draft => "draft",
        JobStatus::Open => "open",
        JobStatus::Closed => "closed",
        JobStatus::Cancelled => "cancelled",
    }
}

#[derive(Deserialize, Default)]
pub(super) struct CreateJobQuery {
    /// Kept on the wire ONLY so `false` can be refused by name
    /// (backlog afbf4f73). It used to create the Job row and skip
    /// materializing the Workflow's steps, for a sim path that posted
    /// its own step rows through POST /api/jobs/{id}/steps. That made
    /// an EMPTY packet of any kind on request — which the append guard
    /// then let a caller fill with a step of its own, `sign_offs` and
    /// `status` included: an ops-request's presence-assured approval,
    /// completed, stamped for a person who never touched a passkey.
    /// Nothing needs it (the sim's batch job flush has had no feed since
    /// the sim stopped posting step rows), so a packet is admitted WITH
    /// its protocol's steps or not at all. Dropping the field instead
    /// would be worse: serde ignores an unknown parameter, so a caller
    /// that asked for no steps would silently get them.
    #[serde(default = "default_materialize_steps")]
    materialize_steps: bool,
    /// Admit only if no open packet of this kind already names this
    /// subject, under the repository's one fence
    /// (`crate::open_subject`, backlog 66304b06). Absent is `false`;
    /// a protocol that declares the fence takes it either way.
    #[serde(default)]
    if_no_open_subject: bool,
}

fn default_materialize_steps() -> bool {
    true
}

impl CreateJobQuery {
    /// The query a door that files through [`create_job`] passes: the
    /// wire's default, steps materialized. `Default` is NOT that — the
    /// derived bool is `false`, which the create refuses — so a caller
    /// in this module names it (file_the_request.rs, backlog 7aef2405).
    pub(super) fn admitting_steps() -> Self {
        Self {
            materialize_steps: default_materialize_steps(),
            if_no_open_subject: false,
        }
    }
}

/// Map a persistence error to the response the caller deserves. The
/// `job_edges` check trigger rejects an unresolvable declared link
/// with a message that IS the guard's whole value ("job edge
/// ship-a-change.backlog_item references unresolvable Job X") — as a
/// bare 500 it took its own builder two attempts to understand
/// (`8424fb8d`). A caller error gets a 400 carrying the guard's text;
/// everything else stays a 500.
pub(super) fn persist_error_response(e: impl std::fmt::Display) -> Response {
    let msg = e.to_string();
    // A write the packet budget or the event bound refused (backlog
    // 4f8783fb) returns 413. The refusal text names the reviewed recovery dependency
    // alongside the size, the budget and the bound. On 6cd6c935 this answered 500.
    if msg.starts_with(crate::packet_budget::REFUSAL_PREFIX) {
        return (StatusCode::PAYLOAD_TOO_LARGE, msg).into_response();
    }
    if msg.starts_with("immutable metadata refused:")
        || msg.starts_with("recovery hold refused:")
        || msg.starts_with(crate::agent_runs::evidence_only::LINK_REFUSAL_PREFIX)
    {
        (StatusCode::CONFLICT, msg).into_response()
    } else if msg.contains("job edge") && msg.contains("unresolvable") {
        (StatusCode::BAD_REQUEST, edge_guidance(msg)).into_response()
    } else {
        (StatusCode::INTERNAL_SERVER_ERROR, msg).into_response()
    }
}

/// A landed write's answer, carrying the packet budget's warning when
/// the state event it staged is past half the event bound (backlog
/// 4f8783fb): `event` is that state event, rebuilt from the row the
/// write returned, so it measures what the outbox measured.
pub(super) fn with_size_warning(
    mut response: Response,
    event: &boss_core::event::Event,
) -> Response {
    if let Some(warning) = crate::packet_budget::warning(event)
        && let Ok(text) = serde_json::to_string(&warning)
        && let Ok(value) = axum::http::HeaderValue::from_str(&text)
    {
        response
            .headers_mut()
            .insert(crate::packet_budget::WARNING_HEADER, value);
    }
    response
}

/// A rejected edge tells the author WHAT was refused; this adds what
/// to do instead.
///
/// `backlog_item` is the declared, ref-checked link from a change to
/// the feedback packet it answers, and the dispatcher's
/// `complete-feedback-branch-on-car-merged` rule follows it to close
/// that packet when the change merges. So it is worth preferring, and
/// worth refusing when it does not resolve — a link to nothing closes
/// nothing.
///
/// But not every motivating item IS a Job on this instance. Some
/// predate the packet model, some arrived as a sentence in chat. The
/// free-text field `backlog_text` carries those: it is not a declared
/// edge, so nothing ref-checks it and nothing follows it. Without
/// this sentence an author who hit the guard had two moves and no way
/// to tell which was intended — the observed response was to drop the
/// reference entirely, which is how sixteen packets ended up
/// unlinked.
fn edge_guidance(msg: String) -> String {
    if msg.contains(crate::car::BACKLOG_ITEM) {
        format!(
            "{msg} — `backlog_item` is a declared job edge and must name a Job on this \
             instance (it is what closes that packet when this change merges). For a \
             legacy or free-text referent, put it in `backlog_text` instead, which is \
             prose and is not ref-checked."
        )
    } else {
        msg
    }
}

/// The envelope fields `POST /api/jobs` requires on the wire, with a
/// hint per field a filer can act on. Serde's derive reports the FIRST
/// missing field and stops, so filing a packet was a guessing loop —
/// measured at three rejected rounds for one packet, twice in one
/// session (f5dd5167). One 422 now names every missing field at once.
///
/// This list is NOT a second contract to keep in sync by diligence:
/// `required_wire_fields_are_derived_from_the_job_struct` below
/// re-derives the required set from `Job` itself on every test run and
/// fails if this list drifts. (`opened_on` is required by the struct
/// but injected by the handler, which the test accounts for.)
const REQUIRED_WIRE_FIELDS: &[(&str, &str)] = &[
    ("kind", "the workflow kind this packet is admitted under"),
    (
        "subject",
        r#"what the packet is about: {"id": ..., "subject_kind": ...}"#,
    ),
    ("title", "one line; every lens leads with it"),
    (
        "owner_id",
        "who answers for this packet, e.g. `agent` or an employee id",
    ),
    ("status", "`open` on filing"),
    ("priority", "`standard` unless it genuinely is not"),
    (
        "opened_on",
        "omit it — the server stamps the authoritative clock",
    ),
    ("tags", "`[]` is fine, but the key must be present"),
    ("metadata", "`{}` is fine, but the key must be present"),
];

/// Every required envelope key absent from the body, each with its
/// hint — the whole answer in one 422 instead of one field per round.
fn envelope_problems(raw: &serde_json::Value) -> Vec<String> {
    REQUIRED_WIRE_FIELDS
        .iter()
        // The handler injects `opened_on` before deserializing, so its
        // absence is never a problem — the hint exists for the case a
        // caller sends an explicit null and reads this list.
        .filter(|(f, _)| *f != "opened_on")
        .filter(|(f, _)| raw.get(f).is_none_or(serde_json::Value::is_null))
        .map(|(f, why)| format!("missing `{f}` ({why})"))
        .collect()
}

/// A body's `priority` said in a word of the old enum: 422, naming the
/// band and the number to send (design 67f17da0 D4, backlog 9ca42fe5).
/// Asked of the raw body, because the `Job` type still reads the words
/// for a replay of the log.
fn old_priority_word(sent: Option<&serde_json::Value>) -> Option<Response> {
    let why = boss_core::priority::refuse_old_word(sent?).err()?;
    Some((StatusCode::UNPROCESSABLE_ENTITY, why.to_string()).into_response())
}

/// One 422 body carrying everything wrong with the envelope: every
/// missing field, plus serde's own message when it complains about
/// something the missing-field scan cannot see (a type mismatch).
fn job_body_rejection(raw: &serde_json::Value, serde_err: &str) -> String {
    let mut problems = envelope_problems(raw);
    let already_named = serde_err.starts_with("missing field")
        && problems.iter().any(|p| {
            serde_err
                .strip_prefix("missing field `")
                .and_then(|r| r.split('`').next())
                .is_some_and(|f| p.contains(&format!("`{f}`")))
        });
    if !already_named {
        problems.push(serde_err.to_string());
    }
    format!(
        "invalid job body: {} problem(s): {}",
        problems.len(),
        problems.join("; ")
    )
}

/// The answer to a create whose id already names a packet: 200 and the
/// id when the body describes that packet, 409 naming the fields that
/// differ when it does not (558396ff). Given in two places — before
/// anything is materialized, and after the adapter reports that
/// another admission under the id won the race (backlog 9d2af748) —
/// so a caller cannot tell which of the two it met.
fn answer_the_packet_that_exists(existing: &Job, differing: Vec<&'static str>) -> Response {
    if differing.is_empty() {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "id": existing.id.to_string(),
                "already_admitted": true,
            })),
        )
            .into_response()
    } else {
        (
            StatusCode::CONFLICT,
            // The field NAMES only: what that packet holds is a
            // read, and a read has its own policy; a create names
            // nothing of another packet but where it collides.
            Json(serde_json::json!({
                "error": "this id already names a packet that differs from this body",
                "id": existing.id.to_string(),
                "differing_fields": differing,
            })),
        )
            .into_response()
    }
}

/// The refusal a caller gets in place of the already-admitted answer when
/// the id names a packet of a kind it may not open (design 222fc982).
/// Admission asked about the kind the caller SENT; the packet that exists
/// may be another, and naming the fields a body differs from it in is a
/// read of a packet this caller could never have opened. Checked only
/// when the kinds differ — the same kind was just asked. It says nothing
/// of that packet, not even its kind; that the id is taken is all a 403
/// here can say, and a 201 would say the opposite, so no answer hides it.
/// `None` when the caller may be answered.
async fn refuse_a_packet_it_may_not_open<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    sent_kind: &str,
    existing: &Job,
) -> Option<Response> {
    if existing.kind == sent_kind {
        return None;
    }
    match crate::open_authority::may_open(state.policy.as_ref(), user, Some(&existing.kind)).await {
        Ok(Decision::Allow { .. }) => None,
        Ok(Decision::Deny { .. }) => Some(
            (
                StatusCode::FORBIDDEN,
                "this id names a packet this caller may not open",
            )
                .into_response(),
        ),
        Err(e) => Some(e.into_response()),
    }
}

/// AN EXPERIMENT ON AN UNPUBLISHED VERSION TAKES PUBLISH (backlog
/// ce8b7d66). An open `protocol-experiment` packet's split pins every
/// packet admitted to its kind to an arm's version, and admission reads
/// that version through `get_version`, which serves drafts — the
/// candidate is a draft until a promote publishes it. A draft needs only
/// workflow Create/Update, and opening the packet needed only Create on
/// job, so a Create-only author could make their own draft the live
/// protocol of a kind at split 100 (the review of 5d1c0b7a walked it to
/// packets materialised held by that author as declared executor).
///
/// The call, made on the build — design d8771dec set only WHEN an
/// experiment starts: the experiment stays the sanctioned way a draft
/// meets traffic, and putting such a split in force is the act that
/// makes a version live, so it asks Publish on `workflow`. Asked only
/// of a write that NEWLY puts a split in force
/// ([`crate::experiments::newly_in_force`]) — an admission, a PUT or a
/// metadata PATCH — so annotating a running experiment asks nothing. An
/// arm asks unless its row is the ACTIVE version: a draft, a number no
/// row holds (the next draft would take it, and be admitted to
/// unasked), a row the registry cannot read (fail closed), or a RETIRED
/// row — superseded, and at split 100 a rollback of the kind to it,
/// which is a publish by another name (the review of car 06973644,
/// finding C). `None` when the write may proceed.
async fn refuse_an_unpublished_arm_without_publish<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    before: Option<&Job>,
    after: &Job,
) -> Option<Response> {
    let (kind, split) = crate::experiments::newly_in_force(before, after)?;
    // No registry, no split: admission consults experiments only through it.
    let reg = state.kind_registry.as_ref()?;
    let mut arms = vec![split.control_version, split.candidate_version];
    arms.dedup();
    let mut not_active = Vec::new();
    for version in arms {
        let status = match reg.get_version(&kind, version).await {
            Ok(spec) if spec.status == crate::registry::WorkflowStatus::Active => continue,
            Ok(spec) if spec.status == crate::registry::WorkflowStatus::Retired => {
                "retired".to_string()
            }
            // A rejected candidate lost its experiment and is never
            // published (backlog 50ded63d), so no authority puts a split
            // onto it again: refused for everyone, Publish included.
            Ok(spec) if spec.status == crate::registry::WorkflowStatus::Rejected => {
                return Some(
                    (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({
                            "error": "an experiment cannot admit packets to a rejected \
                                      version: it lost an experiment and is never published",
                            "kind_under_test": kind,
                            "rejected_version": version,
                            "hint": "name a draft or the active version as the arm",
                        })),
                    )
                        .into_response(),
                );
            }
            Ok(_) => "draft".to_string(),
            Err(crate::registry::WorkflowError::NotFound(_)) => "no such version yet".to_string(),
            Err(e) => format!("unreadable: {e}"),
        };
        not_active.push(serde_json::json!({ "version": version, "status": status }));
    }
    if not_active.is_empty() {
        return None;
    }
    match state.policy.ask(user, controls::PUBLISH_WORKFLOW).await {
        Ok(Decision::Allow { .. }) => None,
        Ok(Decision::Deny { reason }) => Some(
            (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "an experiment that admits packets to a version other than \
                              the active one is put in force by whoever may publish one",
                    "kind_under_test": kind,
                    "not_active": not_active,
                    "reason": reason,
                    "hint": "ask a holder of publish on workflow to open it",
                })),
            )
                .into_response(),
        ),
        Err(e) => Some(e.into_response()),
    }
}

const CAR_OPERATOR_STOP_WRITE_REFUSAL: &str = "car-level operator_stop and its lift record are reserved and cannot be written through ordinary job metadata";

pub(super) async fn create_job<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<CreateJobQuery>,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(mut raw): Json<serde_json::Value>,
) -> Response {
    let caller = caller.map(|axum::Extension(c)| c);
    // OPENING A PACKET IS A CREATE ON JOB (backlog f306b249). This
    // door asked the policy nothing until 2026-09-27 — its one check was
    // that the subject exists — so any caller the gateway let write, and
    // any caller at all on a door behind it, could open a packet of any
    // kind. Asked FIRST, before the already-admitted answer below reads
    // the packet an id names: a caller refused Create learns nothing of
    // it, and gets the same 403 whether or not the id exists. An outage
    // answers 503 (`PolicyClientError`'s one rendering), never an Allow.
    //
    // Measured before refusing (every `jobs.job.created` by actor,
    // 2026-09-25T15:26Z..2026-09-27T03:26Z, 4,218 opens, against the
    // live rows, which grant Create on job to platform-admin and
    // break-glass exactly as boss_policy_client::defaults does): every
    // live opener signs platform-admin but the dispatcher's jobs.spawn,
    // which signed role `system` and now signs the dispatcher's one
    // identity (boss_dispatcher::rules::actor). The sim passes on a sim
    // instance through SimBypassPolicyClient, as on every other door.
    //
    // ASKED OF THE KIND (design 222fc982, backlog 6dc75abd). Kind-blind,
    // this took every tenant role's feedback widget, and the only repair
    // a tenant had was Create on every kind, `ops-request` included. So
    // the question is Create on `job:<kind>`, with Create on `job` the
    // all-kinds grant the platform roles already hold
    // (crate::open_authority). The kind is read off the body as SENT,
    // which is what `job.kind` deserializes from below; a body naming no
    // kind can be opened only on the all-kinds grant.
    let sent_kind = raw.get("kind").and_then(serde_json::Value::as_str);
    match crate::open_authority::may_open(state.policy.as_ref(), &user, sent_kind).await {
        Ok(Decision::Allow { .. }) => {}
        Ok(Decision::Deny { reason }) => {
            return (StatusCode::FORBIDDEN, reason).into_response();
        }
        Err(e) => return e.into_response(),
    }

    // A packet is admitted with its protocol's steps or not at all
    // (afbf4f73 — the reasoning is on `CreateJobQuery`). Refused before
    // anything is read or written.
    if !q.materialize_steps {
        return (
            StatusCode::BAD_REQUEST,
            "materialize_steps=false is refused: a packet is admitted with its \
             Workflow's steps or not at all. Its steps are PROTOCOL, fixed at \
             admission from the version the packet pins to; an empty packet whose \
             steps a caller posts afterwards would carry whatever status and \
             sign-offs the caller wrote. Omit the parameter.",
        )
            .into_response();
    }

    if let Some(refusal) = old_priority_word(raw.get("priority")) {
        return refusal;
    }

    // `opened_on` is optional on the wire: dispatcher- and
    // operator-initiated creates omit it and inherit the authoritative
    // (sim-aware) clock; the simulator supplies it explicitly to stamp
    // historical sim-dates. Inject the default before deser since the
    // shared `Job` type requires the field.
    let now = boss_clock_client::now_from(&state.clock).await;
    let opened_by_clock = raw.get("opened_on").is_none_or(|v| v.is_null());
    if opened_by_clock && let Some(obj) = raw.as_object_mut() {
        obj.insert("opened_on".to_string(), serde_json::json!(now.date_naive()));
    }
    let mut job: Job = match serde_json::from_value(raw.clone()) {
        Ok(j) => j,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                job_body_rejection(&raw, &e.to_string()),
            )
                .into_response();
        }
    };
    // Design e35dc601 Q2 gives the car-level stop its own authority.
    // Reserve the key before any boarding reader or stop writer uses it.
    if job.kind == "ship-a-change"
        && crate::car::CAR_OPERATOR_STOP_KEYS
            .iter()
            .any(|key| job.metadata.get(key).is_some())
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            CAR_OPERATOR_STOP_WRITE_REFUSAL,
        )
            .into_response();
    }
    // Classification provenance is written only by the authorized append
    // door, never by a creator's metadata (review 9743e81f, 40f0436c).
    // Refuse even an empty/null key rather than legitimising that writer.
    if job
        .metadata
        .get(crate::execution_inputs::CLASSIFICATIONS_KEY)
        .is_some()
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "a packet is admitted with no input_classifications",
                "hint": "use POST /api/jobs/{id}/input-classifications after admission; that door checks classification authority and records its event",
            })),
        ).into_response();
    }

    // Nor with a flag (design 59728673 car 1): a flag records who raised
    // it, and its one writer is the flag door, which stamps that.
    if job.metadata.get(crate::flags::FLAGS_KEY).is_some() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": crate::flags::CREATE_REFUSAL })),
        )
            .into_response();
    }
    // Nor with duplicates folded into it: their one writer is a station
    // frame's return (631e65d8).
    if job
        .metadata
        .get(crate::duplicate_fold::FOLDED_KEY)
        .is_some()
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": crate::duplicate_fold::CREATE_REFUSAL })),
        )
            .into_response();
    }
    // Nor with a person's decision (car 3, D6): its one writer is the
    // answer door, which a person signs as themselves.
    if job
        .metadata
        .as_object()
        .is_some_and(|md| md.keys().any(|k| crate::flags::is_decision_key(k)))
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": crate::flags::DECISION_PATCH_REFUSAL })),
        )
            .into_response();
    }

    // NOR IS A RUN BORN HANDED TO THE GATE (backlog a99dd722). The cap
    // stops counting a run that carries the record, and a create has no
    // gate to verify it against; its one writer is the merge door.
    if job.metadata.get(crate::gate_handoff::KEY).is_some() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "a packet is admitted with no handed_to_gate",
                "hint": crate::gate_handoff::WRITE_REFUSAL,
            })),
        )
            .into_response();
    }

    // A PACKET IS ADMITTED UNFINISHED, AND WITH NO OUTCOME (backlog
    // 570e72bd, road 2). This route took `status: closed` and any
    // `metadata.outcome` whole, so a packet could be born closed through
    // a terminal none of its steps ever reached — the admission-time
    // twin of the step roads the gate refuses. A packet ends through
    // its protocol's terminal, or through the job PUT's close, which
    // takes the Close authority; `outcome` is the close's to write
    // (crate::job_outcome), and a catch-all close would otherwise carry
    // an admitted one forward as the record. Refused, not stripped: a
    // caller sending either is trying to record something that did not
    // happen. Measured before refusing: no in-tree caller admits a
    // packet in either shape (the sim opens its packets `open`).
    let born_finished = matches!(job.status, JobStatus::Closed | JobStatus::Cancelled);
    let born_with_outcome = job
        .metadata
        .get(crate::job_outcome::OUTCOME_KEY)
        .is_some_and(|v| !v.is_null());
    if born_finished || born_with_outcome {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": if born_finished {
                    "a packet is admitted open or draft, never finished"
                } else {
                    "a packet is admitted with no outcome"
                },
                "status": job.status,
                "outcome": job.metadata.get(crate::job_outcome::OUTCOME_KEY),
                "hint": crate::job_outcome::ADMISSION_HINT,
            })),
        )
            .into_response();
    }

    // A FENCED ADMISSION ADMITS AN OPEN PACKET (backlog 66304b06). The
    // fence asks whether an OPEN packet already names the subject; a
    // draft does not occupy (the live guard counts open only), so a
    // caller asking the fence for a draft would be told it was guarded
    // while nothing was. Refused before anything is read or written.
    if q.if_no_open_subject && job.status != JobStatus::Open {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "if_no_open_subject admits an open packet only",
                "status": job.status,
                "hint": "file it open, or drop if_no_open_subject: a draft does not occupy its subject",
            })),
        )
            .into_response();
    }

    // WHO FILED IT is the actor that signed this create (backlog
    // 958edca6). The owner below is resolved to a responsible human
    // (Q7), so without this stamp the packet credited that human with
    // an agent's or a rule's filing; the filer lived only on the create
    // event. One actor names both — the event is stamped with this same
    // value further down — and a body claiming a different filer is
    // refused here, before anything is read or written. Stamped only
    // after the already-admitted check, so a re-send is compared on the
    // keys it SENT (558396ff).
    let admitting_actor = user.ambient_actor();
    let actor = admitting_actor
        .clone()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    if let Err(refusal) = crate::opened_by::check(&job.metadata, &actor, &user.id) {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(refusal.body())).into_response();
    }

    // NOR IS A PACKET BORN PAID (backlog 82946cd9). The two job doors
    // judge an owed proof's payment against the stored row, and a create
    // has none — so a body carrying `proof_owed = "paid"` and an
    // `owed_proof` was a payment the job GET would hand beside the
    // proven step as the runner's. Judged against an empty row by the
    // same rule: marking a debt stays open to anyone.
    if let Some(why) = crate::car::payment_refusal(caller.as_ref()) {
        let moved = crate::car::payment_moves(&serde_json::Value::Null, &job.metadata);
        if !moved.is_empty() {
            return forged_payment_refusal(&job.id, &user.id, caller.as_ref(), &moved, &why);
        }
    }

    // Admission decides the partition ONCE, here, and it never moves
    // again (03-jobs.sql: the epoch trim leans on a Job's rows all
    // sharing one fate). Two admissible sources, OR-ed: an explicit
    // `partition` / `simulated: true` on the body (demo seeding,
    // tests), or the request arriving on a sim chain (`x-sim-origin`
    // — how every sim-engine create presents). The OR means a sim
    // chain can never mint real work, even with a body that claims
    // otherwise. Decided BEFORE the already-admitted answer below, so a
    // re-sent body is compared under the partition it would be
    // admitted under (558396ff).
    //
    // NOTHING ADMITS A SHADOW PACKET YET. Shadow admission mirrors a
    // real packet's trigger into a candidate protocol (network-experiments
    // Tier 3, packet 574c2adf, in docs/architecture-decisions.md; car 3 of
    // packet 508cc38c); it is
    // not a body flag, and a body that claims it is refused so the
    // shadow lane cannot be populated before its side-effect skip
    // (car 2) exists. The sim never participates (Q5), so a sim chain
    // carrying the claim is refused the same way.
    if job.partition == Partition::Shadow {
        return (
            StatusCode::BAD_REQUEST,
            "partition=shadow is not admitted here: shadow packets are minted by the \
             experiment lane (Tier 3 of the experiments decision in \
             docs/architecture-decisions.md), not by a body value",
        )
            .into_response();
    }
    if boss_core::sim_origin::is_in_sim_chain() {
        job.partition = Partition::Simulated;
    }

    // AN ID THAT ALREADY NAMES A PACKET IS ADMITTED ONCE (backlog
    // 558396ff). A caller that derives the id from what it is reacting
    // to — `jobs.spawn` keys a delegate-subjob's child on the parent
    // step, so a redelivered `step.ready` re-sends the same id — must be
    // able to send it twice and get one packet. The adapters' `ON
    // CONFLICT (id) DO NOTHING` guards the job row only; the steps below
    // are materialized with fresh ids every time, so a second admission
    // hung a second copy of every step on the existing packet and
    // recorded a `step.ready` for each. Checked before anything is
    // materialized or written: the same packet is answered (200, not
    // 201 — nothing was created); a body that differs from it in any
    // field the caller sent is refused, naming the fields, rather than
    // answered as though the packet that exists were the one it
    // described (the round-2 review of car 983696b5 found kind and
    // subject compared, and nothing else).
    //
    // The body as SENT is kept for the second place this answer is
    // given — after the adapter, when this check was passed by two
    // admissions at once (backlog 9d2af748) — because everything below
    // stamps server-owned values onto `job` that a comparison must not
    // read as the caller's.
    let as_sent = job.clone();
    match state.jobs.get_job(&job.id).await {
        Ok(Some(existing)) => {
            if let Some(refusal) =
                refuse_a_packet_it_may_not_open(&state, &user, &job.kind, &existing).await
            {
                return refusal;
            }
            let owner_kept_as_sent =
                crate::owner_resolution::kept_as_sent(state.roster.as_deref(), &job.owner_id).await;
            let differing =
                admission_differences(&job, !opened_by_clock, owner_kept_as_sent, &existing);
            return answer_the_packet_that_exists(&existing, differing);
        }
        Ok(None) => {}
        Err(e) => return persist_error_response(e),
    }

    // NOR IS A BACKLOG ITEM FILED ABOUT A SUPERSEDED AREA (backlog
    // f4b0ad41 rule 1, design 25511015 Q4): an area a reconstruction
    // step retires takes no NEW item, and the refusal names the step.
    // The list is infra/platform/superseded-areas.toml; the rule is in
    // crate::superseded_area. After the already-admitted answer above,
    // so a re-send of a packet admitted before an area was listed is
    // still answered as the packet that exists; judged here, not in the
    // CLI, so every filer meets it from one place.
    if let Some(body) = crate::superseded_area::refusal(&job.kind, &job.metadata) {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
    }
    // A replay of an older filing meets the already-admitted answer
    // above. New values use their tag kind's declared authority.
    if job.kind == "backlog-item" {
        // Read here rather than taken from the router's extension: the
        // ops-request doors call this handler directly, without one.
        let registry = match tag_kinds::Registry::read() {
            Ok(registry) => registry,
            Err(error) => return tag_registry_error(&error),
        };
        if let Some(refusal) = registry.refusal(&job) {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(refusal)).into_response();
        }
    }

    // An experiment opened onto a version never published is a publish
    // (backlog ce8b7d66; the reasoning is on the helper).
    if let Some(refusal) =
        refuse_an_unpublished_arm_without_publish(&state, &user, None, &job).await
    {
        return refusal;
    }

    // THE ADMISSION INSTANT, server-owned (backlog 6c2eba00, design
    // f2cdff23). HTTP stamps it before building the birth event; direct
    // audited repository admission normalizes the same pair (7d1f0662).
    // The adapters keep the column out of every UPDATE, so a later PUT
    // cannot move when the packet arrived. A body-supplied value is
    // overwritten — the same ownership `workflow_version` and the
    // experiment arm take a few lines down.
    //
    // Unconditional, unlike the metadata stamp below, because the two
    // answer different questions: `metadata.opened_at` is the precise
    // instant behind a CLOCK-OWNED `opened_on`, and is deliberately
    // skipped when the caller backdates the date; this field is when
    // the packet was ADMITTED, which is now whatever date the body
    // names. That is also what the rebuilder recovers from the create
    // event, so live and replay read the same instant.
    job.opened_at = Some(now);

    // The precise instant behind the defaulted date. `opened_on` has
    // one-day resolution by construction; the metadata stamp is what
    // lets the terminal report measure a same-day close in hours
    // (`cycle_days_sample`, port.rs — paired with `closed_at` from the
    // close hooks). Only written when the clock owns the date: an
    // explicit (backdated, sim-historical) `opened_on` names a
    // different instant than `now`, and a stamp that disagreed with
    // the date beside it would override that date in the cycle-time
    // preference. Merges into the caller's metadata; an existing
    // `opened_at` key wins.
    if opened_by_clock {
        if let serde_json::Value::Object(map) = &mut job.metadata {
            map.entry("opened_at")
                .or_insert_with(|| serde_json::json!(now.to_rfc3339()));
        } else if job.metadata.is_null() {
            job.metadata = serde_json::json!({ "opened_at": now.to_rfc3339() });
        }
    }
    // Before the JOB_CREATED event is built from `job`, so the rebuilder
    // replays the filer from the log (checked above).
    crate::opened_by::stamp(&mut job.metadata, &actor);

    // Validate the kind against the Workflow registry. When no registry
    // is plumbed (older tests) we accept any kind string. We capture
    // the active spec here so the step-materialization pass below
    // doesn't need a second registry lookup.
    let mut kind_spec = if let Some(ref reg) = state.kind_registry {
        match reg.get_active(&job.kind).await {
            Ok(spec) => Some(spec),
            Err(crate::registry::WorkflowError::NotFound(_)) => {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("unknown or inactive job kind: {}", job.kind),
                )
                    .into_response();
            }
            Err(e) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
            }
        }
    } else {
        None
    };

    // Split admission — Tier 2 of the experiments program
    // (network-experiments Q1+Q3, packet 574c2adf, in
    // docs/architecture-decisions.md; packet 6ea5a12a). An
    // OPEN `protocol-experiment` packet whose metadata declares a
    // split over this kind governs its admission: the new packet's
    // own id hash-splits it into an arm, the arm's version becomes
    // the spec the packet pins to AND materializes steps from, and
    // the `experiment_arm` / `experiment_id` stamps land in job
    // metadata BEFORE the JOB_CREATED event below is built — so the
    // rebuilder replays the recorded choice, never the coin, and the
    // terminal report's arm dimension reads cohorts off the log.
    //
    // Fail-safe is the contract: no governing experiment, a malformed
    // declaration, an unreadable experiment list, or an arm version
    // the registry cannot produce (someone discarded the candidate
    // draft mid-window) all leave admission exactly as it stood —
    // active version, no stamp. An experiment must never break the
    // kind it measures.
    // (Gating on the registry alone is enough: when it is plumbed,
    // `kind_spec` is Some or the handler already returned above.)
    if let Some(reg) = state.kind_registry.as_ref() {
        let experiments_filter = crate::port::JobFilter {
            kind: Some(crate::experiments::EXPERIMENT_KIND.to_string()),
            status: Some(JobStatus::Open),
            ..Default::default()
        };
        match state.jobs.list_jobs(&experiments_filter, 200, 0).await {
            Ok((experiments, _)) => {
                if let Some(split) =
                    crate::experiments::governing_experiment(&experiments, &job.kind)
                {
                    let arm = crate::experiments::arm_for(&job.id, split.split);
                    let version = split.version_for(arm);
                    // The candidate is usually a DRAFT (it stays draft
                    // history if the experiment retires), so this is
                    // get_version, not get_active — the experiment is
                    // exactly the sanctioned way a draft meets traffic.
                    match reg.get_version(&job.kind, version).await {
                        // A rejected candidate lost and admits nothing
                        // more (backlog 50ded63d): the same fail-safe as
                        // a version the registry cannot produce.
                        Ok(arm_spec)
                            if arm_spec.status == crate::registry::WorkflowStatus::Rejected =>
                        {
                            tracing::warn!(
                                kind = %job.kind,
                                experiment = %split.experiment_id,
                                arm,
                                version,
                                "experiment names a rejected version; admitting under the \
                                 active version, unstamped",
                            )
                        }
                        Ok(arm_spec) => {
                            if let serde_json::Value::Object(map) = &mut job.metadata {
                                // Server-assigned, like the version pin
                                // below: a client-supplied arm is a
                                // forged cohort and is overwritten.
                                map.insert(
                                    crate::experiments::ARM_KEY.to_string(),
                                    serde_json::json!(arm),
                                );
                                map.insert(
                                    crate::experiments::EXPERIMENT_ID_KEY.to_string(),
                                    serde_json::json!(split.experiment_id.to_string()),
                                );
                            }
                            kind_spec = Some(arm_spec);
                        }
                        Err(e) => tracing::warn!(
                            kind = %job.kind,
                            experiment = %split.experiment_id,
                            arm,
                            version,
                            error = %e,
                            "experiment names a version the registry cannot produce; \
                             admitting under the active version, unstamped",
                        ),
                    }
                }
            }
            Err(e) => tracing::warn!(
                kind = %job.kind,
                error = %e,
                "cannot consult open experiments; admitting under the active version",
            ),
        }
    }

    // Pin the Job to the kind's active version — the version it opens
    // under. Per docs/architecture-decisions.md §Jobs, Workflows, Steps:
    // in-flight Jobs pin to the version they opened under, and creation
    // is blocked against draft/retired kinds (enforced by get_active
    // above, which 400s on an inactive kind). Server-assigned —
    // overrides any value a client put on the wire. Under a governing
    // experiment `kind_spec` is the ARM's spec by this point, so the
    // pin is the arm's version — cohort membership fixed at admission,
    // per the packet model.
    if let Some(ref spec) = kind_spec {
        job.workflow_version = spec.version;
    }

    // Q7: every Job names a responsible HUMAN owner. Automation-shaped
    // owners (system-sim, automation:*, rule:*) resolve server-side to
    // the kind's owner_role holder (registry metadata), falling back
    // to the first role-bearing step's authority_role; a human-shaped
    // owner is kept. Unresolvable → reject: a Job nobody owns is the
    // modeling error this gate ends. Steps stay automation-ownable.
    if let Some(ref roster) = state.roster {
        let owner_role = kind_spec
            .as_ref()
            .and_then(|s| s.metadata.get("owner_role"))
            .and_then(|v| v.as_str());
        // Through `selectors()`: a role declared as `audience` is the
        // same fallback a legacy `authority_role` is (f5ebd2e1 car 1).
        let step_fallback = kind_spec
            .as_ref()
            .and_then(|s| s.steps.iter().find_map(|st| st.selectors().authority_role));
        match crate::owner_resolution::resolve_owner(
            roster.as_ref(),
            &job.owner_id,
            &job.id.to_string(),
            owner_role,
            step_fallback.as_deref(),
        )
        .await
        {
            Ok(owner) => job.owner_id = owner,
            Err(e) => {
                return (StatusCode::BAD_REQUEST, e).into_response();
            }
        }
    }

    // When `subject = Subject::Custom`, validate `custom_kind` against
    // the SubjectKind registry. Closed-variant subjects (System,
    // Account, Vendor, …) are intrinsically valid and bypass the check.
    if let Err(resp) = validate_custom_subject(&state, &job.subject).await {
        return resp;
    }

    // When the existence checker is plumbed, ask the upstream service
    // whether the Subject id exists. NotFound → 400; Unavailable →
    // fail CLOSED (503). The abort-by-default posture (subject-model
    // design Q2, resolved 2026-07-15): a Job about an unverifiable
    // subject is exactly the phantom class the gate exists to stop,
    // and with the PgSubjectExistence adapter "unavailable" means the
    // same Postgres this handler is about to write to — nothing
    // downstream would succeed anyway.
    if let Some(check) = &state.subject_existence {
        match check.check(&job.subject).await {
            Ok(()) => {}
            Err(crate::subject_existence::SubjectExistenceError::NotFound(id)) => {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("subject does not exist: {id}"),
                )
                    .into_response();
            }
            Err(crate::subject_existence::SubjectExistenceError::Unavailable(msg)) => {
                tracing::warn!(
                    %msg,
                    workflow = %job.kind,
                    "subject existence check unavailable; failing closed"
                );
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "subject existence check unavailable — retry",
                )
                    .into_response();
            }
        }
    }

    if let Some(spec) = kind_spec.as_ref()
        && let Err(why) = crate::metadata_immutability::validate_protocol(
            &spec.metadata_schema,
            &serde_json::json!({}),
            &job.metadata,
            None,
        )
    {
        return (StatusCode::CONFLICT, why).into_response();
    }
    let job_id = job.id;

    // Materialize the Workflow's steps BEFORE anything persists. Job
    // kinds with no steps (`ad-hoc`, where the user defines work as
    // they go) materialize into zero steps. There is no opt-out: the
    // handler's first act refuses `?materialize_steps=false`.
    //
    // Materialization is pure, so running it ahead of the job insert
    // costs nothing — and it is what lets the filer-field gate below
    // refuse a packet while NOTHING has been written yet: a refused
    // admission leaves no half-created Job behind (conservation).
    let materialized_steps: Option<Vec<Step>> = kind_spec.as_ref().map(|spec| {
        // Live-API path stamps `{day}` tokens against the
        // clock-api's current day so payroll / period-end
        // metadata derives from the system clock (sim or wall
        // depending on the deploy's clock mode), matching what
        // the sim engine does with its own day cursor.
        let steps = crate::registry::materialize_steps_at(
            spec,
            &job.subject,
            job_id,
            &job.metadata,
            boss_core::job::StepId::new,
            Some(now.date_naive()),
            // Resolve trigger provenance at materialization: the firing
            // trigger (named by `metadata.trigger_name`) is born
            // `Completed`, its alternatives `Skipped`. Every production
            // Job — dispatcher-spawned, sim, operator — flows through
            // here, so this is the single point that makes triggers
            // honest.
            Some(state.step_registry.as_ref()),
        );
        // One clock read dates the completion (4d088a7e). Its actor is
        // the identified signer of this admission (1dd54d17). The
        // event fallback can name the service without proving who
        // completed the trigger.
        crate::registry::stamp_born_completions(
            steps,
            now,
            admitting_actor.as_ref(),
            state.step_registry.as_ref(),
        )
    });

    // Filer fields validate at ADMISSION — the flip side of
    // required-at-done. A field the Workflow declares
    // `filled_by = "filer"` (registry data, §9 — never a kind match
    // here) is one the work is not doable without; deferring its
    // absence to completion detonates the refusal on the executor
    // mid-work, the party least able to fix it (packet 27de796e: a
    // reviewer hit that 400 twice on one hand-filed design doc). The
    // fields stay required-at-done as well; admission just catches
    // them first, against the party who can supply them.
    if let Some(ref steps) = materialized_steps {
        let missing = crate::registry::missing_filer_fields(steps);
        if !missing.is_empty() {
            let problems: Vec<String> = missing
                .iter()
                .map(|(step, field)| {
                    format!(
                        "filer field '{field}' missing on step '{step}' — \
                         supplied at filing, not by the executor"
                    )
                })
                .collect();
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "cannot admit this `{}` job: {} problem(s): {}",
                    job.kind,
                    problems.len(),
                    problems.join("; ")
                ),
            )
                .into_response();
        }
    }

    // A step put to whoever a packet field names (an `individual`
    // audience bound to `{metadata.<field>}`) is admitted only when the
    // field names a registered person or agent who is not the filer
    // (backlog 65396fb4: an approval was born asking no one). Registry
    // data decides which steps are bound — never a kind match here.
    if let Some(spec) = kind_spec.as_ref() {
        let mut filers = vec![actor.to_string(), user.id.clone()];
        if let Some(requester) = job.metadata.get("requester").and_then(|v| v.as_str()) {
            filers.push(requester.trim().to_string());
        }
        if let Err(refusal) = crate::bound_audience::judge(
            spec,
            &job.metadata,
            &filers,
            state.roster.as_deref(),
            state.agents.as_deref(),
        )
        .await
        {
            return (refusal.status, refusal.message).into_response();
        }
    }

    // No step is born holding a value its kind refuses (backlog e9e1bdcb):
    // a protocol may copy the packet's metadata onto a step. Refused with
    // nothing written, like the filer fields above.
    if let Some(refusal) = super::steps::refuse_values(
        materialized_steps
            .iter()
            .flatten()
            .flat_map(|step| {
                state
                    .step_registry
                    .refused_values(&step.kind, &step.metadata, |_| true)
            })
            .collect(),
    ) {
        return refusal;
    }

    // A FULL BAND TAKES NO MORE (design fe4a08fc D2, backlog 0e13e3b4):
    // the last check, so a body refused for anything else is told that
    // first. A machine's alarm is let in, and the packet is born with the
    // excess on its priority record.
    let over_bound = match crate::priority::enters(None, &job) {
        Ok(None) => None,
        Ok(Some(limited)) => {
            match super::priority_limit::admit(&state, &user, job.partition, &limited, 1).await {
                Ok(over) => over,
                Err(refusal) => return refusal,
            }
        }
        Err(why) => return super::priority_limit::unreadable(why),
    };
    if let Some(over) = &over_bound {
        match crate::priority::filed_over(
            &job.metadata,
            job.priority,
            &actor.to_string(),
            now,
            over,
        ) {
            Ok(patch) => {
                if let Some(md) = job.metadata.as_object_mut() {
                    md.extend(patch);
                }
            }
            Err(why) => return (StatusCode::UNPROCESSABLE_ENTITY, why).into_response(),
        }
    }

    // OUTBOX (phase 2): JOB_CREATED records on the transactional
    // outbox INSIDE the job-insert transaction — the log and the
    // projection commit or fail together, which subsumes the old
    // log-first two-phase dance (emit, then write, 500 in between).
    // The adapter's ON CONFLICT replay guard gates the event, so a
    // re-emitted Job (deterministic sim runs) records nothing —
    // before, every replay published a duplicate created event. The
    // actor is the one `metadata.opened_by` was stamped with above.
    //
    // Every event about the Job inherits its admission-fixed partition
    // as the `_partition` / `_simulated` markers — the packet, not the
    // transport context of the write, is the source of truth.
    let job_stamp = state
        .publisher
        .stamp_with_actor(actor)
        .await
        .with_partition(job.partition);
    let job_event = job_stamp.event(
        events::JOB_CREATED,
        serde_json::to_value(&job).unwrap_or_default(),
    );
    // The materialized steps (pre-insert, so the filer-field gate
    // could refuse before the Job existed) go in WITH the job: one
    // STEP_CREATED each, on the job's stamp — one actor, one
    // partition, one instant for every row of the graph. The
    // rebuilder at boss-jobs/src/rebuild.rs reconstructs the step
    // rows from exactly these events, so a step without one would
    // make the projection diverge from the log.
    //
    // So each step is stamped with its plugin version FIRST, and its
    // event built from the stamped step (backlog aba364fe). The event
    // used to carry materialisation's 0 while the insert stamped the
    // row, and a step never updated after admission rebuilt at 0.
    let mut steps = materialized_steps.unwrap_or_default();
    for step in &mut steps {
        if let Err(e) = stamp_step_plugin_version(state.jobs.as_ref(), step).await {
            return persist_error_response(e);
        }
    }
    let step_events: Vec<_> = steps
        .iter()
        .map(|step| job_stamp.event(events::STEP_CREATED, events::step_state_payload(step)))
        .collect();

    // ONE TRANSACTION: the job row, every step row and every event
    // commit together, or the request fails and nothing exists.
    //
    // This comment used to say "materialization is ATOMIC from an
    // observer's view", and it was not (backlog f2ba226e). The job
    // committed alone, then each step was written through a separate
    // `add_step_at` — its own transaction — with a failed write only a
    // warn and a 201 answered regardless. On 2026-09-16 02:32Z
    // (pr-train 06e5610f) the database was slow: the job row at
    // :14.87, steps 1–5 by :19.5, the dispatcher already acting on
    // the partial graph at :19.54, steps 6–9 through :44.5 — and step
    // 10, `cancelled`, the terminal, never. The client had timed out,
    // axum dropped this future between steps nine and ten, and no
    // line was logged. The train held the track for ninety minutes
    // with no terminal to cancel it with.
    //
    // A dropped future now drops one open transaction, and the
    // database rolls it back on the connection's return to the pool
    // — the residue class cannot occur. Row-touch columns bind the
    // stamp's wall time: the rebuilder reproduces them from
    // audit_log.timestamp, so live and replay must read the same
    // instant. Business dates (opened_on, `{day}` tokens) keep the
    // authoritative clock's `now`.
    //
    // FENCED when the caller asks or the protocol declares it (backlog
    // 66304b06, `crate::open_subject`): the open-subject question and
    // this whole write happen under one fence, so the clock's filing and
    // an early one cannot both pass a read and both admit. An occupied
    // subject writes nothing and is refused naming what occupies it.
    let fenced = job.status == JobStatus::Open
        && (q.if_no_open_subject
            || kind_spec
                .as_ref()
                .is_some_and(|spec| crate::open_subject::declared(&spec.metadata)));
    let admitted = if fenced {
        match state
            .jobs
            .create_job_if_no_open_subject_at(
                &job,
                &steps,
                job_stamp.timestamp,
                &[job_event],
                &step_events,
            )
            .await
        {
            Ok(Some(admission)) => Ok(admission),
            Ok(None) => return refuse_an_occupied_subject(&state, &job).await,
            Err(e) => Err(e),
        }
    } else {
        state
            .jobs
            .create_job_with_steps_at(
                &job,
                &steps,
                job_stamp.timestamp,
                &[job_event],
                &step_events,
            )
            .await
    };
    match admitted {
        Ok(crate::port::Admission::Admitted) => {}
        // Another admission under this id passed the existence check
        // with this one and reached the adapter first (backlog
        // 9d2af748). Nothing of this request was written, so no
        // `step.ready` is recorded below for steps that do not exist;
        // the packet that won is answered as the check would have
        // answered it, against the body as it was sent.
        Ok(crate::port::Admission::AlreadyAdmitted) => {
            return match state.jobs.get_job(&job.id).await {
                Ok(Some(existing)) => {
                    // Judged exactly as the existence check judges it —
                    // the keep rule for the owner (dc7c91cc) and the
                    // delivery-scoped keys left out (4bdb8150) — so a
                    // re-send is answered the same whichever of the two
                    // places it meets — the kind guard included.
                    if let Some(refusal) =
                        refuse_a_packet_it_may_not_open(&state, &user, &as_sent.kind, &existing)
                            .await
                    {
                        return refusal;
                    }
                    let owner_kept_as_sent = crate::owner_resolution::kept_as_sent(
                        state.roster.as_deref(),
                        &as_sent.owner_id,
                    )
                    .await;
                    let differing = admission_differences(
                        &as_sent,
                        !opened_by_clock,
                        owner_kept_as_sent,
                        &existing,
                    );
                    answer_the_packet_that_exists(&existing, differing)
                }
                Ok(None) => (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "this id was admitted by another request that no read can see",
                        "id": job.id.to_string(),
                    })),
                )
                    .into_response(),
                Err(e) => persist_error_response(e),
            };
        }
        Err(e @ crate::port::JobsError::GateRunAlreadyOpen(packet)) => {
            // The conflict does not grant read access to its occupant.
            // Follow the same scope and per-packet check as the read door
            // before returning a handle the CLI can attach to.
            let read = match job_read_scope(&state, &user).await {
                Ok(scope) => readable_job(&state, &user, &scope, &packet).await,
                Err(refusal) => Err(refusal),
            };
            if let Err(refusal) = read {
                if refusal.status().is_server_error() {
                    return refusal;
                }
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "a gate-run already owns this branch and head; nothing was filed",
                    })),
                )
                    .into_response();
            }
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": e.to_string(),
                    "code": crate::gate_admission::CONFLICT_CODE,
                    "packet": packet.to_string(),
                })),
            )
                .into_response();
        }
        // The version this packet was materialised from was discarded
        // between the read above and the adapter's lock on its row
        // (backlog ce8b7d66, part 4). Nothing was written; a re-send
        // re-reads the kind and admits onto what it serves now.
        Err(e @ crate::port::JobsError::VersionDiscarded { .. }) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": e.to_string(),
                    "kind": job.kind,
                    "workflow_version": job.workflow_version,
                    "hint": "the version was discarded while this packet was admitted; send it again",
                })),
            )
                .into_response();
        }
        Err(e) => return persist_error_response(e),
    }

    if !steps.is_empty() {
        // Second pass, AFTER the commit: the whole graph is durable,
        // so a consumer reacting to a `step.ready` event — the
        // dispatcher's marker auto-complete, a delegate-subjob fork —
        // sees a complete, consistent Job, never a partial one.
        // `materialize_steps_at` ran the open-time readiness pass, so the
        // trigger (and any step whose `ready_when` already holds) is `Ready`
        // here — record `step.ready.<kind>` on the outbox (D7).
        let mut ready_events = Vec::new();
        for step in &steps {
            if step.status == StepStatus::Ready && !step.kind.is_empty() {
                let ready_actor = user
                    .ambient_actor()
                    .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
                ready_events.push(build_step_ready_event(&state, &job, step, &ready_actor).await);
            }
        }
        if !ready_events.is_empty()
            && let Err(e) = state.jobs.record_events(&ready_events).await
        {
            tracing::warn!(job_id = %job_id, error = %e, "failed to record step.ready markers");
        }
        tracing::debug!(
            job_id = %job_id,
            kind = %job.kind,
            step_count = steps.len(),
            "materialized job kind steps",
        );
    }

    // A fenced 201 says so: a caller that asked for the fence verifies
    // this, because an older server ignores the query parameter and
    // would have admitted unfenced (backlog 66304b06).
    let mut answer = if fenced {
        serde_json::json!({ "id": job_id.to_string(), "admission": crate::open_subject::ADMITTED })
    } else {
        serde_json::json!({ "id": job_id.to_string() })
    };
    if let Some(over) = &over_bound {
        answer["over_bound"] = serde_json::json!(over);
    }
    (StatusCode::CREATED, Json(answer)).into_response()
}

/// The 409 a fenced admission answers when an open packet of the same
/// kind already names the subject (backlog 66304b06). Nothing was
/// written. The open packet(s) are read after the fence answered, to
/// NAME what occupies the subject; the refusal itself is the fence's,
/// never this read's — an empty or failed read still refuses.
async fn refuse_an_occupied_subject<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    job: &Job,
) -> Response {
    let filter = crate::port::JobFilter {
        kind: Some(job.kind.clone()),
        status: Some(JobStatus::Open),
        subject_id: Some(job.subject.id.clone()),
        ..Default::default()
    };
    let open = match state.jobs.list_jobs(&filter, 20, 0).await {
        Ok((jobs, _)) => serde_json::json!(
            jobs.iter()
                .filter(|j| j.subject.id == job.subject.id)
                .map(|j| j.id.to_string())
                .collect::<Vec<_>>()
        ),
        Err(e) => serde_json::json!(format!("unread: {e}")),
    };
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": format!(
                "an open {} packet already names subject {}; nothing was admitted",
                job.kind, job.subject.id
            ),
            "code": crate::open_subject::OCCUPIED,
            "kind": job.kind,
            "subject": job.subject.id,
            "open": open,
            "hint": "act on the open packet, or file again once it has closed",
        })),
    )
        .into_response()
}

#[derive(Serialize)]
pub(super) struct JobDetail {
    #[serde(flatten)]
    job: Job,
    /// The band the stored word falls in, beside the unchanged word
    /// (design 67f17da0 D5, car 2a). Computed, never stored: the job's
    /// events carry the `Job` alone, so no derived band enters the log.
    priority_band: super::priority_bands::BandOfWord,
    steps: Vec<StepDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_values: Option<tag_kinds::Values>,
    /// Authored evidence requested on a car detail. This never qualifies
    /// publication or supplies a proof verdict.
    #[serde(skip_serializing_if = "Option::is_none")]
    authored_workflow_scope: Option<serde_json::Value>,
}

/// A step as the packet read hands it out: the row, plus the entries of
/// the job's `corrections` list that target it (design 4105b020).
/// READERS GET IT WITHOUT ASKING — a correction that lives only where
/// the next reader has to think to look is the defect the list exists
/// to retire. Omitted when there are none, so an uncorrected step reads
/// exactly as it always has.
#[derive(Serialize)]
pub(super) struct StepDetail {
    #[serde(flatten)]
    step: Step,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    corrections: Vec<serde_json::Value>,
    /// An owed proof's payment, beside the `proven` step the landing
    /// skipped (backlog 82946cd9, F4; [`crate::car::owed_proof_beside`]),
    /// handed for the same reason a correction is. Omitted when unpaid.
    #[serde(skip_serializing_if = "Option::is_none")]
    owed_proof: Option<serde_json::Value>,
    /// Lets a client recognize a live stamp without implementing the
    /// signing format. Only open steps with stamps need the hash.
    #[serde(skip_serializing_if = "Option::is_none")]
    sign_off_shape: Option<String>,
}

impl StepDetail {
    pub(super) fn new(job: &Job, step: Step) -> Self {
        Self {
            corrections: crate::corrections::for_step(&job.metadata, &step.id.to_string()),
            owed_proof: crate::car::owed_proof_beside(&job.metadata, step.spec_slug.as_deref()),
            sign_off_shape: (!step.sign_offs.is_empty()
                && !matches!(step.status, StepStatus::Completed | StepStatus::Skipped))
            .then(|| step.shape_hash()),
            step,
        }
    }
}

impl JobDetail {
    pub(super) fn new(job: Job, steps: Vec<Step>) -> Self {
        let steps = steps
            .into_iter()
            .map(|step| StepDetail::new(&job, step))
            .collect();
        Self {
            priority_band: super::priority_bands::BandOfWord(job.priority),
            job,
            steps,
            tag_values: None,
            authored_workflow_scope: None,
        }
    }

    fn with_tag_values(mut self, registry: &tag_kinds::Registry) -> Self {
        self.tag_values = registry.values(&self.job);
        self
    }
}

/// An 8..=36-char run of hex and hyphens — the canonical id text minus
/// its tail. Below 8 is too little to resolve safely; anything with a
/// non-hex, non-hyphen character is not an id at all. A full uuid also
/// satisfies this, but the caller tries `parse_job_id` first, so this
/// only ever judges genuine prefixes.
fn is_id_prefix(s: &str) -> bool {
    (8..=36).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

#[derive(Deserialize)]
pub(super) struct JobDetailQuery {
    #[serde(default)]
    include_authored_workflow_scope: bool,
}

/// `GET /api/jobs/{id}` — the packet and every step, for a caller whose
/// read scope reaches it (backlog 046832d3; see `job_read_scope`). The
/// scope is asked BEFORE the id is resolved, so a denied caller learns
/// nothing about the id, not even whether a short one is ambiguous.
/// `?include_authored_workflow_scope=true` resolves a car's authored
/// evidence only if the same scope reaches its gate.
pub(super) async fn get_job<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Extension(tag_kinds): Extension<TagKinds>,
    Path(id): Path<String>,
    Query(query): Query<JobDetailQuery>,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let job = match readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    let job_id = job.id;
    let registry = match tag_kinds.as_ref() {
        Ok(registry) => registry,
        Err(error) => return tag_registry_error(error),
    };
    // A packet whose steps cannot be read is not a packet with no
    // steps: the detail page would draw it empty (f6c97006).
    let steps = match state.jobs.list_steps(&job_id).await {
        Ok(steps) => steps,
        Err(e) => return steps_unreadable(&job_id, &e),
    };
    let authored_scope =
        if query.include_authored_workflow_scope && job.kind == crate::regions::CAR_KIND {
            Some(read_authored_workflow_scope(&state, &user, &scope, &job, &steps).await)
        } else {
            None
        };
    let mut detail = JobDetail::new(job, steps).with_tag_values(registry);
    detail.authored_workflow_scope = authored_scope;
    Json(detail).into_response()
}

async fn read_authored_workflow_scope<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    car: &Job,
    steps: &[Step],
) -> serde_json::Value {
    use crate::{car::parse_receipt, protocol_scope};

    let Some(locator) = car.metadata.get(protocol_scope::SOURCE) else {
        return protocol_scope::unknown("car-source-absent");
    };
    if locator.get("state").and_then(serde_json::Value::as_str) != Some("bound") {
        return protocol_scope::unknown("car-source-unknown");
    }
    let Some(gate_id) = locator
        .get("gate_run")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_job_id)
    else {
        return protocol_scope::unknown("car-source-unreadable");
    };
    let receipt = car
        .metadata
        .get("regate_receipt")
        .filter(|receipt| !receipt.is_null())
        .or_else(|| {
            steps
                .iter()
                .find(|step| {
                    step.spec_slug.as_deref() == Some(crate::car::GATE_SLUG)
                        && step.status == StepStatus::Completed
                })
                .and_then(|step| step.metadata.get("receipt"))
        });
    let Some(car_receipt) = receipt.and_then(parse_receipt) else {
        return protocol_scope::unknown("car-receipt-unreadable");
    };
    let Ok(gate) = readable_job(state, user, scope, &gate_id).await else {
        return protocol_scope::unknown("gate-unreadable");
    };
    let branch = car
        .metadata
        .get("branch")
        .and_then(serde_json::Value::as_str);
    if gate.kind != crate::regions::GATE_RUN_KIND
        || gate.status != JobStatus::Closed
        || branch.is_none_or(str::is_empty)
        || branch
            != gate
                .metadata
                .get("branch")
                .and_then(serde_json::Value::as_str)
    {
        return protocol_scope::unknown("gate-identity-mismatch");
    }
    let Ok(gate_steps) = state.jobs.list_steps(&gate_id).await else {
        return protocol_scope::unknown("gate-steps-unreadable");
    };
    let gate_receipt = gate_steps
        .iter()
        .find(|step| {
            step.spec_slug.as_deref() == Some("record-verdict")
                && step.status == StepStatus::Completed
                && step
                    .metadata
                    .get("verdict")
                    .and_then(serde_json::Value::as_str)
                    == Some("green")
        })
        .and_then(|step| step.metadata.get("receipt"))
        .and_then(parse_receipt);
    let Some(gate_receipt) = gate_receipt else {
        return protocol_scope::unknown("gate-verdict-unreadable");
    };
    protocol_scope::resolve(
        locator,
        &car_receipt,
        &gate_id.to_string(),
        &gate.metadata,
        &gate_receipt,
    )
}

/// Refuse a current executor at the door. Admission independently judges
/// the retained classification, including entries written before a run opens.
async fn require_independent_classifier<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    job: &boss_core::job::JobId,
    actor: &str,
) -> Result<(), Response> {
    const LIMIT: i64 = 256;
    let filter = JobFilter {
        kind: Some(crate::agent_budget::RUN_KIND.into()),
        status: Some(JobStatus::Open),
        metadata_contains: Some(serde_json::json!({"packet":job.to_string()})),
        ..Default::default()
    };
    let (runs, total) = state
        .jobs
        .list_jobs(&filter, LIMIT, 0)
        .await
        .map_err(|error| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("reading open executions failed: {error}"),
            )
                .into_response()
        })?;
    let unreadable = || {
        (
            StatusCode::CONFLICT,
            "the classifier and open executing principals must be established",
        )
            .into_response()
    };
    if runs.len() as u64 != total as u64 {
        return Err(unreadable());
    }
    if runs.is_empty() {
        return Ok(());
    }
    let self_classification = || {
        (
            StatusCode::CONFLICT,
            "the classifier holds an open run on this packet",
        )
            .into_response()
    };
    if runs
        .iter()
        .any(|run| run.metadata["agent"].as_str() == Some(actor))
    {
        return Err(self_classification());
    }
    let agents = state.agents.as_ref().ok_or_else(unreadable)?;
    let rows = agents
        .list()
        .await
        .map_err(|_| unreadable())?
        .into_iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| unreadable())?;
    let principal =
        crate::execution_inputs::classification_principal(&rows, actor).ok_or_else(unreadable)?;
    for run in runs {
        let executing = run.metadata["agent"]
            .as_str()
            .and_then(|agent| crate::execution_inputs::classification_principal(&rows, agent))
            .ok_or_else(unreadable)?;
        if principal == executing {
            return Err(self_classification());
        }
    }
    Ok(())
}

/// `POST /api/jobs/{id}/input-classifications` — classify ONE FROZEN
/// VALUE of a packet as a mandatory or available original for its
/// executors' START (design e72dc7c9, backlog 40f0436c). The ONLY writer
/// of the job's reserved `input_classifications` list; the rules are
/// `crate::execution_inputs`'.
///
/// Body: `{pointer, sha256, class, purpose, reason}`. 201 with `{index,
/// classification}`. Refuses with 422 a missing key, a pointer that names
/// no completed value, an ambiguous one, a value that can never be
/// demoted, a class other than the two originals, and a sha256 the value
/// does not hash to now — the last is what binds the entry to the exact
/// value the operator read. The value itself and every event it produced
/// are untouched.
///
/// Policy: publish on `workflow` — a classification changes what an
/// executor is told it must read, which is protocol authority, and the
/// first implementation reuses it rather than minting a role (Q1) — AND
/// the job metadata merge's gate, `(Update, job)` plus the scope check,
/// because the write lands in the job's metadata.
pub(super) async fn post_input_classification<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    Extension(tag_kinds): Extension<TagKinds>,
    Json(req): Json<crate::execution_inputs::ClassificationRequest>,
) -> Response {
    let job_id = match resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let job = match state.jobs.get_job(&job_id).await {
        Ok(Some(j)) => j,
        Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    match state.policy.ask(&user, controls::PUBLISH_WORKFLOW).await {
        Ok(Decision::Allow { .. }) => {}
        Ok(Decision::Deny { reason }) => {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "classifying what an executor need not read is protocol \
                              authority: it asks publish on workflow",
                    "reason": reason,
                })),
            )
                .into_response();
        }
        Err(e) => return e.into_response(),
    }
    let scope = match state.policy.ask(&user, controls::UPDATE_JOB).await {
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Ok(Decision::Allow { scope }) => scope,
        Err(e) => return e.into_response(),
    };
    if !scope_matches(&user, &scope, &job) {
        return (StatusCode::FORBIDDEN, "job is outside your scope").into_response();
    }
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    if let Err(refusal) = require_independent_classifier(&state, &job_id, &actor.to_string()).await
    {
        return refusal;
    }
    let steps = match state.jobs.list_steps(&job_id).await {
        Ok(steps) => steps,
        Err(e) => return steps_unreadable(&job_id, &e),
    };
    // The packet exactly as its GET hands it out, so the pointer is
    // judged over the same JSON the executor's START is rendered from.
    let registry = match tag_kinds.as_ref() {
        Ok(registry) => registry,
        Err(error) => return tag_registry_error(error),
    };
    let view =
        match serde_json::to_value(JobDetail::new(job.clone(), steps).with_tag_values(registry)) {
            Ok(v) => v,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(job.partition);
    let entry = match crate::execution_inputs::entry_for(
        &view,
        &req,
        &actor.to_string(),
        &stamp.timestamp.to_rfc3339(),
    ) {
        Ok(entry) => entry,
        Err(refusal) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": refusal.message() })),
            )
                .into_response();
        }
    };
    match state
        .jobs
        .append_input_classification_at(&job_id, &entry, &stamp)
        .await
    {
        Ok((_, index)) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "index": index, "classification": entry })),
        )
            .into_response(),
        Err(crate::port::JobsError::NotFound(_)) => {
            (StatusCode::NOT_FOUND, "job not found").into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// A reference whose owning packet is not carried by the referring
/// domain (calendar backlog b6c4d9a1). This is the packet's read scope,
/// not a second authority: denied callers never reach storage, and a
/// hidden step answers exactly as an absent one. No packet body leaks.
pub(super) async fn get_step_reference<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let Some(step_id) = parse_step_id(&id) else {
        return (
            StatusCode::BAD_REQUEST,
            "invalid step id: give the full uuid",
        )
            .into_response();
    };
    if !step_id.to_string().eq_ignore_ascii_case(&id) {
        return (
            StatusCode::BAD_REQUEST,
            "invalid step id: give the full uuid",
        )
            .into_response();
    }
    let step = match state.jobs.get_step(&step_id).await {
        Ok(Some(step)) => step,
        Ok(None) => return packet_not_found(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    };
    match readable_job(&state, &user, &scope, &step.job_id).await {
        Ok(_) => {
            Json(serde_json::json!({ "step_id": step.id, "job_id": step.job_id })).into_response()
        }
        Err(refusal) => refusal,
    }
}

/// The job a `{id}` path segment names, on EVERY door that takes one —
/// reads and job-level writes alike.
///
/// The fast path: a full uuid, the id the whole system stores.
/// Otherwise, resolve the id everyone actually holds — the 8-char
/// prefix printed in journals, arrival reports, `boss orient`, the
/// yard and every verb's own output. Nothing matches → 404 (genuinely
/// absent); more than one → 409 (the caller asked a two-answer
/// question, and guessing is the wrong move on a lookup that precedes
/// a write). True garbage stays 400, and says what would work.
///
/// THE WRITES WERE DELIBERATELY EXCLUDED UNTIL 2026-09-21 (packet
/// cd7b0054), on the reasoning that "a prefix that resolves to the
/// wrong job on a PUT/PATCH is a silently-corrupted packet; a write
/// holds the full id it just read back". Neither half held. The wrong
/// job cannot be resolved — an ambiguous prefix is refused below
/// rather than picked — and the readers do not hold the full id, they
/// hold the eight characters a surface printed. Refused, three writes
/// in one day CONSTRUCTED a thirty-six character id by padding one
/// that had been read, which is the habit "never write a sha you did
/// not read" exists to prevent. The exclusion traded a failure with no
/// route to occur for one that occurred three times.
pub(super) async fn resolve_path_job_id<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    id: &str,
) -> Result<boss_core::job::JobId, Response> {
    if let Some(job_id) = parse_job_id(id) {
        return Ok(job_id);
    }
    let prefix = id.to_ascii_lowercase();
    if !is_id_prefix(&prefix) {
        // NAMES THE SHAPE AND THE ROUTE. "invalid job id" alone is a
        // parse-failure sentence, and it is what sent three writes off
        // to construct an id nobody had read (cd7b0054). A refusal at
        // the moment someone is already stuck owes them the next step.
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid job id: give the full uuid, or 8 or more leading characters of it              (hex and hyphens only) — `boss orient` and every arrival report print those 8",
        )
            .into_response());
    }
    match state.jobs.resolve_job_id_prefix(&prefix).await {
        Ok(matches) => match matches.as_slice() {
            [] => Err((StatusCode::NOT_FOUND, "job not found").into_response()),
            [one] => Ok(*one),
            _ => Err((
                StatusCode::CONFLICT,
                "ambiguous id prefix: more than one job matches",
            )
                .into_response()),
        },
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
    }
}

/// The packet a `{id}` path segment names, for a READ under `scope`:
/// [`resolve_path_job_id`], then [`readable_job`]. One difference from
/// the bare resolver: for a caller whose scope is narrower than every
/// packet, an ambiguous short id answers the SAME 404 an absent one
/// does, because "two packets share this prefix" is a fact about
/// packets the caller may not be able to read (review of 0c0405ac,
/// finding #4). A caller who reads everything is still told 409.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
pub(super) async fn readable_path_job<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    id: &str,
) -> Result<Job, Response> {
    let job_id = match resolve_path_job_id(state, id).await {
        Ok(job_id) => job_id,
        Err(refusal)
            if refusal.status() == StatusCode::CONFLICT
                && !matches!(scope, boss_policy_client::Scope::All) =>
        {
            return Err(packet_not_found());
        }
        Err(refusal) => return Err(refusal),
    };
    readable_job(state, user, scope, &job_id).await
}

#[derive(Debug, serde::Deserialize, Default)]
pub(super) struct JobEventsQuery {
    /// Max rows. Clamped to [1, 1000]; default 200. The NEWEST rows of
    /// the packet's history are kept, answered oldest first.
    pub limit: Option<i64>,
}

/// `GET /api/jobs/{id}/events` — the packet's own slice of the audit
/// log, oldest first (c17871fe).
///
/// The log has always held who flipped every step and when; nothing
/// read it per packet, so on 2026-09-08 an operator session could not
/// tell a human's approval from a rule copying a field, and had to
/// ask. Each row hoists the four things that question needs — `kind`,
/// `actor` (the `_actor` the event was signed with), `at`, `step_id`
/// (null for job-level events) — beside the row's `event_id`,
/// `source`, and its `payload` verbatim, so the hoist is a
/// convenience and not a second instrument.
pub(super) async fn list_job_events<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    Query(q): Query<JobEventsQuery>,
) -> Response {
    // The packet's history is the packet: the same read scope as its
    // detail (backlog 046832d3).
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let job_id = match readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job.id,
        Err(refusal) => return refusal,
    };
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    match state.jobs.events_for_job(&job_id, limit).await {
        Ok(rows) => {
            let job = job_id.to_string();
            let data: Vec<serde_json::Value> = rows
                .into_iter()
                .map(|e| {
                    serde_json::json!({
                        "event_id": e.id,
                        "kind": e.kind,
                        "actor": e.payload.get("_actor").cloned().unwrap_or(serde_json::Value::Null),
                        "at": e.timestamp,
                        "job_id": job,
                        "step_id": e.payload.get("step_id").cloned().unwrap_or(serde_json::Value::Null),
                        "source": e.source,
                        "payload": e.payload,
                    })
                })
                .collect();
            Json(serde_json::json!({ "data": data })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Per-Job SSE stream. Server-side polls the Job + its steps
/// every 2s and pushes a `JobDetail` JSON frame when something
/// observable has changed (job status / priority / closed_on,
/// or any step's status / completed_on / metadata-version
/// signature), so an operator viewing the page sees a step go
/// from in-progress to done the moment the daemon (or another
/// operator) makes the transition.
///
/// Doesn't subscribe to NATS directly — boss-jobs-api carries
/// its own DB pool but isn't a bus subscriber. Server-side
/// polling is the same shape as `/api/jobs/sim-clock/stream`;
/// the dedupe keeps push volume low (most ticks hold steady).
pub(super) async fn job_stream<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Extension(tag_kinds): Extension<TagKinds>,
    Path(id): Path<String>,
) -> Response {
    use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
    use std::convert::Infallible;
    use std::time::Duration;

    // The stream pushes the same JobDetail as the detail read, so it
    // asks the same read scope (backlog 046832d3). A denied caller is
    // refused before a stream opens; a packet outside a granted scope
    // gets the frame an absent packet gets, and a packet that LEAVES
    // scope mid-stream (its owner changed) ends as a vanished one does.
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };

    // Parse upfront; on invalid id the stream emits one `error`
    // frame and exits. Keeping a single stream type lets `Sse::new`
    // accept it (each `stream!` macro produces a unique type, so
    // branched-return variants don't unify).
    let parsed_id = parse_job_id(&id);
    if let Err(error) = tag_kinds.as_ref() {
        return tag_registry_error(error);
    }

    let stream = async_stream::stream! {
        let Ok(registry) = tag_kinds.as_ref() else {
            return;
        };
        let Some(job_id) = parsed_id else {
            yield Ok::<_, Infallible>(
                SseEvent::default().event("error").data("invalid job id"),
            );
            return;
        };
        // Compact change-detection signature: (job_status,
        // priority, closed_on, [(step_id, status, completed_on)]).
        // Cheap to hash, doesn't depend on the metadata blob's
        // exact JSON serialization (per-step `updated_at` would
        // be ideal but isn't always tracked uniformly).
        type JobSig = (
            Option<String>,    // job status as text
            Option<String>,    // priority as text
            Option<String>,    // closed_on as ISO string
            Vec<(boss_core::job::StepId, String, Option<String>)>,
            usize,             // corrections appended (design 4105b020)
            Option<tag_kinds::Values>,
        );
        fn signature(
            job: &boss_core::job::Job,
            steps: &[boss_core::job::Step],
            registry: &tag_kinds::Registry,
        ) -> JobSig {
            let mut step_sig: Vec<_> = steps
                .iter()
                .map(|s| {
                    (
                        s.id,
                        format!("{:?}", s.status),
                        s.completed_on.map(|d| d.to_string()),
                    )
                })
                .collect();
            // StepId wraps a Uuid; sort by its display form so the
            // signature is stable across runs without StepId itself
            // needing an Ord impl.
            step_sig.sort_by_key(|s| s.0.to_string());
            (
                Some(format!("{:?}", job.status)),
                Some(format!("{:?}", job.priority)),
                job.closed_on.map(|d| d.to_string()),
                step_sig,
                // A correction changes no step status, so without this
                // an open page would never be sent the frame carrying it.
                crate::corrections::list(&job.metadata).len(),
                registry.values(job),
            )
        }

        // Push initial snapshot. last_sig is bound from the
        // success branch so the compiler doesn't warn about a
        // dead-write on a `None` initializer that's never read.
        // A steps read that fails is never pushed as a packet with no
        // steps (backlog f6c97006): the first frame is then an `error`
        // naming the packet, like the not-found one below, and a failed
        // read on a later tick pushes an `unavailable` frame and keeps
        // the last true signature, so the page holds what it last knew
        // rather than drawing the packet empty until the next good read.
        // Admitted as the detail read admits (`packet_readable`): inside
        // the scope, or carrying a step that is the caller's own work —
        // which is why the steps are read before the packet is judged.
        let initial = match state.jobs.get_job(&job_id).await {
            Ok(Some(job)) => match state.jobs.list_steps(&job_id).await {
                Ok(steps) => packet_readable_reported(&state, &user, &scope, &job, &steps).then_some((job, steps)),
                Err(e) => {
                    yield Ok::<_, Infallible>(
                        SseEvent::default()
                            .event("error")
                            .data(format!("the steps of packet {job_id} could not be read: {e}")),
                    );
                    return;
                }
            },
            _ => None,
        };
        let mut last_sig: JobSig = if let Some((job, steps)) = initial {
            let sig = signature(&job, &steps, registry);
            let detail = JobDetail::new(job, steps).with_tag_values(registry);
            if let Ok(json) = serde_json::to_string(&detail) {
                yield Ok::<_, Infallible>(SseEvent::default().data(json));
            }
            sig
        } else {
            yield Ok::<_, Infallible>(
                SseEvent::default().event("error").data("job not found"),
            );
            return;
        };

        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(
            tokio::time::MissedTickBehavior::Delay,
        );
        let began = tokio::time::Instant::now();
        while began.elapsed() < super::run_progress::LONGEST {
            tick.tick().await;
            let Ok(Some(job)) = state.jobs.get_job(&job_id).await else {
                // Job vanished mid-stream (cancelled, deleted).
                yield Ok::<_, Infallible>(
                    SseEvent::default().event("gone").data(""),
                );
                break;
            };
            let steps = match state.jobs.list_steps(&job_id).await {
                Ok(steps) => steps,
                Err(e) => {
                    yield Ok::<_, Infallible>(
                        SseEvent::default()
                            .event("unavailable")
                            .data(format!("the steps of packet {job_id} could not be read: {e}")),
                    );
                    continue;
                }
            };
            if !packet_readable_reported(&state, &user, &scope, &job, &steps) {
                // The packet left the caller's read: its owner changed,
                // or the caller's step was completed by someone else or
                // handed on. It ends as a vanished packet does.
                yield Ok::<_, Infallible>(
                    SseEvent::default().event("gone").data(""),
                );
                break;
            }
            let sig = signature(&job, &steps, registry);
            if last_sig != sig {
                let detail = JobDetail::new(job, steps).with_tag_values(registry);
                if let Ok(json) = serde_json::to_string(&detail) {
                    yield Ok::<_, Infallible>(SseEvent::default().data(json));
                }
                last_sig = sig;
            }
        }
    };

    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// The door the job PUT's protocol refusal names (backlog b433bdf3).
const PROTOCOL_FIXED_HINT: &str = "A packet's kind never changes. Its workflow version moves only \
     through `boss job convert <packet> [--to vN]` (POST /api/jobs/{id}/convert), which refuses a \
     move that would strand a step and records the move it makes. Send the stored kind and \
     version back, or omit workflow_version.";

pub(super) async fn update_job<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let caller = caller.map(|axum::Extension(c)| c);
    let job_id = match resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    // Read as a value first so the version refusal below can tell a
    // body that SENT a version from one that omitted it: `Job` defaults
    // an absent `workflow_version` to 1, and an omission is not a move.
    let sent_version = body.get("workflow_version").is_some_and(|v| !v.is_null());
    if let Some(refusal) = old_priority_word(body.get("priority")) {
        return refusal;
    }
    let mut job: Job = match serde_json::from_value(body) {
        Ok(job) => job,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("invalid job body: {e}"),
            )
                .into_response();
        }
    };
    // Ensure path ID matches body ID.
    job.id = job_id;

    let existing = match state.jobs.get_job(&job_id).await {
        Ok(Some(existing)) => existing,
        Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let old_status = existing.status;

    // The partition is IMMUTABLE after admission. Ignore-not-reject,
    // matching how the other server-owned field on this route is
    // treated (the path-authoritative `id` above): the stored value
    // wins over anything on the wire, so a client round-tripping a
    // full Job body never has to strip the field, and a client trying
    // to flip it simply doesn't. The Pg adapter's UPDATE never
    // touches the column; carrying the stored value forward here
    // keeps the JOB_UPDATED event payload (and the in-memory
    // adapter) agreeing with the row.
    job.partition = existing.partition;
    // So is the corrections list, and for the same reason: this route
    // REPLACES metadata, so a body built without the list — or with an
    // edited one — would rewrite an append-only record. The stored list
    // wins (design 4105b020); its one writer is the corrections door.
    crate::corrections::carry_forward(&mut job.metadata, &existing.metadata);
    // And the record of every move between protocol versions (design
    // 7cf202a9 Q3), whose one writer is the re-pin door.
    crate::corrections::carry_forward_key(
        &mut job.metadata,
        &existing.metadata,
        crate::repin::REPINS_KEY,
    );
    // And who filed it, stamped once at admission (backlog 958edca6).
    crate::corrections::carry_forward_key(
        &mut job.metadata,
        &existing.metadata,
        crate::opened_by::OPENED_BY_KEY,
    );
    // And every executor-input classification (design e72dc7c9), whose
    // one writer is the classification door.
    crate::corrections::carry_forward_key(
        &mut job.metadata,
        &existing.metadata,
        crate::execution_inputs::CLASSIFICATIONS_KEY,
    );
    // And the flags a job owes a person, whose one writer is the flag
    // door (design 59728673 car 1).
    crate::corrections::carry_forward_key(
        &mut job.metadata,
        &existing.metadata,
        crate::flags::FLAGS_KEY,
    );
    // And the decisions a person recorded by answering one (car 3): the
    // stored ones survive, and none the body adds is kept.
    crate::flags::keep_stored_decisions(&mut job.metadata, &existing.metadata);
    if existing.kind == crate::agent_budget::RUN_KIND {
        crate::corrections::carry_forward_key(
            &mut job.metadata,
            &existing.metadata,
            crate::execution_inputs::RUN_RECORD_KEY,
        );
    }
    // And the record of every priority move, whose one writer is the
    // priority door (backlog eb26059d). This route still writes the
    // `priority` column itself; only the record is not its to rewrite.
    crate::corrections::carry_forward_key(
        &mut job.metadata,
        &existing.metadata,
        crate::priority::PRIORITY_CHANGES_KEY,
    );
    // And the packets folded into this one, whose one writer is a
    // station frame's return (631e65d8).
    crate::corrections::carry_forward_key(
        &mut job.metadata,
        &existing.metadata,
        crate::duplicate_fold::FOLDED_KEY,
    );
    // And a recorded `profile`, which the claim decides the bill by and
    // the metadata PATCH holds to its first value (backlog e9f84298). A
    // row recording none is left to the body, as a first record.
    if existing
        .metadata
        .get(crate::resources::RUN_PROFILE_KEY)
        .is_some_and(|stored| !stored.is_null())
    {
        crate::corrections::carry_forward_key(
            &mut job.metadata,
            &existing.metadata,
            crate::resources::RUN_PROFILE_KEY,
        );
    }
    // Source links are first records on an agent run (design f6d003f0
    // D3). Fence both keys under the write lock so a whole-row save
    // cannot erase a first record that arrived after this read.
    let source_read = crate::agent_runs::source_keys(&existing.kind)
        .iter()
        .map(|&key| {
            let stored = existing.metadata.get(key);
            if stored.is_some_and(|value| !value.is_null()) {
                crate::corrections::carry_forward_key(&mut job.metadata, &existing.metadata, key);
            }
            (key.to_owned(), stored.cloned().unwrap_or_default())
        })
        .collect::<serde_json::Map<_, _>>();
    // And a run's hand-off to the gate, whose one writer is the merge
    // door that verifies it against the gate's own record (backlog
    // a99dd722): a body that sets it keeps the stored one.
    crate::corrections::carry_forward_key(
        &mut job.metadata,
        &existing.metadata,
        crate::gate_handoff::KEY,
    );
    // The recovery machine writes these together through metadata merge.
    // A whole-row body built before recovery could clear the window with
    // an unrelated edit, before a later completion sees the hold (85940e9c).
    let recovery_read = [
        crate::recovery_hold::RECOVERED_AT,
        crate::recovery_hold::HELD_DAYS,
        crate::recovery_hold::HOLD_ENDED,
    ]
    .map(|key| {
        crate::corrections::carry_forward_key(&mut job.metadata, &existing.metadata, key);
        (
            key.to_owned(),
            existing
                .metadata
                .get(key)
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
    });
    // Preserve the car's stop as read, even when a whole-row body was
    // prepared before the stop changed (design e35dc601 Q2).
    let car_stop_read = crate::car::CAR_OPERATOR_STOP_KEYS
        .into_iter()
        .filter(|_| existing.kind == "ship-a-change")
        .map(|key| {
            crate::corrections::carry_forward_key(&mut job.metadata, &existing.metadata, key);
            (
                key.to_owned(),
                existing.metadata.get(key).cloned().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    // And an owed proof's payment, whose one writer is the credentialed
    // runner (backlog 82946cd9): a body built without it keeps the stored
    // one — omission is not a write — and a body that moves it is judged
    // by the merge door's rule, below with the other refusals.
    for key in [crate::car::OWED_PROOF, crate::car::PROOF_OWED] {
        if let (Some(md), Some(kept)) = (job.metadata.as_object_mut(), existing.metadata.get(key))
            && !md.contains_key(key)
        {
            md.insert(key.into(), kept.clone());
        }
    }

    // Pick the right policy action: ENDING a packet is a Close action
    // (more restricted than Update); everything else is Update. A cancel
    // is an end exactly as a close is — it retires the packet from every
    // queue — and it took only Update until backlog 570e72bd, so a role
    // granted `update` without `close` could end a packet it could not
    // close. Measured for backlog 5186c5e1 (this said "two roles"): the
    // demo tenant's seed (examples/brewery/seeds/policy_rules.toml)
    // grants `update` on job to 25 roles and `close` to 5, so 20 lost
    // the cancel here. The live instance's rows on 2026-09-25 grant
    // `update` on job only to platform-admin and break-glass, and both
    // hold `close`, so none lost it there.
    let ends = |s: JobStatus| matches!(s, JobStatus::Closed | JobStatus::Cancelled);
    let control = if ends(job.status) && !ends(old_status) {
        controls::CLOSE_JOB
    } else {
        controls::UPDATE_JOB
    };

    // Policy check: role allowed to perform this action on Jobs at all?
    let decision = match state.policy.ask(&user, control).await {
        Ok(d) => d,
        Err(e) => {
            return e.into_response();
        }
    };
    let scope = match decision {
        Decision::Deny { reason } => {
            return (StatusCode::FORBIDDEN, reason).into_response();
        }
        Decision::Allow { scope } => scope,
    };

    // Scope check: is THIS specific Job inside the caller's scope?
    if !scope_matches(&user, &scope, &existing) {
        return (StatusCode::FORBIDDEN, "job is outside your scope").into_response();
    }

    // THE PROTOCOL A PACKET RUNS IS FIXED AT ADMISSION (backlog
    // b433bdf3). `kind` and `workflow_version` name the spec every
    // step is paired against — readiness, the terminal that closes it,
    // the fields required at done — so this route used to let a body
    // re-point that pairing: PUT kind to one with no protocol, add a
    // forged step while nothing could judge it, PUT the kind back, and
    // the forged step resolved first. The version moves only through
    // `boss job convert`, which checks the move and records it; the
    // kind never moves. REFUSED, not silently kept like `partition`
    // above: a changed value is a caller trying to do something, and a
    // 204 over a write that did not land is the defect class 09576fab
    // named. A round-trip that sends the stored values back, or omits
    // the version, is not a change.
    let mut reshaped: Vec<&str> = Vec::new();
    if job.kind != existing.kind {
        reshaped.push("kind");
    }
    if sent_version && job.workflow_version != existing.workflow_version {
        reshaped.push("workflow_version");
    }
    if !reshaped.is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "a packet's protocol is fixed at admission",
                "job_id": job_id.to_string(),
                "refused_fields": reshaped,
                "stored": {
                    "kind": existing.kind,
                    "workflow_version": existing.workflow_version,
                },
                "hint": PROTOCOL_FIXED_HINT,
            })),
        )
            .into_response();
    }
    job.workflow_version = existing.workflow_version;

    if let Some(refusal) =
        refuse_immutable_protocol_write(&state, &existing, &job.metadata, None).await
    {
        return refusal;
    }

    // The host a declared writer is judged against (review S2).
    if let Some(refusal) = refuse_host_move(&state, &existing, &job.metadata).await {
        return refusal;
    }

    // An owed proof's payment, by the merge door's rule (backlog 82946cd9).
    // Judged on the row READ, and this route saves a whole row, so the
    // save lands only while the stored payment still reads as judged
    // (backlog 87fe090d): a body built before the runner paid, or before
    // a debt was marked, carried the read row's payment forward and
    // undid or erased the one written in between.
    let mut payment_read = None;
    if let Some(why) = crate::car::payment_refusal(caller.as_ref()) {
        let moved = crate::car::payment_moves(&existing.metadata, &job.metadata);
        if !moved.is_empty() {
            return forged_payment_refusal(&job_id, &user.id, caller.as_ref(), &moved, &why);
        }
        payment_read = Some(crate::car::payment_as_read(&existing.metadata));
    }
    // And the run's hand-off to the gate, as READ (Codex review a4f47f9d
    // on backlog a99dd722). Carrying the stored record forward above
    // judges the row as it was read; a verified hand-off committing after
    // that read was saved over by this whole-row write, and the handed run
    // took its slot again. Judged under the write's lock, a row whose
    // hand-off moved is refused and nothing is written.
    let write_expects = {
        let mut expect = payment_read.unwrap_or_default();
        expect.extend(recovery_read);
        expect.extend(source_read);
        expect.extend(car_stop_read);
        expect.insert(
            crate::gate_handoff::KEY.to_owned(),
            existing
                .metadata
                .get(crate::gate_handoff::KEY)
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        );
        if existing.kind == crate::agent_budget::RUN_KIND {
            let key = crate::execution_inputs::RUN_RECORD_KEY;
            expect.insert(
                key.to_owned(),
                existing.metadata.get(key).cloned().unwrap_or_default(),
            );
        }
        expect
    };

    // A CLOSED PACKET DOES NOT REOPEN, AND ITS OUTCOME IS THE CLOSE'S
    // (backlog 36352452). After a terminal close this route took
    // `{status: open, metadata: {outcome: aborted}}` whole: the packet
    // reopened with its steps still skipped and its record rewritten.
    // Closure says every packet reaches a terminal and stays there;
    // provenance says the outcome is what the close wrote. Both refused,
    // out loud. The write that CLOSES the packet still names its outcome
    // — that is the hand close, the third close site below — and a body
    // that omits the key keeps the stored one, as `corrections` does.
    let was_terminal = matches!(old_status, JobStatus::Closed | JobStatus::Cancelled);
    if was_terminal && matches!(job.status, JobStatus::Open | JobStatus::Draft) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "a closed packet does not reopen",
                "job_id": job_id.to_string(),
                "stored_status": old_status,
                "requested_status": job.status,
                "hint": crate::job_outcome::REOPEN_HINT,
            })),
        )
            .into_response();
    }
    // NOR DOES A DRAFT OF A ONE-OPEN-PER-SUBJECT PROTOCOL PROMOTE HERE
    // (backlog 66304b06). A draft does not occupy its subject, so this
    // whole-row write turning it open would be an admission the fence
    // never saw — a second open packet beside the one the fence keeps.
    // Judged on the version the packet is PINNED to; a registry that
    // cannot answer refuses, because the fence is not assumed absent.
    if old_status == JobStatus::Draft
        && job.status == JobStatus::Open
        && let Some(reg) = state.kind_registry.as_ref()
    {
        let declared = match reg
            .get_version(&existing.kind, existing.workflow_version)
            .await
        {
            Ok(spec) => crate::open_subject::declared(&spec.metadata),
            Err(crate::registry::WorkflowError::NotFound(_)) => false,
            Err(e) => {
                return (StatusCode::SERVICE_UNAVAILABLE, e.to_string()).into_response();
            }
        };
        if declared {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "a draft of a one-open-per-subject protocol does not promote to open",
                    "job_id": job_id.to_string(),
                    "kind": existing.kind,
                    "hint": "file it open through POST /api/jobs, which admits under the open-subject fence",
                })),
            )
                .into_response();
        }
    }
    // NOR DOES ITS END STATE FLIP (backlog 570e72bd). Closed to
    // cancelled needed only Update, and cancelled back to closed
    // re-emitted JOB_CLOSED below — so the pair re-fired every close
    // rule (the spawn rules, clear_waiting, the subjob resolve) for a
    // packet that had closed once. How a packet ended is a record.
    if was_terminal && job.status != old_status {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "a finished packet's end state does not move",
                "job_id": job_id.to_string(),
                "stored_status": old_status,
                "requested_status": job.status,
                "hint": crate::job_outcome::REOPEN_HINT,
            })),
        )
            .into_response();
    }
    // A FINISHED PACKET HOLDS NO SCRATCH (backlog 4f8783fb, 2026-11-24;
    // `crate::scratch`). The write that finishes it here — the hand close
    // or a cancel — purges the area as the step-driven close does, and
    // its state event below carries the purged row. A whole-row write
    // onto a packet already finished that would add or change a scratch
    // key is refused, as the merge door refuses one: it would never be
    // purged.
    let finishes_here =
        !was_terminal && matches!(job.status, JobStatus::Closed | JobStatus::Cancelled);
    if finishes_here && let serde_json::Value::Object(md) = &job.metadata {
        job.metadata = serde_json::Value::Object(crate::scratch::purged(md.clone()).0);
    }
    if was_terminal
        && job.metadata.as_object().is_some_and(|md| {
            md.iter()
                .any(|(k, v)| crate::scratch::is_scratch(k) && existing.metadata.get(k) != Some(v))
        })
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": crate::scratch::FINISHED_REFUSAL,
                "job_id": job_id.to_string(),
                "stored_status": old_status,
            })),
        )
            .into_response();
    }
    // A CANCEL WRITES NO OUTCOME (backlog 570e72bd). An outcome names
    // how the work ended, and a cancel is the record that it did not —
    // so a cancel carrying `merged` stood as a packet that merged. Only
    // the close names one; a cancel is judged like any other PUT.
    let closes_here = !was_terminal && job.status == JobStatus::Closed;
    if closes_here
        && let Err(why) = crate::completion_contract::validate_close(
            state.kind_registry.as_ref(),
            &state.contracts_in_force(),
            state.jobs.as_ref(),
            &job,
            &user,
        )
        .await
    {
        return super::steps::contract_refusal(&job, &why);
    }
    if !closes_here {
        if crate::job_outcome::put_changes_outcome(&existing.metadata, &job.metadata) {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "a packet's outcome is written by its close",
                    "job_id": job_id.to_string(),
                    "refused_keys": [crate::job_outcome::OUTCOME_KEY],
                    "stored_outcome": existing.metadata.get(crate::job_outcome::OUTCOME_KEY),
                    "hint": crate::job_outcome::PUT_REFUSAL_HINT,
                })),
            )
                .into_response();
        }
        crate::corrections::carry_forward_key(
            &mut job.metadata,
            &existing.metadata,
            crate::job_outcome::OUTCOME_KEY,
        );
    }

    // Widening a split, moving an arm, or opening a held experiment onto
    // a version never published is a publish (backlog ce8b7d66).
    if let Some(refusal) =
        refuse_an_unpublished_arm_without_publish(&state, &user, Some(&existing), &job).await
    {
        return refusal;
    }

    // Same opt-in subject validation as create_job. Catches a body that
    // swaps Subject::System(…) for Subject::Custom { custom_kind:
    // "made-up" } on update.
    if let Err(resp) = validate_custom_subject(&state, &job.subject).await {
        return resp;
    }

    // The third close site (the two step-driven hooks are in steps.rs):
    // the same timing stamps, so a Job the operator closes by hand
    // measures a cycle time like every other AND carries the date it
    // closed. The caller's own `closed_at` / `closed_on`, if it sent
    // them, win; what this guarantees is that neither is absent. (A
    // cancel takes the Close authority but was never stamped, and still
    // is not: nothing that reads a cycle time reads a cancel.)
    if control == controls::CLOSE_JOB && job.status == JobStatus::Closed {
        let now = boss_clock_client::now_from(&state.clock).await;
        stamp_close_instant(&mut job, &now);
    }

    // A retry can read a finished packet whose prior close committed,
    // but whose step read or cleanup did not (ec304ffe). Finishing that
    // abandonment still needs Close on THIS packet. Update-only terminal
    // annotations keep their existing permission and do not skip work.
    // Pre-reading before the job save alone cannot repair an already
    // committed close, or an interruption between the save and cleanup.
    let reconcile_end = if !ends(job.status) {
        false
    } else if !was_terminal {
        true // This transition was judged through CLOSE_JOB above.
    } else {
        match state.policy.ask(&user, controls::CLOSE_JOB).await {
            Ok(Decision::Allow { scope }) => scope_matches(&user, &scope, &existing),
            Ok(Decision::Deny { .. }) => false,
            Err(e) => return e.into_response(),
        }
    };

    // A FULL BAND TAKES NO MORE (design fe4a08fc D2). This route writes the
    // priority column and records no move, so it lets nobody in over the
    // limit: a machine raising an item uses the priority door, which
    // records the excess.
    match crate::priority::enters(Some(&existing), &job) {
        Ok(None) => {}
        Ok(Some(limited)) => {
            match super::priority_limit::admit(&state, &user, job.partition, &limited, 1).await {
                Ok(None) => {}
                Ok(Some(_)) => {
                    return (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({
                            "error": "the band is full, and a whole-job write records no excess",
                            "code": super::priority_limit::CODE,
                            "job_id": job_id.to_string(),
                            "hint": "raise it through PUT /api/jobs/{id}/priority",
                        })),
                    )
                        .into_response();
                }
                Err(refusal) => return refusal,
            }
        }
        Err(why) => return super::priority_limit::unreadable(why),
    }

    // OUTBOX (phase 2): the state event (full row state, what the
    // rebuild consumes) + the status-transition markers (topic-only
    // duplicates for downstream consumers; rebuild ignores them)
    // record in the SAME transaction as the row.
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = state
        .publisher
        .stamp_with_actor(actor)
        .await
        .with_partition(job.partition);
    let mut job_events = vec![stamp.event(
        events::JOB_UPDATED,
        serde_json::to_value(&job).unwrap_or_default(),
    )];
    if old_status != job.status {
        job_events.push(stamp.event(
            events::JOB_STATUS_CHANGED,
            serde_json::json!({
                "id": job.id.to_string(),
                "old_status": old_status,
                "new_status": job.status,
            }),
        ));
        if job.status == JobStatus::Closed {
            // Same four keys as the two step-driven close paths
            // (`close_job_on_terminal` and the all-steps-terminal
            // catch-all, both in http/steps.rs). The close marker is
            // ONE contract with three emit sites, and a rule's `when`
            // binds identifiers off whichever one fired: an absent key
            // is a PredicateFailed → Retry → dead-letter, not a quiet
            // false. This site used to carry only `id` / `closed_on`,
            // so a Job closed by a direct status PUT dead-lettered the
            // `parent_step_id != null` subjob rule instead of skipping
            // it.
            job_events.push(stamp.event(
                events::JOB_CLOSED,
                serde_json::json!({
                    "id": job.id.to_string(),
                    "closed_on": job.closed_on,
                    "kind": job.kind,
                    "outcome": job.metadata.get("outcome"),
                    // Same contract as `kind` above: always present, so
                    // a rule that spawns off a close can name the new
                    // packet after the one that caused it.
                    "title": job.title,
                    // Third of the three close sites. Same contract:
                    // the subject is what a spawning rule dedupes on.
                    "subject_id": boss_core::primitives::Subject::id(&job.subject),
                    "parent_step_id": job.metadata.get("parent_step_id"),
                }),
            ));
        }
    }
    match state
        .jobs
        .update_job_expecting_at(
            &job,
            old_status,
            Some(&write_expects),
            stamp.timestamp,
            &job_events,
        )
        .await
    {
        Ok(()) => {}
        // The row moved under a precondition this write carried — the
        // owed-proof payment it judged (backlog 87fe090d), gate hand-off
        // (backlog a99dd722), or recovery window (backlog 85940e9c). Nothing
        // was written; re-sent, the body is judged on the row as it is.
        Err(e @ crate::port::JobsError::JobChanged { .. }) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": e.to_string(),
                    "job_id": job_id.to_string(),
                    "hint": "nothing was written; re-read the packet and send the PUT \
                             again — the door judges the row afresh",
                })),
            )
                .into_response();
        }
        // The refusal above judged the row as READ; this is the same
        // refusal for a close that committed after that read (backlog
        // 570e72bd, road 5) — answered with the same 409, not a 500.
        // It is also the hand close that lost to a step-driven close
        // (backlog 29a7ea09): written, its body would have erased the
        // outcome that close stamped and recorded JOB_CLOSED twice.
        Err(crate::port::JobsError::TerminalJob { status, .. }) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "the packet finished after this write read it — a finished packet's status does not move, and its row is written only by a writer that read it finished",
                    "job_id": job_id.to_string(),
                    "stored_status": status,
                    "requested_status": job.status,
                    "hint": crate::job_outcome::REOPEN_HINT,
                })),
            )
                .into_response();
        }
        Err(e) => return persist_error_response(e),
    }

    // Ending through the job door abandons its still-open steps just as a
    // protocol terminal does. The shared CAS skip releases only abandoned
    // active holds and preserves completed steps and their calendar history
    // (design e1dba350). A Close-authorized retry reconciles the same
    // unfinished cleanup; its skipped/completed rows are no-ops in the
    // shared CAS door, so a successful retry releases no hold twice.
    //
    // A step the skip left open is refused the same way as a steps read
    // that failed (backlog 0887d2a9): the skip used to log and return,
    // and this answered 204 over an ended packet with an open step. The
    // end is already written, so the 500 says so and names each step;
    // the re-send it asks for is the retry above, which skips them.
    if reconcile_end {
        let steps = match state.jobs.list_steps_versioned(&job_id).await {
            Ok(steps) => steps,
            Err(e) => return persist_error_response(e),
        };
        if let Err(left) = super::steps::skip_open_steps(&state, &job_id, steps, &stamp).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "job {job_id} was set {status:?}, but {left}; send the same request \
                     again — a re-send skips it",
                    status = job.status,
                    left = left.why,
                ),
            )
                .into_response();
        }
    }

    // A Job update can flip a metadata-gated `ready_when` (the v3
    // ship-a-change Merged outcome waits on `job.metadata.merged` —
    // the conductor writes that marker through THIS endpoint at merge
    // time, aa9980c8). Wake any Pending step whose predicate now
    // holds; closed/cancelled Jobs stay untouched.
    if job.status == JobStatus::Open {
        let actor = user
            .ambient_actor()
            .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
        super::steps::reevaluate_and_persist(&state, &job, &actor).await;
    }

    // The state event this write staged is the first of `job_events`,
    // exactly as the adapter recorded it.
    match job_events.first() {
        Some(staged) => with_size_warning(StatusCode::NO_CONTENT.into_response(), staged),
        None => StatusCode::NO_CONTENT.into_response(),
    }
}

/// THE HOST A DECLARED WRITER IS BOUND TO IS FIXED AT ADMISSION (backlog
/// 6c9183de, review S2 of car 1e603cfd, 2026-09-26). A host-bound
/// credential writes only packets whose job-metadata `host` is its host
/// (`field_writer::admits`), and both job doors let any caller with
/// Update on the job move that key — so one host's runner could author
/// another host's plan by flipping `host` to its own, writing, and
/// flipping it back, and the binding the credential carries would be
/// decoration. On a packet whose steps declare a writer, a write that
/// moves `host` (a new value or a removal) is refused 409, naming the
/// key; an unchanged re-send is not a move. Any other packet's `host`
/// is an ordinary key, as it always was. The steps are read only when
/// the write moves `host`, and a read that fails refuses the write
/// rather than reading as "declares none" (5186c5e1).
async fn refuse_host_move<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    existing: &Job,
    after: &serde_json::Value,
) -> Option<Response> {
    use crate::field_writer;
    if !field_writer::host_changed(&existing.metadata, after) {
        return None;
    }
    match state.jobs.list_steps(&existing.id).await {
        Ok(steps) if field_writer::declares_a_writer(&steps) => Some(
            (
                StatusCode::CONFLICT,
                Json(field_writer::host_refusal_body(
                    &existing.id.to_string(),
                    existing.metadata.get(field_writer::HOST_KEY),
                )),
            )
                .into_response(),
        ),
        Ok(_) => None,
        Err(e) => Some(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "reading packet {}'s steps failed, so a change to its host is not written: {e}",
                    existing.id
                ),
            )
                .into_response(),
        ),
    }
}

/// `PATCH /api/jobs/{id}/metadata` — merge top-level metadata keys
/// into the Job, atomically, server-side.
///
/// Body: a JSON object of top-level metadata keys. A `null` value
/// REMOVES the key — the conductor's `overlay_metadata` convention —
/// and every other value replaces that key wholesale. Status, steps,
/// and every other envelope field are untouchable through this route.
///
/// WHY IT EXISTS: with only the full-replacement PUT, every caller
/// that wanted to set one metadata key ran GET → spread → PUT client-
/// side. The 2026-08-21 UX audit caught what that costs: the board
/// closes the packet (status closed + `metadata.outcome` stamped)
/// between a dismisser's GET and PUT, and the dismiss resurrects it
/// open with the outcome erased — on the system of record. The merge
/// now happens inside one adapter transaction against the row as it
/// stands, so the envelope a concurrent writer produced survives.
///
/// Policy: the same `Action::Update` gate + scope check as the job
/// PUT. A metadata patch cannot transition status, so the PUT's
/// stricter `Close` action never applies here.
pub(super) async fn patch_job_metadata<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(patch): Json<serde_json::Value>,
) -> Response {
    let caller = caller.map(|axum::Extension(c)| c);
    patch_job_metadata_inner(state, id, user, caller, patch, None, None).await
}

#[derive(serde::Deserialize)]
pub(super) struct ConditionalReceiptQuery {
    actor: String,
}

/// `PUT /api/jobs/{id}/priority` — move ONE envelope field, with a
/// reason, on the record (backlog eb26059d; [`crate::priority`]).
///
/// Body `{priority, why, expected?: {priority, metadata}}`. A supplied
/// observation is checked under the priority write's lock; mismatch is
/// 409 and writes nothing, including when the requested move is a no-op.
/// Missing `expected` preserves the legacy unconditional command; a
/// supplied null or malformed guard is 422, never an unguarded move.
/// Answers 200 `{id, changed, from, priority,
/// record}`: `changed: false` (and no `record`) when the packet already
/// had that priority, in which case nothing was written. 422 for a body
/// that is not one or a blank `why`; 401 for an unnamed caller (the
/// record's `by` is who moved it); 403 without Update on this job; 409
/// for a finished packet, naming its status. The policy and scope gate
/// is the job PUT's Update arm, exactly.
///
/// A raise of a packet that waits on a bundle parent raises that parent
/// in the same write, never lowering it (backlog 227e8b8a), and the
/// answer's `parent` is `{id, from, priority, record}` for it (null when
/// no parent moved). That write needs the same Update matched against
/// the PARENT's row: without it a raise the parent would have to follow
/// is 403, naming the parent, with nothing written.
///
/// A move that would bring a backlog item into a band at its `max_open` is
/// 409 `priority-band-full`, naming the items whose lowering makes room
/// (design fe4a08fc D2). A machine's move is let in, and the record and
/// the answer carry `over_bound: {count, max_open}`.
pub(super) async fn set_job_priority<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<serde_json::Value>,
) -> Response {
    for sent in [body.get("priority"), body.pointer("/expected/priority")] {
        if let Some(refusal) = old_priority_word(sent) {
            return refusal;
        }
    }
    let ask: crate::priority::PriorityAsk = match serde_json::from_value(body) {
        Ok(ask) => ask,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "a priority body is {{priority: a number 0..=1000 or a band's name, why, expected?: {{priority, metadata}}}}: {e}"
                ),
            )
                .into_response();
        }
    };
    let why = ask.why.trim();
    if why.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "a priority move names why: the record keeps the reason beside who moved it",
        )
            .into_response();
    }
    if user.id.trim().is_empty() || user.id == boss_policy_client::User::ANONYMOUS_ID {
        return (
            StatusCode::UNAUTHORIZED,
            "an unnamed priority move is refused: the record names who moved it",
        )
            .into_response();
    }
    let job_id = match resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let existing = match state.jobs.get_job(&job_id).await {
        Ok(Some(existing)) => existing,
        Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let scope = match state.policy.ask(&user, controls::UPDATE_JOB).await {
        Ok(Decision::Allow { scope }) => scope,
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Err(e) => return e.into_response(),
    };
    if !scope_matches(&user, &scope, &existing) {
        return (StatusCode::FORBIDDEN, "job is outside your scope").into_response();
    }
    let finished = |status: String| {
        (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "a finished packet's priority does not move",
                "job_id": job_id.to_string(),
                "stored_status": status,
            })),
        )
            .into_response()
    };
    if matches!(existing.status, JobStatus::Closed | JobStatus::Cancelled) {
        return finished(job_status_str_public(existing.status).to_string());
    }
    // A RAISED MEMBER RAISES ITS WAITING PARENT (backlog 227e8b8a), and
    // that second write is authorised as a write to the PARENT: the same
    // Update decision, matched against the parent's own row. The
    // member's scope never covers another packet. A caller who may not
    // update the parent is refused the whole move when the parent would
    // have to rise; when it would not, the member moves alone. The
    // adapter re-judges under both rows' locks and refuses (409) a raise
    // whose parent is not the one cleared here.
    let mut authorised_parent = None;
    let mut rising_parent = None;
    if crate::priority::more_pressing(ask.priority, existing.priority)
        && let Some(parent_id) = crate::item_bundle::waiting_parent(&existing.metadata)
    {
        match state.jobs.get_job(&parent_id).await {
            Ok(Some(parent)) if scope_matches(&user, &scope, &parent) => {
                authorised_parent = Some(parent_id);
                rising_parent = Some(parent)
                    .filter(|p| crate::priority::parent_must_rise(&existing, ask.priority, p));
            }
            Ok(Some(parent))
                if crate::priority::parent_must_rise(&existing, ask.priority, &parent) =>
            {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": "this raise would raise the bundle parent the packet waits on, and that parent is outside your Update scope: nothing was written",
                        "job_id": job_id.to_string(),
                        "parent_id": parent_id.to_string(),
                        "parent_priority": parent.priority,
                    })),
                )
                    .into_response();
            }
            Ok(_) => {}
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        }
    }
    // A FULL BAND TAKES NO MORE (design fe4a08fc D2): counted for the
    // packet and for the parent that rises with it.
    let mut entering = 0;
    let mut limit = None;
    for row in std::iter::once(&existing).chain(&rising_parent) {
        let after = Job {
            priority: ask.priority,
            ..row.clone()
        };
        match crate::priority::enters(Some(row), &after) {
            Ok(None) => {}
            Ok(Some(limited)) => {
                entering += 1;
                limit = Some(limited);
            }
            Err(why) => return super::priority_limit::unreadable(why),
        }
    }
    let over_bound = match &limit {
        None => None,
        Some(limited) => {
            match super::priority_limit::admit(&state, &user, existing.partition, limited, entering)
                .await
            {
                Ok(over) => over,
                Err(refusal) => return refusal,
            }
        }
    };
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(existing.partition);
    let moved = match state
        .jobs
        .set_priority_raising_parent_at(
            &job_id,
            ask.priority,
            why,
            ask.expected.as_ref(),
            authorised_parent.as_ref(),
            over_bound.as_ref(),
            &stamp,
        )
        .await
    {
        Ok(moved) => moved,
        // It finished between this read and the write's lock.
        Err(crate::port::JobsError::TerminalJob { status, .. }) => return finished(status),
        Err(error @ crate::port::JobsError::JobChanged { .. }) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": error.to_string(),
                    "job_id": job_id.to_string(),
                    "hint": "nothing was written; re-read the priority and guarded metadata before deciding another move",
                })),
            ).into_response();
        }
        Err(e) => return persist_error_response(e),
    };
    // A packet's priority may gate a `ready_when`, as its metadata may:
    // the same readiness pass the job PUT runs after any write.
    if moved.changed && moved.job.status == JobStatus::Open {
        super::steps::reevaluate_and_persist(&state, &moved.job, &actor).await;
    }
    // The raised parent's readiness is re-judged the same way, and the
    // answer reports its raise, so a caller sees both writes.
    if let Some(raised) = &moved.parent
        && raised.job.status == JobStatus::Open
    {
        super::steps::reevaluate_and_persist(&state, &raised.job, &actor).await;
    }
    let last_record = |job: &boss_core::job::Job| {
        job.metadata
            .get(crate::priority::PRIORITY_CHANGES_KEY)
            .and_then(serde_json::Value::as_array)
            .and_then(|list| list.last().cloned())
    };
    let record = moved.changed.then(|| last_record(&moved.job)).flatten();
    let parent = moved.parent.as_ref().map(|raised| {
        serde_json::json!({
            "id": raised.job.id.to_string(),
            "from": raised.from,
            "priority": raised.job.priority,
            "record": last_record(&raised.job),
        })
    });
    Json(serde_json::json!({
        "id": job_id.to_string(),
        "changed": moved.changed,
        "from": moved.from,
        "priority": moved.job.priority,
        "record": record,
        "parent": parent,
        "over_bound": over_bound,
    }))
    .into_response()
}

pub(super) async fn conditional_metadata_capability<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if let Err(refusal) = job_read_scope(&state, &user).await {
        return refusal;
    }
    Json(serde_json::json!({"contract_version":2,"immutable_bindings":1,"pinned_immutable_fields":1,"guarded_bindings":1,"checked_pair_replay":1})).into_response()
}

/// A detached observer reads the original server timestamp/identity; it
/// never reissues a conditional command to discover queue acceptance.
pub(super) async fn read_conditional_metadata_receipt<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path((id, command)): Path<(String, uuid::Uuid)>,
    Query(query): Query<ConditionalReceiptQuery>,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let job = match readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    if command.is_nil()
        || query.actor.is_empty()
        || query.actor.len() > crate::check_request::ACTOR_MAX
    {
        return (
            StatusCode::BAD_REQUEST,
            "original receipt requires actor and command identity",
        )
            .into_response();
    }
    match state
        .jobs
        .conditional_job_metadata_receipt(&job.id, &query.actor, command)
        .await
    {
        Ok(Some(receipt))
            if receipt.job_id == job.id
                && receipt.actor == query.actor
                && receipt.command.idempotency_key == command =>
        {
            Json(receipt).into_response()
        }
        Ok(Some(_)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "original receipt identity is inconsistent",
        )
            .into_response(),
        Ok(None) => packet_not_found(),
        Err(error) => persist_error_response(error),
    }
}

pub(super) async fn conditional_job_metadata<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    Json(command): Json<crate::conditional_metadata::Command>,
) -> Response {
    let caller = caller.map(|axum::Extension(c)| c);
    conditional_job_metadata_on(state, id, user, caller, command, None).await
}

/// [`conditional_job_metadata`] for a door that judged the packet itself:
/// it lands only while the row still reads as `judged` did, whole, compared
/// under the write's own lock. The row is not in the receipt, so judging all
/// of it costs the event nothing (review 22136d3f F2).
pub(super) async fn conditional_job_metadata_on<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    state: Arc<JobsApiState<R, B>>,
    id: String,
    user: boss_policy_client::User,
    caller: Option<crate::field_writer::CredentialedCaller>,
    command: crate::conditional_metadata::Command,
    judged: Option<&Job>,
) -> Response {
    if let Err(why) = command.validate() {
        return (StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
    }
    let patch = serde_json::Value::Object(command.patch.clone());
    patch_job_metadata_inner(state, id, user, caller, patch, Some(command), judged).await
}

/// The 409 a job door answers a payment of an owed proof with when the
/// caller is not the credentialed runner (backlog 82946cd9; the rule is
/// [`crate::car::payment_moves`]). The `refusal_body` shape of
/// [`crate::field_writer`]: who asked — reported, never believed — and
/// the resolved credential when there was one.
fn forged_payment_refusal(
    job_id: &boss_core::job::JobId,
    asked_by: &str,
    caller: Option<&crate::field_writer::CredentialedCaller>,
    moved: &[&str],
    why: &str,
) -> Response {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": "an owed proof is paid only by the credentialed runner that ran it",
            "job_id": job_id.to_string(),
            "refused_keys": moved,
            "why": why,
            "asked_by": asked_by,
            "credential": caller.map(|c| serde_json::json!({
                "principal": c.principal,
                "actor_id": c.actor_id,
                "host": c.host,
            })),
            "hint": "the forge's run-car-probe verb pays an owed proof; marking a debt \
                     (proof_owed absent to \"true\") is the one write any caller may make",
            "rule": "a payment no reader can tell from the runner's is written only by a \
                     credential the server resolves (backlog 82946cd9; design f623e425)",
        })),
    )
        .into_response()
}

async fn refuse_immutable_protocol_write<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    existing: &Job,
    after: &serde_json::Value,
    command: Option<&crate::conditional_metadata::Command>,
) -> Option<Response> {
    let registry = match state.kind_registry.as_ref() {
        Some(registry) => registry,
        None if command.is_some_and(|command| {
            !command.immutable_keys.is_empty() || !command.guarded_keys.is_empty()
        }) =>
        {
            return Some(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "pinned protocol registry is required for metadata bindings",
                )
                    .into_response(),
            );
        }
        None => return None,
    };
    let spec = match registry
        .get_version(&existing.kind, existing.workflow_version)
        .await
    {
        Ok(spec) => spec,
        Err(error) => {
            return Some(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("pinned metadata contract unavailable: {error}"),
                )
                    .into_response(),
            );
        }
    };
    crate::metadata_immutability::validate_protocol(
        &spec.metadata_schema,
        &existing.metadata,
        after,
        command,
    )
    .err()
    .map(|why| (StatusCode::CONFLICT, why).into_response())
}

/// The refusal for a `handed_to_gate` write the gate's own record does not
/// vouch for, or `None` when it is exactly that record. Fails CLOSED: a
/// gate-run or receipt that cannot be read refuses the write, and the run
/// keeps counting against its actor's cap.
async fn refuse_unverified_hand_off<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    run: &Job,
    claimed: &serde_json::Value,
) -> Option<Response> {
    let refuse = |why: String| {
        Some(
            (
                StatusCode::CONFLICT,
                format!("{why} — {}", crate::gate_handoff::WRITE_REFUSAL),
            )
                .into_response(),
        )
    };
    let Some(gate_id) = crate::gate_handoff::gate_named(claimed) else {
        return refuse("the record names no gate-run".into());
    };
    let gate = match state.jobs.get_job(&gate_id).await {
        Ok(Some(gate)) => gate,
        Ok(None) => return refuse(format!("gate-run {gate_id} does not exist")),
        Err(e) => return refuse(format!("gate-run {gate_id} could not be read: {e}")),
    };
    let submission = match crate::gate_reservation::submission(&gate.metadata) {
        Ok(Some(submission)) => submission,
        Ok(None) => return refuse(format!("gate-run {gate_id} holds no durable submission")),
        Err(why) => return refuse(format!("gate-run {gate_id}: {why}")),
    };
    let receipt = match state
        .jobs
        .conditional_job_metadata_receipt(&gate.id, &submission.submitted_by, submission.command)
        .await
    {
        Ok(Some(receipt)) => receipt,
        Ok(None) => {
            return refuse(format!(
                "gate-run {gate_id}'s submission has no retained receipt"
            ));
        }
        Err(e) => {
            return refuse(format!(
                "gate-run {gate_id}'s receipt could not be read: {e}"
            ));
        }
    };
    match crate::gate_handoff::verify(run, claimed, &gate, &receipt) {
        Ok(()) => None,
        Err(why) => refuse(why),
    }
}

async fn patch_job_metadata_inner<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: Arc<JobsApiState<R, B>>,
    id: String,
    user: boss_policy_client::User,
    caller: Option<crate::field_writer::CredentialedCaller>,
    patch: serde_json::Value,
    conditional: Option<crate::conditional_metadata::Command>,
    judged: Option<&Job>,
) -> Response {
    let job_id = match resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let serde_json::Value::Object(mut patch) = patch else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "metadata patch must be a JSON object of top-level keys",
        )
            .into_response();
    };
    // A body wrapped in `metadata` is the request shape of another door,
    // not a key (backlog 0727a117): merged, it landed as ONE nested key
    // that each later wrapped write replaced, every call answering 204,
    // and nine builder reports were read as silence. A wrong shape that
    // answers is the failure this refuses; nothing is written.
    if patch.contains_key("metadata") {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "a metadata patch is the object of top-level keys itself: send {\"<key>\": <value>, ...}, \
             not {\"metadata\": {...}} — a key named metadata would be stored as one nested key \
             that every later wrapped write replaces",
        )
            .into_response();
    }
    // The reserved, append-only corrections list (design 4105b020) is
    // not a free key: a set here could rewrite it and a null erase it.
    // Its one writer is the corrections door, which the refusal names.
    if patch.contains_key(crate::corrections::CORRECTIONS_KEY) {
        return (StatusCode::CONFLICT, crate::corrections::PATCH_REFUSAL).into_response();
    }
    // So is the record of every move between protocol versions
    // (design 7cf202a9 Q3): its one writer is the re-pin door.
    if patch.contains_key(crate::repin::REPINS_KEY) {
        return (StatusCode::CONFLICT, crate::repin::PATCH_REFUSAL).into_response();
    }
    // And who filed it: stamped once, at admission (backlog 958edca6).
    if patch.contains_key(crate::opened_by::OPENED_BY_KEY) {
        return (StatusCode::CONFLICT, crate::opened_by::PATCH_REFUSAL).into_response();
    }
    // And the executor-input classifications (design e72dc7c9): a set
    // here could demote a value without publish authority or a digest.
    if patch.contains_key(crate::execution_inputs::CLASSIFICATIONS_KEY) {
        return (StatusCode::CONFLICT, crate::execution_inputs::PATCH_REFUSAL).into_response();
    }
    // And every priority move: its one writer is the priority door
    // (backlog eb26059d).
    if patch.contains_key(crate::priority::PRIORITY_CHANGES_KEY) {
        return (StatusCode::CONFLICT, crate::priority::PATCH_REFUSAL).into_response();
    }
    // And the duplicates folded into it: their one writer is a station
    // frame's return (631e65d8).
    if patch.contains_key(crate::duplicate_fold::FOLDED_KEY) {
        return (StatusCode::CONFLICT, crate::duplicate_fold::PATCH_REFUSAL).into_response();
    }
    // And the flags a job owes a person: their one writer is the flag
    // door (design 59728673 car 1).
    if patch.contains_key(crate::flags::FLAGS_KEY) {
        return (StatusCode::CONFLICT, crate::flags::PATCH_REFUSAL).into_response();
    }
    // And a person's decision on one (car 3, D6): its one writer is the
    // answer door, which a person signs as themselves.
    if patch.keys().any(|k| crate::flags::is_decision_key(k)) {
        return (StatusCode::CONFLICT, crate::flags::DECISION_PATCH_REFUSAL).into_response();
    }

    let existing = match state.jobs.get_job(&job_id).await {
        Ok(Some(existing)) => existing,
        Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };

    // Policy gate mirrors update_job's Update arm exactly.
    let decision = match state.policy.ask(&user, controls::UPDATE_JOB).await {
        Ok(d) => d,
        Err(e) => {
            return e.into_response();
        }
    };
    let scope = match decision {
        Decision::Deny { reason } => {
            return (StatusCode::FORBIDDEN, reason).into_response();
        }
        Decision::Allow { scope } => scope,
    };
    if !scope_matches(&user, &scope, &existing) {
        return (StatusCode::FORBIDDEN, "job is outside your scope").into_response();
    }

    // A condition on a step is also a read of the packet that exposes it.
    if conditional
        .as_ref()
        .is_some_and(|command| command.expected_step.is_some())
    {
        let read_scope = match job_read_scope(&state, &user).await {
            Ok(scope) => scope,
            Err(refusal) => return refusal,
        };
        if let Err(refusal) = readable_path_job(&state, &user, &read_scope, &id).await {
            return refusal;
        }
    }

    let mut input_first_record = false;
    if existing.kind == crate::agent_budget::RUN_KIND
        && let Some(sent) = patch.get(crate::execution_inputs::RUN_RECORD_KEY)
    {
        match existing
            .metadata
            .get(crate::execution_inputs::RUN_RECORD_KEY)
        {
            Some(stored) if stored != sent => {
                return (
                    StatusCode::CONFLICT,
                    crate::execution_inputs::RUN_RECORD_REFUSAL,
                )
                    .into_response();
            }
            None => input_first_record = true,
            Some(_) => {}
        }
    }

    // A PACKET'S `profile` IS WRITTEN ONCE (backlog e9f84298): the claim
    // decides the bill by it, so its claimant may not rewrite it after.
    // Judged on the row as read, after the scope check so the stored
    // value is never shown to a caller outside it; the plain and the
    // conditional door alike, since both arrive here.
    let profile_first_record = match patch.get(crate::resources::RUN_PROFILE_KEY) {
        None => false,
        Some(sent) => {
            let stored = existing.metadata.get(crate::resources::RUN_PROFILE_KEY);
            if crate::resources::profile_write_refused(stored, sent) {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": crate::resources::PROFILE_PATCH_REFUSAL,
                        "job_id": job_id.to_string(),
                        "refused_keys": [crate::resources::RUN_PROFILE_KEY],
                        "stored": stored,
                        "sent": sent,
                    })),
                )
                    .into_response();
            }
            stored.is_none_or(serde_json::Value::is_null)
        }
    };

    let mut source_first_record = false;
    let mut refused_keys = Vec::new();
    for &key in crate::agent_runs::source_keys(&existing.kind) {
        if let Some(sent) = patch.get(key) {
            let stored = existing.metadata.get(key);
            if crate::resources::profile_write_refused(stored, sent) {
                refused_keys.push(key);
            } else {
                source_first_record |= stored.is_none_or(serde_json::Value::is_null);
            }
        }
    }
    if !refused_keys.is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "an agent run's source packet and step are written once",
                "job_id": job_id.to_string(),
                "refused_keys": refused_keys,
            })),
        )
            .into_response();
    }

    // A RUN'S HAND-OFF TO THE GATE IS THE GATE'S OWN RECORD (backlog
    // a99dd722; adversarial finding 1 of run 77fa2b8e). The cap stops
    // counting a run that carries it, so a record a client typed would
    // escape the cap. Every write of it is verified here against the
    // gate-run it names, as stored, and the receipt this server retained
    // for that gate's durable submission — read off the gate row, never
    // off the record — and anything that is not exactly the copy is
    // refused, so the run stays counted. A null would erase a true
    // record, and a conditional command is not this fact's door.
    if let Some(claimed) = patch.get(crate::gate_handoff::KEY) {
        if conditional.is_some() || claimed.is_null() {
            return (StatusCode::CONFLICT, crate::gate_handoff::WRITE_REFUSAL).into_response();
        }
        if let Some(refusal) = refuse_unverified_hand_off(&state, &existing, claimed).await {
            return refusal;
        }
    }

    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    if let Some(command) = conditional.as_ref() {
        match state
            .jobs
            .conditional_job_metadata_receipt(&job_id, &actor.to_string(), command.idempotency_key)
            .await
        {
            Ok(Some(receipt))
                if matches!(receipt.contract_version, 1 | 2)
                    && receipt.job_id == job_id
                    && receipt.actor == actor.to_string()
                    && receipt.command == *command =>
            {
                return Json(receipt).into_response();
            }
            Ok(Some(_)) => {
                return (
                    StatusCode::CONFLICT,
                    "conditional command identity already records different content",
                )
                    .into_response();
            }
            Ok(None) => {}
            Err(error) => return persist_error_response(error),
        }
    }

    // Both merge variants share the reservation. A conditional receipt
    // that already committed remains readable above.
    // Each key is named here: externalise.rs reads this text to hold
    // every key this door judges, and a loop names none (0c35b081).
    if existing.kind == "ship-a-change"
        && (patch.contains_key(crate::car::OPERATOR_STOP)
            || patch.contains_key(crate::car::OPERATOR_STOP_LIFTED))
    {
        return (StatusCode::CONFLICT, CAR_OPERATOR_STOP_WRITE_REFUSAL).into_response();
    }

    if let Some(command) = conditional.as_ref() {
        // Scratch is purged on close. A new durable binding would make
        // its lifetime contradict the packet's close contract. Keep this
        // check after receipt lookup so original retries remain readable.
        if command
            .immutable_keys
            .iter()
            .chain(&command.guarded_keys)
            .any(|key| crate::scratch::is_scratch(key))
        {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                "scratch.* is purged at close and cannot acquire an immutable or guarded binding",
            )
                .into_response();
        }
        // Whether a gate attempt id is FRESH is the repository's to judge,
        // under the row lock and after its replay check (backlog
        // 301b9060): a history read here, before the lock, missed an id
        // committed in between and refused a concurrent duplicate its
        // receipt.
        if let Err(why) =
            crate::gate_reservation::validate_actor_bindings(command, &actor.to_string())
        {
            return (StatusCode::CONFLICT, why).into_response();
        }
    }

    // Moving an arm or widening a split onto a version never published
    // is a publish (backlog ce8b7d66), judged on the row as this merge
    // would leave it: null removes, every other key overwrites. The
    // merge below lands only on the row read here (finding B).
    let as_merged = {
        let mut md = match &existing.metadata {
            serde_json::Value::Object(m) => m.clone(),
            _ => serde_json::Map::new(),
        };
        for (k, v) in &patch {
            if v.is_null() {
                md.remove(k);
            } else {
                md.insert(k.clone(), v.clone());
            }
        }
        Job {
            metadata: serde_json::Value::Object(md),
            ..existing.clone()
        }
    };
    // AN OWED PROOF IS PAID BY THE CREDENTIALED RUNNER ONLY (backlog
    // 82946cd9), judged on the as-merged row. For any other caller an
    // unchanged re-send of a payment key is then dropped, the way
    // `strip_unchanged_reserved` drops a step's (review S3 of car
    // 1e603cfd): it was judged against the row READ, and applied to the
    // row as it STANDS it would put a debt back over a payment the runner
    // wrote in between.
    let mut payment_read = None;
    if let Some(why) = crate::car::payment_refusal(caller.as_ref()) {
        let moved = crate::car::payment_moves(&existing.metadata, &as_merged.metadata);
        if !moved.is_empty() {
            return forged_payment_refusal(&job_id, &user.id, caller.as_ref(), &moved, &why);
        }
        // Nothing moved, so every payment key sent is a re-send — except
        // a mark of a debt the row does not yet hold, which must land. A
        // `null` is never a mark (backlog 87fe090d): for a key the row
        // READ without, it is a re-send of that absence, and it used to
        // reach the merge, where it erased a debt or a payment written
        // after the read.
        patch.remove(crate::car::OWED_PROOF);
        let held = existing
            .metadata
            .get(crate::car::PROOF_OWED)
            .is_some_and(|v| !v.is_null());
        let marks = !held
            && patch
                .get(crate::car::PROOF_OWED)
                .and_then(serde_json::Value::as_str)
                == Some("true");
        if marks {
            // The mark was judged on a row that owed nothing and held no
            // payment; it lands only while the row still reads so, or a
            // payment written in between would be re-owed under it.
            payment_read = Some(crate::car::payment_as_read(&existing.metadata));
        } else {
            patch.remove(crate::car::PROOF_OWED);
        }
    }
    if let Some(refusal) = refuse_immutable_protocol_write(
        &state,
        &existing,
        &as_merged.metadata,
        conditional.as_ref(),
    )
    .await
    {
        return refusal;
    }
    // The host a declared writer is judged against (review S2), judged
    // on the same as-merged row.
    if let Some(refusal) = refuse_host_move(&state, &existing, &as_merged.metadata).await {
        return refusal;
    }
    if let Some(refusal) =
        refuse_an_unpublished_arm_without_publish(&state, &user, Some(&existing), &as_merged).await
    {
        return refusal;
    }

    // And `outcome`, which the close writes (backlog 36352452): this door
    // answered 204 to `{outcome: forged}` on a closed packet. Unlike the
    // two lists above it has one other legitimate writer — `boss job
    // outcome`, the repair of a close that lost it (228c9a7d) — so the
    // key is judged rather than refused on sight: an unchanged re-send
    // lands, and so does exactly the outcome the packet's completed
    // terminal declares while none is recorded. The server derives that
    // value itself; the repair's own derivation is not taken on trust.
    if let Some(sent) = patch.get(crate::job_outcome::OUTCOME_KEY).cloned() {
        let sent = &sent;
        let lost = existing.status == JobStatus::Closed
            && existing
                .metadata
                .get(crate::job_outcome::OUTCOME_KEY)
                .is_none_or(serde_json::Value::is_null);
        let derived = match (&state.kind_registry, lost) {
            (Some(reg), true) => match (
                reg.get_version(&existing.kind, existing.workflow_version)
                    .await,
                state.jobs.list_steps(&job_id).await,
            ) {
                (Ok(spec), Ok(steps)) => spec
                    .completed_terminal_outcome(
                        steps
                            .iter()
                            .map(|s| (s.sort_order, s.status == StepStatus::Completed)),
                    )
                    .map(str::to_owned),
                _ => None,
            },
            _ => None,
        };
        if !crate::job_outcome::patch_may_write(
            existing.status,
            &existing.metadata,
            sent,
            derived.as_deref(),
        ) {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "a packet's outcome is written by its close",
                    "job_id": job_id.to_string(),
                    "refused_keys": [crate::job_outcome::OUTCOME_KEY],
                    "stored_outcome": existing.metadata.get(crate::job_outcome::OUTCOME_KEY),
                    "derived_outcome": derived,
                    "hint": crate::job_outcome::PATCH_REFUSAL_HINT,
                })),
            )
                .into_response();
        }
        // An unchanged re-send is judged against the row as READ; the
        // merge runs against the row as it stands, and a close may land
        // between the two. Dropping the no-op key means only the repair
        // ever reaches the merge with it, so a racing close keeps what
        // it wrote.
        if !lost {
            patch.remove(crate::job_outcome::OUTCOME_KEY);
        }
    }

    // Same enrichment as the PUT path: the packet's admission-fixed
    // flag — not the transport context — marks the event. The adapter
    // builds JOB_UPDATED from the post-merge row with this stamp and
    // records it in the same transaction as the write.
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(existing.partition);
    // The split judgement above read `existing`; on an experiment
    // packet the merge lands only on that row, so a writer between the
    // judgement and the merge (an arm moved onto a draft at split 0)
    // cannot turn a patch judged harmless into a draft put in force
    // (finding B of the review of car 06973644). Every other packet
    // merges against the row as it stands — no decision here reads its
    // other keys, and the conductor's markers must not queue on it.
    //
    // A first profile or source record was judged on a row that held
    // none. If another first record reaches the row before the merge,
    // the earlier judgement cannot replace it.
    // A refused merge answers 409 and the re-send is judged afresh.
    let judged_on = (existing.kind == crate::experiments::EXPERIMENT_KIND
        || profile_first_record
        || source_first_record
        || input_first_record)
        .then_some(&existing);
    let mut receipt = None;
    let mut applied = true;
    let result = if let Some(command) = conditional.as_ref() {
        // The shared validation above must not normalize a conditional
        // command into a different request under the same idempotency key.
        if command.patch != patch {
            return (
                StatusCode::CONFLICT,
                "conditional patch normalized; re-read and submit the exact intended command",
            )
                .into_response();
        }
        // A conditional command carries no narrower precondition, so a
        // debt it marks lands only on the whole row it was judged on.
        // A door that judged the row itself is held to the row IT read.
        let judged_on = judged
            .or(judged_on)
            .or(payment_read.as_ref().map(|_| &existing));
        state
            .jobs
            .conditional_job_metadata_decision_at(&job_id, command, judged_on, &stamp)
            .await
            .map(|outcome| {
                applied = outcome.applied;
                let record = outcome.receipt;
                let job = record.job.clone();
                receipt = Some(record);
                job
            })
    } else {
        state
            .jobs
            .merge_job_metadata_expecting_at(
                &job_id,
                &patch,
                judged_on,
                payment_read.as_ref(),
                &stamp,
            )
            .await
    };
    let merged = match result {
        Ok(job) => job,
        Err(crate::port::JobsError::NotFound(_)) => {
            return (StatusCode::NOT_FOUND, "job not found").into_response();
        }
        Err(e @ crate::port::JobsError::JobChanged { .. }) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": e.to_string(),
                    "job_id": job_id.to_string(),
                    "hint": "nothing was written; send the same patch again — the \
                             door judges the row afresh",
                })),
            )
                .into_response();
        }
        // The one refusal a merge gives a finished row: a scratch key
        // written after the close (backlog 4f8783fb, `crate::scratch`).
        Err(crate::port::JobsError::TerminalJob { status, .. }) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": crate::scratch::FINISHED_REFUSAL,
                    "job_id": job_id.to_string(),
                    "stored_status": status,
                })),
            )
                .into_response();
        }
        // The same door as create/update: a declared edge the guard
        // refuses is the CALLER's error (400 with the guard's sentence),
        // not a storage failure. As a 500 here it read as an outage to
        // `boss gate --park-after` and the auto-park handler (b683f1cc).
        Err(e) => return persist_error_response(e),
    };

    // Same wake as the PUT: a metadata write can flip a metadata-gated
    // `ready_when` (ship-a-change's Merged outcome waits on
    // `job.metadata.merged`). Closed/cancelled Jobs stay untouched.
    if applied && merged.status == JobStatus::Open {
        super::steps::reevaluate_and_persist(&state, &merged, &actor).await;
    }

    // A review verdict recorded on its run is marked on the car's review
    // step, AFTER the merge above (backlog d13c6642, review b10a6b8c F1).
    if applied
        && merged.kind == crate::agent_budget::RUN_KIND
        && let Some(review) = patch.get(crate::car_release::REVIEW_KEY)
        && let Err(refusal) = mark_the_verdict(&state, &merged, review, &actor).await
    {
        return refusal;
    }

    let staged = stamp.event(
        events::JOB_UPDATED,
        serde_json::to_value(&merged).unwrap_or_default(),
    );
    let response = match receipt {
        Some(receipt) => Json(receipt).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    };
    with_size_warning(response, &staged)
}

/// Mark `review`, just merged onto `run`, on the car's review step
/// ([`crate::detached_verdict::mark`]): the second of the verdict's two
/// ordered writes, held to the step still naming `run`. A car that does
/// not exist, or whose review step does not name the run, has nothing a
/// step release could detach, and is left alone. Every other answer names
/// what landed, because the verdict is already on the run.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
async fn mark_the_verdict<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    run: &Job,
    review: &serde_json::Value,
    actor: &boss_core::actor::ActorId,
) -> Result<(), Response> {
    use crate::detached_verdict::{Marking, lost_when_returned, mark, returned_before_marked};
    let run_id = run.id.to_string();
    let Some(car_id) = review
        .get("car")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_job_id)
    else {
        return Ok(());
    };
    let landed = |why: String| {
        let why = format!(
            "the review was recorded on run {run_id}, but {why}, so car {car_id}'s review step \
             was not marked with it; send the same review again to mark it"
        );
        (StatusCode::INTERNAL_SERVER_ERROR, why).into_response()
    };
    let car = match state.jobs.get_job(&car_id).await {
        Ok(Some(car)) => car,
        Ok(None) => return Ok(()),
        Err(e) => return Err(landed(format!("the car could not be read ({e})"))),
    };
    let partition = car.partition;
    let car = super::release::packet_value(state, car)
        .await
        .map_err(landed)?;
    let returned = || {
        let why = returned_before_marked(&car_id.to_string(), &run_id);
        (StatusCode::CONFLICT, why).into_response()
    };
    let judged = serde_json::json!({ "id": run_id, "metadata": run.metadata });
    let (step, patch, expect) = match mark(&car, &judged, review) {
        Marking::Nothing => return Ok(()),
        Marking::Returned => return Err(returned()),
        Marking::Mark {
            step,
            patch,
            expect,
        } => (step, patch, expect),
    };
    let Some(step_id) = parse_step_id(&step) else {
        return Err(landed(format!("its review step id {step:?} is not one")));
    };
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(partition);
    match state
        .jobs
        .merge_step_metadata_checked_at(&step_id, &patch, &stamp, None, Some(&expect), None)
        .await
    {
        Ok(_) => Ok(()),
        // The step stopped naming the run between the read and the mark.
        Err(crate::port::JobsError::StepChanged { .. }) if lost_when_returned(review) => {
            Err(returned())
        }
        Err(crate::port::JobsError::StepChanged { .. }) => Ok(()),
        Err(e) => Err(landed(format!("the mark was refused ({e})"))),
    }
}

/// A move of one packet between two versions of its protocol, judged:
/// where it stands, whether the move is safe, and what it would write.
/// Shared by the dry run and the write so the preview an operator reads
/// is the move the door makes.
struct JudgedMove {
    existing: Job,
    from: i32,
    to: i32,
    /// The target's status when it was never published (backlog
    /// ce8b7d66) — a draft, or a rejected candidate (50ded63d) — an
    /// obstacle of its own, whatever the step verdict says.
    to_unpublished: Option<crate::registry::WorkflowStatus>,
    verdict: crate::protocol_conversion::Convertibility,
    plan: Result<crate::repin::RepinPlan, crate::repin::Unplannable>,
    /// What the move would copy onto a step whose kind refuses it, by the
    /// step's slug (backlog e9e1bdcb).
    refused_values: Vec<(Option<String>, crate::step_registry::ValidationError)>,
}

/// Why a judged move stops before it is a plan: an answer the caller
/// gets as it is (a refusal, a missing packet, "already there").
enum NoMove {
    Answer(Response),
}

async fn judge_move<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    id: &str,
    to_version: Option<i32>,
    control: Pair,
) -> Result<JudgedMove, NoMove> {
    let answer = |r: Response| NoMove::Answer(r);
    // THE PREVIEW IS A PACKET READ, and answers as the detail read does
    // (review of 0c0405ac, finding #1): the read scope is asked before
    // the id is resolved, so a denied caller is refused in the same
    // words for a real packet and an absent one, and a packet outside
    // the scope is the same 404 an absent one is — by full id and by
    // short one. It used to look the packet up first and answer 404 for
    // an absent id but 403 for a real one: an existence oracle.
    let existing = if control == controls::READ_JOB {
        let scope = job_read_scope(state, user).await.map_err(answer)?;
        readable_path_job(state, user, &scope, id)
            .await
            .map_err(answer)?
    } else {
        // The move itself: the write's own check, still asked before
        // the lookup, and a packet outside its scope is refused as the
        // job writes refuse one.
        let scope = match state.policy.ask(user, control).await {
            Ok(Decision::Allow { scope }) => scope,
            Ok(Decision::Deny { reason }) => {
                return Err(answer((StatusCode::FORBIDDEN, reason).into_response()));
            }
            Err(e) => {
                return Err(answer(e.into_response()));
            }
        };
        let job_id = resolve_path_job_id(state, id).await.map_err(answer)?;
        let existing = match state.jobs.get_job(&job_id).await {
            Ok(Some(j)) => j,
            Ok(None) => return Err(answer(packet_not_found())),
            Err(e) => {
                return Err(answer(
                    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
                ));
            }
        };
        if !scope_matches(user, &scope, &existing) {
            return Err(answer(
                (StatusCode::FORBIDDEN, "job is outside your scope").into_response(),
            ));
        }
        existing
    };
    let job_id = existing.id;

    let Some(ref reg) = state.kind_registry else {
        return Err(answer(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "no workflow registry: conversion cannot be judged without both specs",
            )
                .into_response(),
        ));
    };
    let from = reg
        .get_version(&existing.kind, existing.workflow_version)
        .await
        .map_err(|e| {
            answer(
                (
                    StatusCode::CONFLICT,
                    format!(
                        "cannot read the version this packet is pinned to ({} v{}): {e}",
                        existing.kind, existing.workflow_version
                    ),
                )
                    .into_response(),
            )
        })?;
    let to = match to_version {
        Some(v) => reg.get_version(&existing.kind, v).await,
        None => reg.get_active(&existing.kind).await,
    }
    .map_err(|e| {
        answer((StatusCode::CONFLICT, format!("no such target version: {e}")).into_response())
    })?;
    if to.version == existing.workflow_version {
        return Err(answer(
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "converted": false,
                    "convertible": false,
                    "reason": "already pinned to that version",
                    "workflow_version": existing.workflow_version,
                })),
            )
                .into_response(),
        ));
    }

    // Where the packet actually stands: each step's status, by slug —
    // not only the completed ones, because a changed predicate bites a
    // ready step and not a skipped one (backlog 4c6b4b74).
    // Read VERSIONED: the plan carries each row's version, and the move is
    // written only while every one of them still stands at it.
    let rows = state
        .jobs
        .list_steps_versioned(&job_id)
        .await
        .map_err(|e| answer((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()))?;
    // Its OWN rows: a station frame's follow the protocol the frame
    // pinned, which this move does not touch (backlog 71bfc9f7).
    let frames =
        state.jobs.station_frames(&job_id).await.map_err(|e| {
            answer((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())
        })?;
    let [rows, framed] = crate::repin::own_and_framed(rows, &frames);
    let at: std::collections::BTreeMap<String, boss_core::job::StepStatus> = rows
        .iter()
        .filter_map(|(s, _)| s.spec_slug.clone().map(|slug| (slug, s.status)))
        .collect();
    // What the rows themselves prove (3b0e241a): which steps the
    // TARGET's predicate opens on the packet as stored, read by the
    // engine's own reader, and which of the target's required fields
    // each completed row already satisfies, judged by the completion
    // validator itself. Present and non-null, or it was not collected.
    let steps: Vec<boss_core::job::Step> = rows.iter().map(|(s, _)| s.clone()).collect();
    let stored = crate::protocol_conversion::StoredPacket {
        target_holds: steps
            .iter()
            .filter(|s| {
                matches!(
                    crate::registry::read_step(
                        &to,
                        &steps,
                        &existing.subject,
                        &existing.metadata,
                        &s.id
                    ),
                    crate::registry::ProtocolReading::Holds { .. }
                )
            })
            .filter_map(|s| s.spec_slug.clone())
            .collect(),
        collected: steps
            .iter()
            .filter(|s| s.status == boss_core::job::StepStatus::Completed)
            .filter_map(|s| {
                let slug = s.spec_slug.clone()?;
                let spec = to.steps.iter().find(|t| t.title == slug)?;
                let fields = spec
                    .fields
                    .iter()
                    .filter(|f| {
                        f.required
                            && s.metadata.get(&f.name).is_some_and(|v| !v.is_null())
                            && crate::step_registry::StepRegistry::validate_authored_fields(
                                std::slice::from_ref(*f),
                                &s.metadata,
                            )
                            .is_ok()
                    })
                    .map(|f| f.name.clone())
                    .collect();
                Some((slug, fields))
            })
            .collect(),
    };
    let verdict =
        crate::protocol_conversion::convertibility_for_stored_packet(&from, &to, &at, &stored);
    let plan = crate::repin::plan_read(&from, &to, &existing, &rows)
        .map(|plan| plan.past_frames(&to, &framed));
    // Only what the move itself writes: a value a step already holds is
    // the merge door's and the completion's to refuse, on a frame's row as
    // on the packet's own (backlog 9eb842d1).
    let refused_values = plan
        .iter()
        .flat_map(|plan| {
            plan.reprojected
                .iter()
                .map(|moved| &moved.step)
                .chain(&plan.inserted)
        })
        .flat_map(|next| {
            let held = steps
                .iter()
                .chain(framed.iter().map(|(row, _)| row))
                .find(|row| row.id == next.id);
            state
                .step_registry
                .refused_values(&next.kind, &next.metadata, |key| {
                    held.and_then(|row| row.metadata.get(key)) != next.metadata.get(key)
                })
                .into_iter()
                .map(|error| (next.spec_slug.clone(), error))
        })
        .collect();
    Ok(JudgedMove {
        existing,
        from: from.version,
        to: to.version,
        to_unpublished: (!to.status.was_published()).then_some(to.status),
        verdict,
        plan,
        refused_values,
    })
}

/// The obstacles a judged move answers with: a target never published,
/// the safety verdict's, and the one reason a packet cannot be planned
/// at all.
///
/// A DRAFT IS NOT A TARGET (backlog ce8b7d66). A draft is written on
/// workflow Create/Update and has never passed the publish gate, so a
/// move onto one made it a live packet's protocol with nobody having
/// made it live — and `get_version` serves drafts, so nothing below
/// this line would notice. Refused here rather than in the registry
/// read, because an experiment's admission reads a draft candidate
/// through the same call on purpose. Publish, then move.
fn move_obstacles(judged: &JudgedMove) -> Vec<serde_json::Value> {
    let unpublished = judged.to_unpublished.map(|status| {
        let reason = match status {
            // A rejected candidate lost its experiment and is never
            // published (backlog 50ded63d), so there is no "publish it".
            crate::registry::WorkflowStatus::Rejected => format!(
                "v{} is rejected: a candidate that lost its experiment is never \
                 published, and a packet is moved only onto a version that was",
                judged.to
            ),
            _ => format!(
                "v{} is a draft: a packet is moved only onto a version that was \
                 published — publish it, then move the packet",
                judged.to
            ),
        };
        serde_json::json!({ "step": null, "reason": reason })
    });
    let mut out: Vec<serde_json::Value> = unpublished
        .into_iter()
        .chain(
            judged
                .verdict
                .obstacles()
                .iter()
                .map(|o| serde_json::json!({ "step": o.step, "reason": o.reason })),
        )
        .chain(
            judged
                .refused_values
                .iter()
                .map(|(step, why)| serde_json::json!({ "step": step, "reason": why.to_string() })),
        )
        .collect();
    match &judged.plan {
        Err(why) => out.push(serde_json::json!({ "step": null, "reason": why.0 })),
        // The adapters refuse this at the write; said here too, so the
        // dry run answers what the move would (review of 28f3f28a).
        Ok(plan)
            if plan.opens_rows()
                && matches!(
                    judged.existing.status,
                    JobStatus::Closed | JobStatus::Cancelled
                ) =>
        {
            out.push(serde_json::json!({
                "step": null,
                "reason": format!(
                    "the packet is {:?} and v{} inserts a step — a finished packet is not \
                     walked again, so no live step is written onto it",
                    judged.existing.status, judged.to
                ),
            }))
        }
        Ok(_) => {}
    }
    out
}

#[derive(Deserialize)]
pub(super) struct ConvertQuery {
    to_version: Option<i32>,
}

/// `GET /api/jobs/{id}/convert[?to_version=N]` — the dry run (design
/// 7cf202a9 Q1): the verdict and exactly what the move would write,
/// with nothing written. A READ, on the job-read permission, because a
/// cohort move is previewed by running this across the cohort before
/// anyone moves a packet (Q5). `boss job convert --dry-run` is its twin.
pub(super) async fn preview_convert_job<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<ConvertQuery>,
) -> Response {
    let judged = match judge_move(&state, &user, &id, q.to_version, controls::READ_JOB).await {
        Ok(j) => j,
        Err(NoMove::Answer(r)) => return r,
    };
    let obstacles = move_obstacles(&judged);
    let (reprojected, inserted) = judged
        .plan
        .as_ref()
        .map(crate::repin::listed)
        .unwrap_or_default();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "convertible": obstacles.is_empty(),
            "from": judged.from,
            "to": judged.to,
            "obstacles": obstacles,
            "reprojected": reprojected,
            "inserted": inserted,
            "unskipped": judged.plan.as_ref().map(crate::repin::RepinPlan::unskipped).unwrap_or_default(),
        })),
    )
        .into_response()
}

/// `POST /api/jobs/{id}/convert` — move a packet to another version of
/// its protocol, and make the move true of it and on the record.
///
/// THE DOOR IS NARROW ON PURPOSE. `workflow_version` is excluded from
/// `update_job`'s SET list, so no ordinary PUT can re-pin a packet by
/// accident; conversion is an explicit act that must first pass
/// [`crate::protocol_conversion::convertibility_for_packet`]. A refusal
/// returns the obstacles rather than a bare no, because each one names
/// the step it concerns and an operator's next question is always
/// "which step, and what changed".
///
/// WHAT IT WRITES (design 7cf202a9, David 2026-09-23, all five
/// questions accepted as proposed; backlog 4347a1af). Until this car
/// the door moved one column, so a moved packet's steps still read the
/// admission version's text (1e973965). Now, in one transaction
/// ([`crate::repin`]): every step not yet finished is re-projected from
/// the target, every step the target inserts is materialised, completed
/// steps keep the text they ran under (Q2); a `jobs.job.repinned` event
/// and an entry in the packet's reserved `repins` list say from, to,
/// who, and each step moved (Q3).
///
/// WHO. Moving a live packet changes what the registry guarantees about
/// it, so it is the registry owner's act: the caller must hold
/// `publish` on `workflow` — the permission that makes a protocol
/// version live, `platform-admin`'s in the core defaults — as well as
/// the ordinary write on this job (Q4). It was any job writer. Never
/// automatic: nothing calls this on publish (Q5).
pub(super) async fn convert_job<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let want = body
        .get("to_version")
        .and_then(serde_json::Value::as_i64)
        .map(|v| v as i32);
    if let Err(refusal) =
        super::kinds::policy_check(&state, &user, controls::PUBLISH_WORKFLOW).await
    {
        return refusal;
    }
    let judged = match judge_move(&state, &user, &id, want, controls::UPDATE_JOB).await {
        Ok(j) => j,
        Err(NoMove::Answer(r)) => return r,
    };
    let obstacles = move_obstacles(&judged);
    let plan = match (&judged.plan, obstacles.is_empty()) {
        (Ok(plan), true) => plan,
        _ => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "converted": false,
                    "from": judged.from,
                    "to": judged.to,
                    "obstacles": obstacles,
                })),
            )
                .into_response();
        }
    };

    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(judged.existing.partition);
    let record = crate::repin::record(
        plan,
        judged.from,
        judged.to,
        &actor.to_string(),
        stamp.timestamp,
    );
    match state
        .jobs
        .repin_workflow_version_at(&judged.existing.id, judged.to, plan, &record, &stamp)
        .await
    {
        Ok(job) => {
            // An inserted step is born pending; the readiness pass the
            // rest of the packet already had decides whether it is
            // workable now, against the version it was moved to.
            if job.status == JobStatus::Open {
                super::steps::reevaluate_and_persist(&state, &job, &actor).await;
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "converted": true,
                    "from": judged.from,
                    "to": job.workflow_version,
                    "reprojected": record["reprojected"],
                    "inserted": record["inserted"],
                    "unskipped": record["unskipped"],
                })),
            )
                .into_response()
        }
        // The packet finished between the judgement and the write, and
        // the move would have written live rows onto it: refused whole,
        // nothing written (review of 28f3f28a).
        Err(crate::port::JobsError::TerminalJob { status, .. }) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "converted": false,
                "from": judged.from,
                "to": judged.to,
                "obstacles": [{
                    "step": null,
                    "reason": format!(
                        "the packet is {status} — it finished after this move was judged, \
                         and a move that un-skips or inserts a step is written only onto a \
                         packet still walked; nothing was written"
                    ),
                }],
            })),
        )
            .into_response(),
        // A step was written or added between the read this move was judged
        // on and its write — a claim, a completion, a station's admission —
        // so the judgement is of a packet that no longer stands: refused
        // whole, nothing written ([`crate::repin::RepinPlan::stands`]).
        // Running the move again judges the packet as it now is.
        Err(crate::port::JobsError::StepChanged { id }) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "converted": false,
                "from": judged.from,
                "to": judged.to,
                "obstacles": [{
                    "step": id.to_string(),
                    "reason": "this step was written or added after the move read the \
                               packet, so the move was judged on a packet that no longer \
                               stands; nothing was written — run the move again to judge \
                               the packet as it is",
                }],
            })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `GET /api/estate/nodes` — the machines BOSS declares it runs on.
///
/// The estate tables have existed since `144-estate-subjects.sql` and
/// nothing has ever served them, so "what hardware is running" was
/// unanswerable from inside BOSS. Every answer had to be re-derived by
/// shelling into machines, and on 2026-08-30 three separate accounts of
/// the estate — the registry, a prose inventory, and an operator's
/// recollection — were wrong in the same direction because none was
/// connected to the machines (59ef456a).
///
/// Declaring a machine is a change to the tree that converges — since
/// backlog ee368d0c through the batch door below, before that as a
/// schema migration.
///
/// It ASKS POLICY — Read on `estate` — and refuses a caller it does not
/// grant (backlog e5f7b51e). See [`estate_read_refusal`].
pub(super) async fn list_estate_nodes<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if let Some(refused) = estate_read_refusal(&state, &user, "the estate registry").await {
        return refused;
    }
    match state.jobs.list_estate_nodes().await {
        Ok(nodes) => Json(serde_json::json!({ "data": nodes })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `POST /api/estate/nodes/batch` — the tree's estate declaration
/// (backlog ee368d0c). The launcher sends infra/estate/estate.toml's
/// `[[node]]` rows on every pod start; the port inserts
/// new nodes and explicit disk changes (other existing fields stay
/// kept, a role not yet on it is added), leaving one `node.declared`
/// per changed declaration with explicit fields that landed.
/// Until this door the estate reached a database only as a migration,
/// so every fresh OSS database booted with this LAN's seven machines.
///
/// Operator TIER, like the observation door: a caller with no identity
/// must not be able to declare hardware. (`is_trusted` is the same
/// test since it stopped admitting the headerless guest, e84de48e.) The same
/// `validate_estate_node` the file loader runs refuses the whole batch
/// (422, naming the node) on the first bad row.
pub(super) async fn declare_estate_nodes<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Json(batch): Json<crate::port::EstateNodeBatch>,
) -> Response {
    if user.access_tier != boss_policy_client::AccessTier::Operator {
        return (
            StatusCode::FORBIDDEN,
            "the estate declaration door is operator machinery — operator tier required",
        )
            .into_response();
    }
    if let Some(why) = batch
        .nodes
        .iter()
        .find_map(|n| crate::port::validate_estate_node(n).err())
    {
        return (StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
    }
    if let Err(why) = crate::port::validate_estate_node_ids(&batch.nodes) {
        return (StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
    }
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = boss_core::publisher::EventStamp::new("jobs", actor);
    match state.jobs.declare_estate_nodes(&batch.nodes, &stamp).await {
        Ok(out) => Json(out).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Debug, serde::Deserialize, Default)]
pub(super) struct EstateEventsQuery {
    /// Exact-match filter on the payload's top-level `scope`, e.g.
    /// `codebase` or `kubernetes-nodes`. Absent reads every series.
    scope: Option<String>,
    /// One host's series: the payload's `host` stamp, or, on a row with
    /// none (every observation), its first node's `id` (backlog
    /// 111996f5 — see [`crate::port::EventWindow`]).
    host: Option<String>,
    /// Only rows with `timestamp >= since` (RFC 3339).
    since: Option<chrono::DateTime<chrono::Utc>>,
    /// Only rows with `timestamp < until` — the before-cursor: the
    /// oldest timestamp on one page is the `until` of the next. An
    /// instant that does not parse is a 400 from the extractor, never
    /// read as absent, which would answer the newest page instead.
    until: Option<chrono::DateTime<chrono::Utc>>,
    /// Answer only the newest row per distinct value of this payload
    /// key, with `total` counting the groups (backlog 725532ab). One of
    /// [`LATEST_PER_KEYS`]; anything else is a 400, never ignored.
    latest_per: Option<String>,
    limit: Option<i64>,
}

/// The payload keys `?latest_per=` groups by. `host` because compare_host
/// stamps it on every self-scoped comparison (estate_compare.rs) and
/// /it/estate owes every declared host its line. An observation carries
/// NO `host` stamp — its host is its first node's id, the identity
/// compare_host stamps from — so `host` groups by the row's host as
/// `?host=` selects it, not by the bare key (backlog 4579f9b5: this
/// comment said observations were stamped too, and the observations
/// door answered one row for a two-host estate).
/// A key outside this list is refused rather than read: an absent or
/// misspelled key groups every row into one NULL group and answers ONE
/// row, confidently — a wrong target answering instead of erroring.
pub(super) const LATEST_PER_KEYS: &[&str] = &["host"];

/// Rows an estate series read answers when it names no `?limit=`.
/// Deliberately small: a status read wants the newest few, and every
/// in-tree reader that wants more names its limit (backlog 7b709f78 —
/// the doc named only the ceiling, and a reader took it for this).
pub const ESTATE_PAGE_DEFAULT: i64 = 5;

/// The most rows one estate series read answers, whatever `?limit=`
/// asks; `?until=` pages past it (bf362f25).
pub const ESTATE_PAGE_CEILING: i64 = 50;

/// `GET /api/estate/observations` and `/api/estate/comparisons` — the
/// read half of the estate loop's event series (d471a8ce).
///
/// The observe and compare doors above record these as events, and
/// until this pair existed the series was readable only through an
/// in-pod port-forward to the events service: the loop went live on
/// 2026-08-30 with its first observation and comparison recorded, and
/// the two cars that built it had proven arbiters that were SATISFIED
/// yet unprobeable from any exposed surface. These are also the IT
/// page's data source — David has asked repeatedly for the running
/// hardware rendered from the registry, declared beside observed.
///
/// Rows verbatim as recorded: a reader that reshapes its instrument is
/// a second instrument. They were guest-readable like
/// `/api/estate/nodes` until backlog e5f7b51e; each now asks Read on
/// `estate` through [`estate_read_refusal`]. Small default, hard cap —
/// [`ESTATE_PAGE_DEFAULT`] (5) rows when no `?limit=` is named, never
/// more than [`ESTATE_PAGE_CEILING`] (50) whatever it asks, with `total`
/// counting the window either way. This is a status surface, not an
/// export (the events service's export door owns bulk).
///
/// `?scope=` is what makes that small cap honest. One kind carries
/// many series at different cadences, and a page taken across all of
/// them is spent by whichever ticks fastest: measured 2026-09-02, the
/// 50-row ceiling held 49 `kubernetes-nodes` rows and 1 `host` and
/// covered only 04:30Z–17:30Z, so the nightly `codebase` observation
/// could not be read through the one door that serves it. Asking for
/// a scope answers about THAT scope — a ceiling page (`limit=50`) of a
/// nightly series is fifty nights, not half a day.
///
/// `?since=` / `?until=` do the same for TIME (backlog bf362f25). The
/// cap had no way past it: post-mortem 3c3b202c, thirty hours after an
/// incident, found the oldest reachable rows at 2026-09-22T20:52Z
/// (observations) and 2026-09-23T06:50Z (comparisons), with the window
/// it needed behind both — and the rows still in the log, which is
/// append-only (measured through the events tail the same day: every
/// estate row back to the log's first hour, 2026-09-16T23:58Z). The cap
/// stays; `until=` walks past it a page at a time, and `total` counts
/// the window so a reader compares its rows to it rather than taking a
/// full page for the whole answer. Both are in the WHERE clause, beside
/// the scope and before the limit.
///
/// `?latest_per=host` does it for HOSTS (backlog 725532ab). The scope
/// alone was not enough for the host series: forge compares every
/// fifteen minutes and boss-gcp once a day, so measured 2026-09-25
/// `scope=host&limit=50` held 50 of 768 rows, all forge's, and
/// /it/estate had no boss-gcp line for about half of every day. Grouped,
/// the answer is each host's newest row and `total` counts hosts, so
/// one page is the whole answer whenever rows == total.
///
/// `?host=` reads ONE host's series (backlog 111996f5). One row per host
/// was not enough for the estate alarm, which needs a host's last three
/// comparisons: reading `scope=host&limit=20` it held twenty forge rows
/// and none of boss-gcp's, so boss-gcp read below its disk floor three
/// days running and nothing was filed.
pub(super) async fn list_estate_observations<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<EstateEventsQuery>,
) -> Response {
    if let Some(refused) = estate_read_refusal(&state, &user, "the estate observations").await {
        return refused;
    }
    estate_events(&state, crate::events::ESTATE_OBSERVED, &q).await
}

pub(super) async fn list_estate_comparisons<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<EstateEventsQuery>,
) -> Response {
    if let Some(refused) = estate_read_refusal(&state, &user, "the estate comparisons").await {
        return refused;
    }
    estate_events(&state, crate::events::ESTATE_COMPARED, &q).await
}

/// Why the three estate reads refuse `user`, or `None` when policy
/// grants Read on `estate` at scope ALL (backlog e5f7b51e).
///
/// ONE RESOURCE for all three, not `subject` for the registry and
/// `event` for the series as the car first had it: the break-glass
/// session must read the machines during a recovery (DR rule 62dac114
/// allows no new refusal on David's emergency path) and must not gain
/// `subject`, which would widen a door key into a data key. `estate`
/// is granted to exactly the roles that should read it
/// (`boss-policy-client` defaults, pinned there).
///
/// They answered every caller until this — every host's LAN address,
/// its roles and capacity, every disk and unit reading — including one
/// with no identity, which the `/ics` traversal (1d9b7db7) and the LAN
/// machine door (2710c8fc) both deliver. They were the last three rows
/// of the jobs API's PENDING ratchet, held there until every in-tree
/// reader signed (`every_estate_read_is_signed` in boss-testing), since
/// a reader that did not would be answered a refusal it reads as a
/// dark registry.
///
/// The shipped grants decide who reads: platform-admin — David's
/// session, elevated or not, and the dispatcher and conductor —
/// `audit-readonly`, the machine readers' role (a probe, a lint,
/// node-roles.sh), and break-glass, the hardware-key recovery session. A request with no identity (the extractor's `guest`)
/// and the basic visitor — the OSS default guest session — are refused.
/// A guest session on an instance that opts in to the audit read
/// (`BOSS_GUEST_ACCESS=audit`, the playground) carries `audit-readonly`
/// and IS answered: that install chose the full audit read for
/// strangers, and the estate is part of it.
/// A narrower scope is refused too, not answered: no estate row has an
/// owner, team or department a scope could match, so a scoped read
/// would be an empty estate — the wrong-target-answers shape.
pub(super) async fn estate_read_refusal<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    what: &str,
) -> Option<Response> {
    match state.policy.ask(user, controls::READ_ESTATE).await {
        Ok(Decision::Allow {
            scope: boss_policy_client::Scope::All,
        }) => None,
        Ok(Decision::Allow { scope }) => Some(
            (
                StatusCode::FORBIDDEN,
                format!(
                    "reading {what} needs Read at scope all — no estate row has an owner a \
                     narrower scope could match, and this caller holds {scope:?}"
                ),
            )
                .into_response(),
        ),
        Ok(Decision::Deny { reason }) => Some(
            (
                StatusCode::FORBIDDEN,
                format!("reading {what} is refused: {reason}"),
            )
                .into_response(),
        ),
        Err(e) => Some(e.into_response()),
    }
}

async fn estate_events<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    kind: &str,
    q: &EstateEventsQuery,
) -> Response {
    let limit = q
        .limit
        .unwrap_or(ESTATE_PAGE_DEFAULT)
        .clamp(1, ESTATE_PAGE_CEILING);
    if let Some(key) = q.latest_per.as_deref()
        && !LATEST_PER_KEYS.contains(&key)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!(
                    "latest_per={key} is not a key this reader groups by; it groups by: {}",
                    LATEST_PER_KEYS.join(", ")
                )
            })),
        )
            .into_response();
    }
    // The scope, the window and the grouping reach the repository,
    // which pushes them to the WHERE clause. Narrowing the page after it
    // comes back would leave the slow series, the old window, and the
    // daily host exactly as unreadable as they were.
    let window = crate::port::EventWindow {
        scope: q.scope.clone(),
        host: q.host.clone(),
        since: q.since,
        until: q.until,
        latest_per: q.latest_per.clone(),
    };
    match state.jobs.recent_events_by_kind(kind, &window, limit).await {
        Ok(page) => {
            Json(serde_json::json!({ "data": page.rows, "total": page.total })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::{REQUIRED_WIRE_FIELDS, edge_guidance, envelope_problems, job_body_rejection};
    use serde_json::json;

    #[test]
    fn human_view_requirement_uses_the_canonical_declaration() {
        for metadata in [
            json!({"human_only": true}),
            json!({"human_only": " TrUe "}),
            json!({"human_only": false}),
            json!({"human_only": "false"}),
            json!({"human_only": 1}),
            json!({"agent_profile": "builder", "authority_role": "platform-admin"}),
        ] {
            let mut step =
                boss_core::job::Step::new(boss_core::job::JobId::new(), "task", "work", 0);
            step.metadata = metadata;
            step.status = boss_core::job::StepStatus::Ready;
            let row = super::human_required_step(&step);
            assert_eq!(row.is_some(), crate::human_only::declared(&step.metadata));
            if let Some(row) = row {
                assert_eq!(row["human_required"], true);
                assert!(row.get("metadata").is_none());
            }
        }
    }

    fn full_body() -> serde_json::Value {
        json!({
            "kind": "backlog-item",
            "subject": {"id": "bosspipeline", "subject_kind": "custom"},
            "title": "a complete envelope",
            "owner_id": "agent",
            "status": "open",
            "priority": "standard",
            "opened_on": "2026-08-31",
            "tags": [],
            "metadata": {}
        })
    }

    /// THE DRIFT KILLER. The required-field list is only honest while
    /// it matches what serde actually demands of `Job`, so this test
    /// re-derives the demanded set: take a body that deserializes,
    /// remove one key at a time, and record which removals fail with
    /// `missing field`. That set — no more, no less — must be the
    /// const. A field gaining `#[serde(default)]`, or a new required
    /// field, fails HERE instead of resurrecting the guessing loop.
    #[test]
    fn required_wire_fields_are_derived_from_the_job_struct() {
        let body = full_body();
        serde_json::from_value::<boss_core::job::Job>(body.clone())
            .expect("the fixture body must deserialize, or every assertion below is vacuous");

        let mut demanded: Vec<String> = body
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| {
                let mut probe = body.clone();
                probe.as_object_mut().unwrap().remove(*k);
                match serde_json::from_value::<boss_core::job::Job>(probe) {
                    Err(e) => e.to_string().starts_with("missing field"),
                    Ok(_) => false,
                }
            })
            .cloned()
            .collect();
        demanded.sort();

        let mut declared: Vec<String> = REQUIRED_WIRE_FIELDS
            .iter()
            .map(|(f, _)| f.to_string())
            .collect();
        declared.sort();

        assert_eq!(
            declared, demanded,
            "REQUIRED_WIRE_FIELDS drifted from what Job's deserialization demands"
        );
    }

    /// The packet's measured failure: three missing fields cost three
    /// rejected rounds. One 422 must now name all three.
    #[test]
    fn a_body_missing_three_fields_gets_all_three_in_one_422() {
        let mut body = full_body();
        let obj = body.as_object_mut().unwrap();
        obj.remove("owner_id");
        obj.remove("status");
        obj.remove("tags");

        let msg = job_body_rejection(&body, "missing field `owner_id`");
        for f in ["`owner_id`", "`status`", "`tags`"] {
            assert!(msg.contains(f), "422 must name {f}: {msg}");
        }
        assert!(
            msg.contains("3 problem(s)"),
            "serde's duplicate first-field message must not inflate the count: {msg}"
        );
    }

    /// A type mismatch is invisible to the missing-key scan, so
    /// serde's own complaint rides alongside the missing fields
    /// rather than being swallowed.
    #[test]
    fn a_type_error_rides_alongside_missing_fields() {
        let mut body = full_body();
        let obj = body.as_object_mut().unwrap();
        obj.remove("owner_id");
        obj.insert("tags".into(), json!("not-a-list"));

        let serde_msg = "invalid type: string \"not-a-list\", expected a sequence";
        let msg = job_body_rejection(&body, serde_msg);
        assert!(
            msg.contains("`owner_id`"),
            "missing field still named: {msg}"
        );
        assert!(
            msg.contains(serde_msg),
            "the type complaint must survive: {msg}"
        );
        assert!(
            msg.contains("2 problem(s)"),
            "one missing + one type = 2: {msg}"
        );
    }

    /// A complete envelope has nothing to complain about — the happy
    /// path's behavior (201, create) is covered by every HTTP create
    /// test in this crate and is deliberately untouched here.
    #[test]
    fn a_complete_envelope_raises_no_problems() {
        assert!(envelope_problems(&full_body()).is_empty());
    }

    /// An explicit null is as useless to the reader as an absent key,
    /// and is reported the same way.
    #[test]
    fn an_explicit_null_counts_as_missing() {
        let mut body = full_body();
        body.as_object_mut()
            .unwrap()
            .insert("owner_id".into(), json!(null));
        let problems = envelope_problems(&body);
        assert!(
            problems.iter().any(|p| p.contains("`owner_id`")),
            "null owner_id must be reported: {problems:?}"
        );
    }

    /// The guard's own text is the valuable part and must survive
    /// verbatim — an author reads WHICH edge and WHICH id was refused
    /// off this string.
    #[test]
    fn edge_guidance_keeps_the_guards_message_first() {
        let raw = "job edge ship-a-change.backlog_item references unresolvable Job 2c4ae549";
        let out = edge_guidance(raw.to_string());
        assert!(
            out.starts_with(raw),
            "the guard's own text must lead: {out}"
        );
    }

    /// …and a refused `backlog_item` names the free-text escape
    /// hatch. Without it the observed move was to drop the reference
    /// entirely, which is how packets ended up unlinked.
    #[test]
    fn a_refused_backlog_item_names_backlog_text_as_the_alternative() {
        let out = edge_guidance(
            "job edge ship-a-change.backlog_item references unresolvable Job 2c4ae549".to_string(),
        );
        assert!(
            out.contains("backlog_text"),
            "an author who hit the guard needs the alternative named: {out}"
        );
    }

    /// Other edges get no feedback-specific advice bolted on.
    #[test]
    fn an_unrelated_edge_failure_is_passed_through_untouched() {
        let raw = "job edge pr-train.boarded_jobs references unresolvable Job abc";
        assert_eq!(edge_guidance(raw.to_string()), raw);
    }
}
