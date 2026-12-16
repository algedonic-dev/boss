//! Rule registry — D2 of dispatcher-as-event-router.
//!
//! A `Rule` is one TOML row: a name, the topic it listens for, an optional
//! `when` predicate, and an ordered list of side-effect invocations (`do`).
//! The registry holds the parsed rules and answers "which rules match
//! this incoming event."
//!
//! The matching layer is pure: given `(topic, payload)` and a helper
//! table, it returns the rules whose `on_event` topic matches AND whose
//! `when` predicate evaluates true, with each rule's `do` args
//! pre-evaluated to concrete `Value`s. No I/O, no NATS, no handler
//! dispatch — those live in the next pass.

use super::expr::{self, Expr, HelperResolver, Value};
use boss_core::calendar::BusinessCalendar;
// Recurrence moved to boss_core::calendar beside BusinessCalendar
// (design a02b01e0). Re-exported so this module's public API and
// every existing `Cadence::` call site are unchanged.
pub use boss_core::calendar::{Cadence, MAX_POSTPONE_DAYS};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use thiserror::Error;

// ---------------------------------------------------------------------------
// Raw TOML shape — deserializes directly from the registry file
// ---------------------------------------------------------------------------

/// Top-level TOML document: `[[rule]] ...` blocks.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawRegistry {
    #[serde(default, rename = "rule")]
    pub rules: Vec<RawRule>,
}

/// One rule as written in TOML. Strings get parsed into Expr at
/// registry-load time so authoring errors surface up front.
///
/// A rule is triggered EITHER by an incoming event (`on_event`) OR by
/// a schedule (`schedule`) — exactly one of the two. `from_raw`
/// enforces the XOR; a rule with both or neither is a load error.
///
/// CLOSED key set (backlog a2358e7c F3, 2026-09-19): a key a rule file
/// declares and this struct does not read would be dropped in silence,
/// in a registry whose whole purpose is that behaviour lands as DATA
/// rather than as a code path. A misspelled `on_event` reads as a rule
/// with no trigger at all; that is the hole that let `owning_team` be
/// decorative on 64 Workflow bundle rows (F1/F2 of the same sweep).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RawRule {
    pub name: String,
    /// Independent event delivery, not a different handler or authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_lane: Option<String>,
    /// The NATS topic this rule listens for. Mutually exclusive with
    /// `schedule`. Optional so a schedule-triggered rule can omit it;
    /// `from_raw` requires exactly one of `on_event` / `schedule`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_event: Option<String>,
    /// Clock-driven trigger. Mutually exclusive with `on_event`. When
    /// set, the rule fires on sim-day boundaries per the cadence
    /// instead of on a NATS event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<RawSchedule>,
    #[serde(default)]
    pub when: Option<String>,
    #[serde(default, rename = "do")]
    pub do_steps: Vec<RawDoStep>,
    #[serde(default)]
    pub delay: Option<String>,
    #[serde(default = "default_version")]
    pub version: u32,
    /// The id of the standing station this rule runs for (design 3d91184f
    /// D1, backlog 096a4354): data on the rule, never derived per firing,
    /// so "which station runs rule X" has one answer. CONTENT — the row
    /// holds it in `dispatcher_rules.station`, so re-parenting a rule is
    /// one line and a version bump. `None` stands at the root. The
    /// dispatcher reads it only to attribute the rule's firings to its
    /// station's dispatcher row ([`Registry::attributed`], car 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub station: Option<String>,
    /// The standing exemption this rule claims, as the rule file says
    /// it — AUTHORING metadata, read here only so the closed key set
    /// above accepts the field every rule file is required to carry.
    /// Never serialized: the runtime registry is the `dispatcher_rules`
    /// table, whose rows hold no justification, and [`super::seed`]
    /// publishes a `RawRule` into it verbatim. So a row loaded back
    /// from the table has `None` here, and the read surface joins the
    /// live rows against [`authored_why`] instead.
    #[serde(default, skip_serializing)]
    pub why: Option<String>,
}

fn default_version() -> u32 {
    1
}

/// A clock-driven trigger as written in TOML / stored in the DB. The
/// dispatcher fires the rule's `do_steps` on each sim-DAY the cadence
/// selects (postponed onto a business day when a calendar is given) —
/// or, for a sub-day cadence (`hourly`, `every-<n>-minutes`), once per
/// period from the clock tick (schedule_runner's tick path, 2d33e111).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RawSchedule {
    pub cadence: Cadence,
    pub anchor_date: NaiveDate,
    /// Optional business-calendar code (`us-banking`, `us-tax`, …). When
    /// set, the day-firing decision postpones/skips non-business days
    /// per the cadence's density (see [`schedule_fires_on`]). Absent →
    /// every day is a business day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub business_calendar: Option<String>,
}

/// THE day-firing decision: does the schedule `sched` fire on sim-day
/// `day`, given its (optional, already-resolved) business calendar?
///
/// Ported from `boss-sim`'s `PeriodicEngine` business-day logic:
/// - **Dense** cadences (Daily/Weekly/Biweekly) fire iff
///   `cadence.fires_on(anchor, day)` AND (no calendar OR
///   `cal.is_business_day(day)`) — a non-business day is *skipped*.
/// - **Sparse** cadences (Monthly/Quarterly/Annually) fire on `day` iff
///   the nominal (clamped) fire date *postpones* to `day` via
///   `business_day_on_or_after` (walking back up to `MAX_POSTPONE_DAYS`)
///   — a non-business nominal day is *carried forward*, not dropped, so
///   a whole period is never lost. With no calendar, a sparse cadence
///   fires exactly on its nominal day.
///
/// Pure: no I/O, deterministic in `(sched, cal, day)`.
pub fn schedule_fires_on(
    sched: &RawSchedule,
    cal: Option<&BusinessCalendar>,
    day: NaiveDate,
) -> bool {
    // The decision itself lives in boss_core::calendar beside
    // BusinessCalendar (design a02b01e0). This stays as the
    // dispatcher-shaped door onto it, so RawSchedule callers are
    // unchanged and there is still exactly one definition of the math.
    boss_core::calendar::fires_on_with_calendar(sched.cadence, sched.anchor_date, cal, day)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RawDoStep {
    pub handler: String,
    #[serde(default)]
    pub args: HashMap<String, String>,
}

/// Parse the raw TOML rule registry WITHOUT building the runtime Expr
/// trees — the read-only `/api/dispatcher/rules` surface serves the
/// rules verbatim (name, on_event, when, do/args) for the cascade
/// visualization. The runtime dispatch path uses `Registry::from_toml`,
/// which additionally compiles the predicates.
pub fn parse_raw(src: &str) -> Result<RawRegistry, RegistryError> {
    toml::from_str(src).map_err(|e| RegistryError::Toml(e.to_string()))
}

// ---------------------------------------------------------------------------
// The authored registry: a DIRECTORY of one-rule files
// ---------------------------------------------------------------------------
//
// `infra/dispatcher/rules/<rule-name>.toml` — one `[[rule]]`, named for
// its file, carrying the `why` that used to be a sentence next to a
// hand-typed baseline integer in `infra/lint/dispatcher-rules-ratchet.sh`.
//
// It was one file until 2026-09-09, when two rule cars parked in one
// window and the second was left behind on the tail conflict — the exact
// shape CLAUDE.md §9a records for `manifest.txt`, collapsed the same way
// `infra/postgres/schema/` and `infra/platform/workflows/` were: the
// listing IS the definition and every reader derives it independently.
// Adding a rule is dropping a file in; no shared line is touched.

/// The rule files of the registry directory, in the order the loader
/// reads them: every `*.toml` directly inside `dir`, sorted by file name.
/// An empty listing is an error — a registry directory with no rules is a
/// wrong path, not an empty registry.
pub fn rule_files(dir: &Path) -> Result<Vec<PathBuf>, RegistryError> {
    let dir_str = dir.display().to_string();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| RegistryError::RuleFile {
            file: dir_str.clone(),
            reason: e.to_string(),
        })?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("toml"))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(RegistryError::RuleFile {
            file: dir_str,
            reason: "no *.toml rule files in the registry directory".into(),
        });
    }
    Ok(files)
}

/// Parse the rule registry at `path`: the shipped DIRECTORY, or a single
/// TOML file (a tenant's own registry, an inline fixture).
pub fn parse_raw_path(path: impl AsRef<Path>) -> Result<RawRegistry, RegistryError> {
    let path = path.as_ref();
    if path.is_dir() {
        return parse_raw_dir(path);
    }
    let src = read_rule_text(path)?;
    parse_raw(&src)
}

/// Parse a registry directory: every `*.toml` in file-name order, each
/// holding exactly ONE `[[rule]]` named for the file and carrying a
/// non-empty `why`.
pub fn parse_raw_dir(dir: &Path) -> Result<RawRegistry, RegistryError> {
    let mut rules = Vec::new();
    for file in rule_files(dir)? {
        let file_str = file.display().to_string();
        let stem = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let src = read_rule_text(&file)?;
        let parsed = parse_raw(&src).map_err(|e| RegistryError::RuleFile {
            file: file_str.clone(),
            reason: e.to_string(),
        })?;
        let names: Vec<&str> = parsed.rules.iter().map(|r| r.name.as_str()).collect();
        if names != [stem.as_str()] {
            return Err(RegistryError::RuleFile {
                file: file_str,
                reason: format!(
                    "a rule file holds exactly one [[rule]] named after the file \
                     (expected rule `{stem}`, found {names:?})"
                ),
            });
        }
        require_why(&src, &stem, &file_str)?;
        rules.extend(parsed.rules);
    }
    Ok(RawRegistry { rules })
}

/// Parse ONE file holding any number of `[[rule]]` rows, each saying
/// why it exists — a tenant's own registry, `seeds/rules.toml`
/// (backlog 458971ef). The same serde shape and the same `why` check
/// as [`parse_raw_dir`], so the tenant contract is the product file's
/// contract and cannot drift from it (CLAUDE.md §9a); what a directory
/// pins by construction — one name per file — is checked here instead,
/// because two rows under one name would be two rows racing for one
/// active slot. An empty file is zero rules: a tenant with no reactors
/// is a tenant, not a wrong path (the directory reader's refusal is
/// about a DIRECTORY that must not read as empty).
pub fn parse_raw_file(path: &Path) -> Result<RawRegistry, RegistryError> {
    let file_str = path.display().to_string();
    let src = read_rule_text(path)?;
    let parsed = parse_raw(&src).map_err(|e| RegistryError::RuleFile {
        file: file_str.clone(),
        reason: e.to_string(),
    })?;
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for rule in &parsed.rules {
        if !seen.insert(rule.name.as_str()) {
            return Err(RegistryError::RuleFile {
                file: file_str,
                reason: format!(
                    "rule `{}` is declared twice; one name is one rule (bump `version` to \
                     change it)",
                    rule.name
                ),
            });
        }
        require_why(&src, &rule.name, &file_str)?;
    }
    Ok(parsed)
}

/// The `why` guard, ONE definition for the directory and the file
/// reader: rule `name` in `src` (at `file`, for the error) must record
/// a non-empty `why`.
fn require_why(src: &str, name: &str, file: &str) -> Result<(), RegistryError> {
    let why = why_in(src, name).map_err(|reason| RegistryError::RuleFile {
        file: file.to_string(),
        reason,
    })?;
    if why.is_none() {
        return Err(RegistryError::RuleFile {
            file: file.to_string(),
            reason: format!(
                "rule `{name}` has no `why`. A dispatcher rule is a reaction the \
                 protocol definition could not express (protocol-policy-publish.md): \
                 say in a `why = \"\"\"…\"\"\"` field which standing exemption it \
                 claims — timer, external ingress/glue, or cross-protocol reactor — \
                 or declare it in the Workflow definition instead"
            ),
        });
    }
    Ok(())
}

fn read_rule_text(path: &Path) -> Result<String, RegistryError> {
    std::fs::read_to_string(path).map_err(|e| RegistryError::RuleFile {
        file: path.display().to_string(),
        reason: e.to_string(),
    })
}

/// The non-empty `why` a rule file records for rule `stem`, if any.
/// ONE definition of "does this rule say why it exists": `parse_raw_dir`
/// refuses a file without it at the door, and [`authored_why`] maps it
/// for the read surface. Two readers of the same field would be the
/// §9a pair again, one level down — which is what a second, permissive
/// `RuleFileMeta` shape was until 2026-09-19 (backlog a2358e7c F3). It
/// existed because `why` could not sit on [`RawRule`] while that key
/// set was open; closing the set required the field, and the field
/// retired the second parser.
pub fn why_in(src: &str, stem: &str) -> Result<Option<String>, String> {
    let parsed = parse_raw(src).map_err(|e| e.to_string())?;
    Ok(parsed
        .rules
        .iter()
        .find(|r| r.name == stem)
        .and_then(|r| r.why.as_deref())
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(str::to_string))
}

/// The authored justification of every rule in a registry DIRECTORY:
/// `name -> why`.
///
/// This is what lets a reader ask the running system not only WHICH
/// rules it enforces but WHY each one exists — the `dispatcher_rules`
/// table holds no justification (see [`RawRule::why`]), so the read
/// surface joins the live rows against this map and reports
/// `authored: false` for any rule no file records. That gap is the
/// §9a drift: a reaction the system runs that the `why` guard never saw.
///
/// An absent, unreadable or rule-less directory is an ERROR, never an
/// empty map. A reader must be able to tell "no rule records a why"
/// from "I could not read the authored registry" — a wrong target that
/// answers instead of erroring is the mistake CLAUDE.md §Doors is about.
pub fn authored_why(dir: &Path) -> Result<BTreeMap<String, String>, RegistryError> {
    let mut out = BTreeMap::new();
    for file in rule_files(dir)? {
        let stem = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let src = read_rule_text(&file)?;
        let why = why_in(&src, &stem).map_err(|reason| RegistryError::RuleFile {
            file: file.display().to_string(),
            reason,
        })?;
        if let Some(why) = why {
            out.insert(stem, why);
        }
    }
    Ok(out)
}

/// Load the active rules, waiting out an empty table instead of
/// accepting it as final (backlog `823fcb22`, mechanism 2: the
/// one-shot load raced the seed and the runner dead-aired forever —
/// "no rules registered" once at boot, then nothing, ever, while
/// health stayed green). Polls until rules appear or `max_wait`
/// elapses; a genuinely rule-less deployment proceeds empty, but
/// LOUDLY — an error every poll interval and a final one, because a
/// dispatcher with no rules runs zero side effects and should read
/// that way in the journal.
pub async fn wait_for_rules(
    pool: &sqlx::PgPool,
    poll: std::time::Duration,
    max_wait: std::time::Duration,
) -> Result<RawRegistry, RegistryError> {
    let started = std::time::Instant::now();
    loop {
        let raw = load_active_rules(pool).await?;
        if !raw.rules.is_empty() {
            return Ok(raw);
        }
        if started.elapsed() >= max_wait {
            tracing::error!(
                waited_secs = started.elapsed().as_secs(),
                "dispatcher_rules is EMPTY after the boot wait — proceeding with no \
                 rules; every side effect is dead air until rules are seeded and the \
                 dispatcher restarts"
            );
            return Ok(raw);
        }
        tracing::warn!(
            waited_secs = started.elapsed().as_secs(),
            "dispatcher_rules is empty (seed race at boot?) — retrying"
        );
        tokio::time::sleep(poll).await;
    }
}

/// Content fingerprint of the whole `dispatcher_rules` table (backlog
/// `1e576baf`): the binary's reload supervision polls this and
/// rebuilds + rebinds the runners when it moves. Hashes FULL row
/// content ordered by primary key — not a count, because the
/// authoring lifecycle mutates in place (publish retires the prior
/// active version) at an unchanged row count. All statuses hash, so
/// draft → active flips register too.
pub async fn rules_fingerprint(pool: &sqlx::PgPool) -> Result<String, RegistryError> {
    sqlx::query_scalar(
        "SELECT COALESCE(md5(string_agg(concat_ws('|', \
             name, version::text, status, on_event, when_expr, do_steps::text, delay, \
             schedule_cadence, schedule_anchor::text, schedule_calendar, station), \
             '~' ORDER BY name, version)), 'empty') \
         FROM dispatcher_rules",
    )
    .fetch_one(pool)
    .await
    .map_err(|e| RegistryError::Storage(e.to_string()))
}

/// Resolve once `dispatcher_rules` no longer matches `current`,
/// returning the fingerprint it moved to. Polls at `poll`; a
/// transient query error is logged and waited out rather than
/// returned, because the caller is a supervision loop that must
/// outlive a DB blip.
pub async fn rules_changed(
    pool: &sqlx::PgPool,
    current: &str,
    poll: std::time::Duration,
) -> String {
    loop {
        match rules_fingerprint(pool).await {
            Ok(fp) if fp != current => return fp,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "rules_changed: fingerprint poll failed; retrying");
            }
        }
        tokio::time::sleep(poll).await;
    }
}

/// The registry status that means "the dispatcher is enforcing this
/// row" — the one [`load_active_rules`] selects on, and the one the
/// read surface reports per rule. ONE constant, bound into the query
/// below, because a label that could drift from its own filter would
/// tell a reader the system enforces rows it does not (CLAUDE.md §9a).
pub const ENFORCED_STATUS: &str = "active";

/// Load the ACTIVE dispatcher rules from the `dispatcher_rules` registry
/// table into the raw shape. The dispatcher reads this at startup
/// (replacing the legacy rules.toml file read) and `/api/dispatcher/rules`
/// serves it. `do_steps` is stored as JSONB matching `RawDoStep`.
pub async fn load_active_rules(pool: &sqlx::PgPool) -> Result<RawRegistry, RegistryError> {
    let rows: Vec<RuleRow> = sqlx::query_as(&format!(
        "SELECT {RULE_COLUMNS} FROM dispatcher_rules WHERE status = $1 ORDER BY name"
    ))
    .bind(ENFORCED_STATUS)
    .fetch_all(pool)
    .await
    .map_err(|e| RegistryError::Storage(e.to_string()))?;

    let rules = rows
        .into_iter()
        .map(RuleRow::into_raw)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RawRegistry { rules })
}

/// The columns a `dispatcher_rules` row carries a rule's CONTENT in —
/// one list, read by [`load_active_rules`] and by the seed's
/// same-version comparison (`super::seed`, backlog 732c3cf9), so the two
/// cannot disagree about what "the row" is.
pub(crate) const RULE_COLUMNS: &str = "name, delivery_lane, on_event, when_expr, do_steps, delay, version, \
     schedule_cadence, schedule_anchor, schedule_calendar, station";

/// One `dispatcher_rules` row as [`RULE_COLUMNS`] selects it.
#[derive(sqlx::FromRow)]
pub(crate) struct RuleRow {
    pub(crate) name: String,
    delivery_lane: Option<String>,
    // Nullable now: a schedule-triggered rule has no `on_event`.
    on_event: Option<String>,
    when_expr: Option<String>,
    do_steps: serde_json::Value,
    delay: Option<String>,
    pub(crate) version: i32,
    // Clock-trigger columns (all-or-nothing): cadence + anchor are
    // both set for a scheduled rule, both NULL for an event rule.
    schedule_cadence: Option<String>,
    schedule_anchor: Option<NaiveDate>,
    schedule_calendar: Option<String>,
    station: Option<String>,
}

impl RuleRow {
    /// The row in the raw shape a rule FILE parses into, so a row and a
    /// file compare with `==`. `why` is always `None`: a table row
    /// carries no justification.
    pub(crate) fn into_raw(self) -> Result<RawRule, RegistryError> {
        let r = self;
        let do_steps: Vec<RawDoStep> = serde_json::from_value(r.do_steps)
            .map_err(|e| RegistryError::Storage(format!("do_steps parse: {e}")))?;
        // Reassemble the schedule from its columns. cadence + anchor must
        // both be present; an unknown cadence string is a storage error.
        let schedule = match (r.schedule_cadence, r.schedule_anchor) {
            (Some(cadence), Some(anchor_date)) => {
                let cadence = Cadence::parse(&cadence).ok_or_else(|| {
                    RegistryError::Storage(format!(
                        "rule {:?}: unknown schedule_cadence {cadence:?}",
                        r.name
                    ))
                })?;
                Some(RawSchedule {
                    cadence,
                    anchor_date,
                    business_calendar: r.schedule_calendar,
                })
            }
            (None, None) => None,
            _ => {
                return Err(RegistryError::Storage(format!(
                    "rule {:?}: schedule_cadence and schedule_anchor must both be set or both NULL",
                    r.name
                )));
            }
        };
        Ok(RawRule {
            delivery_lane: r.delivery_lane,
            name: r.name,
            on_event: r.on_event,
            schedule,
            when: r.when_expr,
            do_steps,
            delay: r.delay,
            version: r.version as u32,
            station: r.station,
            // A table row carries no justification; the read surface
            // joins it against the authored directory (`authored_why`).
            why: None,
        })
    }
}

// ---------------------------------------------------------------------------
// Parsed shape — what the matcher walks at runtime
// ---------------------------------------------------------------------------

/// What fires a rule: an incoming event matching a topic pattern, or a
/// clock-driven schedule. Exactly one per rule (the XOR is enforced in
/// `Rule::from_raw`).
#[derive(Debug, Clone)]
pub enum Trigger {
    /// NATS event whose subject matches this pattern (today's path).
    Event(TopicPattern),
    /// Sim-day cadence (the new clock-driven path).
    Schedule(Schedule),
}

/// A validated clock-driven trigger — the parsed counterpart of
/// [`RawSchedule`]. `Cadence` already round-trips, so this is just the
/// raw shape carried into the runtime registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub cadence: Cadence,
    pub anchor_date: NaiveDate,
    pub business_calendar: Option<String>,
}

impl Schedule {
    /// The day-firing decision for this schedule (see
    /// [`schedule_fires_on`]).
    pub fn fires_on(&self, cal: Option<&BusinessCalendar>, day: NaiveDate) -> bool {
        schedule_fires_on(
            &RawSchedule {
                cadence: self.cadence,
                anchor_date: self.anchor_date,
                business_calendar: self.business_calendar.clone(),
            },
            cal,
            day,
        )
    }
}

/// A rule with `when` / `args` already parsed into Expr trees. Built once at
/// registry load; runtime cost is just walking the trees.
#[derive(Debug, Clone)]
pub struct Rule {
    pub name: String,
    pub delivery_lane: Option<String>,
    /// What fires this rule — an event topic or a schedule.
    pub trigger: Trigger,
    pub when: Option<Expr>,
    pub do_steps: Vec<DoStep>,
    pub delay: Option<String>,
    pub version: u32,
    /// The standing station this rule runs for, as its row names it
    /// (design 3d91184f D1); `None` stands at the root. Read only to
    /// attribute its firings ([`Registry::attributed`]).
    pub station: Option<String>,
}

impl Rule {
    /// The event topic pattern this rule listens for, or `None` if it is
    /// schedule-triggered. Lets the runner collect NATS subscriptions
    /// without matching on the trigger enum at every call site.
    pub fn event_pattern(&self) -> Option<&TopicPattern> {
        match &self.trigger {
            Trigger::Event(p) => Some(p),
            Trigger::Schedule(_) => None,
        }
    }

    /// The schedule this rule fires on, or `None` if it is
    /// event-triggered.
    pub fn schedule(&self) -> Option<&Schedule> {
        match &self.trigger {
            Trigger::Schedule(s) => Some(s),
            Trigger::Event(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DoStep {
    pub handler: String,
    /// Args evaluate at match time. Each entry's value is an Expr tree;
    /// the matcher returns the evaluated values keyed by the same name.
    pub args: Vec<(String, Expr)>,
}

// ---------------------------------------------------------------------------
// Topic patterns
// ---------------------------------------------------------------------------

/// NATS-style hierarchical topic match. Segments separated by `.`:
/// - `*` matches exactly one segment
/// - `>` matches one or more trailing segments (only allowed at the end)
/// - bareword matches that segment literally
///
/// Example: `step.done.*` matches `step.done.procurement` but not
/// `step.done.procurement.detail`. `step.done.>` matches both.
#[derive(Debug, Clone)]
pub struct TopicPattern {
    raw: String,
    segments: Vec<TopicSegment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TopicSegment {
    Literal(String),
    SingleWildcard,
    TrailingWildcard,
}

impl TopicPattern {
    pub fn parse(raw: &str) -> Result<Self, RegistryError> {
        let segments: Result<Vec<TopicSegment>, RegistryError> = raw
            .split('.')
            .enumerate()
            .map(|(i, seg)| match seg {
                "*" => Ok(TopicSegment::SingleWildcard),
                ">" => Ok(TopicSegment::TrailingWildcard),
                "" => Err(RegistryError::InvalidTopic {
                    topic: raw.to_string(),
                    reason: "empty segment".into(),
                }),
                lit => {
                    // `>` is only legal as the last segment. Catch a `>` in
                    // a literal slot too — `foo.>.bar` isn't allowed.
                    if lit.contains('>') {
                        return Err(RegistryError::InvalidTopic {
                            topic: raw.to_string(),
                            reason: format!("'>' in non-final segment {i}"),
                        });
                    }
                    Ok(TopicSegment::Literal(lit.to_string()))
                }
            })
            .collect();
        let segments = segments?;
        for (i, seg) in segments.iter().enumerate() {
            if seg == &TopicSegment::TrailingWildcard && i != segments.len() - 1 {
                return Err(RegistryError::InvalidTopic {
                    topic: raw.to_string(),
                    reason: "'>' must be the final segment".into(),
                });
            }
        }
        Ok(TopicPattern {
            raw: raw.to_string(),
            segments,
        })
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// True iff `topic` matches this pattern.
    pub fn matches(&self, topic: &str) -> bool {
        let parts: Vec<&str> = topic.split('.').collect();
        let mut i = 0;
        let mut j = 0;
        while i < self.segments.len() {
            match &self.segments[i] {
                TopicSegment::TrailingWildcard => {
                    // Must have at least one remaining segment to match `>`.
                    return j < parts.len();
                }
                TopicSegment::SingleWildcard => {
                    if j >= parts.len() {
                        return false;
                    }
                    i += 1;
                    j += 1;
                }
                TopicSegment::Literal(lit) => {
                    if j >= parts.len() || parts[j] != lit {
                        return false;
                    }
                    i += 1;
                    j += 1;
                }
            }
        }
        // Pattern fully consumed — exact match only if topic is too.
        j == parts.len()
    }
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Registry {
    rules: Vec<Rule>,
    /// Each rule's station's dispatcher row, by rule name (design 3d91184f
    /// D2): filled only by [`Registry::attributed`], so a registry nobody
    /// attributed names no machine for any rule rather than the root.
    executed_by: BTreeMap<String, String>,
}

impl Registry {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_toml(src: &str) -> Result<Self, RegistryError> {
        let raw: RawRegistry =
            toml::from_str(src).map_err(|e| RegistryError::Toml(e.to_string()))?;
        Self::from_raw(raw)
    }

    pub fn from_raw(raw: RawRegistry) -> Result<Self, RegistryError> {
        let mut rules = Vec::with_capacity(raw.rules.len());
        for r in raw.rules {
            rules.push(Rule::from_raw(r)?);
        }
        // Per-name uniqueness — same rule shouldn't be authored twice.
        let mut seen = std::collections::HashSet::new();
        for r in &rules {
            if !seen.insert(r.name.clone()) {
                return Err(RegistryError::DuplicateName(r.name.clone()));
            }
        }
        Ok(Registry {
            rules,
            executed_by: BTreeMap::new(),
        })
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// This registry with every rule attributed to its station's
    /// dispatcher row, read off `stations` and `automations`
    /// ([`super::attribution::executed_by`]), and one line per rule the
    /// walk could not resolve. A rule refused carries NO attribution —
    /// never the root's — so an unread tree or row list leaves every
    /// firing record as it was before design 3d91184f. Attribution only:
    /// nothing a rule's write signs as is read from here (D3).
    pub fn attributed(
        mut self,
        stations: &[boss_jobs::stations::StationSpec],
        automations: &[boss_jobs::agents::automations::AutomationActor],
    ) -> (Self, Vec<String>) {
        let mut refused = Vec::new();
        self.executed_by = self
            .rules
            .iter()
            .filter_map(|r| {
                match super::attribution::executed_by(r.station.as_deref(), stations, automations) {
                    Ok(row) => Some((r.name.clone(), row)),
                    Err(why) => {
                        refused.push(format!("{}: {why}", r.name));
                        None
                    }
                }
            })
            .collect();
        (self, refused)
    }

    /// The dispatcher row `rule`'s firings are attributed to, or `None`
    /// when this registry was not attributed or the rule's walk was
    /// refused.
    pub fn executed_by(&self, rule: &str) -> Option<&str> {
        self.executed_by.get(rule).map(String::as_str)
    }
}

impl Rule {
    pub fn from_raw(r: RawRule) -> Result<Self, RegistryError> {
        if let Some(lane) = &r.delivery_lane
            && (r.on_event.is_none()
                || lane.is_empty()
                || lane.len() > 48
                || !lane
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                || lane == "dispatcher-rules")
        {
            return Err(RegistryError::Storage(format!(
                "rule {:?}: invalid event delivery_lane {:?}",
                r.name, lane
            )));
        }
        // A rule is triggered by EXACTLY ONE of `on_event` / `schedule`.
        let trigger = match (&r.on_event, &r.schedule) {
            (Some(topic), None) => Trigger::Event(TopicPattern::parse(topic)?),
            (None, Some(sched)) => Trigger::Schedule(Schedule {
                cadence: sched.cadence,
                anchor_date: sched.anchor_date,
                business_calendar: sched.business_calendar.clone(),
            }),
            (Some(_), Some(_)) => {
                return Err(RegistryError::AmbiguousTrigger(r.name.clone()));
            }
            (None, None) => {
                return Err(RegistryError::MissingTrigger(r.name.clone()));
            }
        };
        let when = match r.when {
            Some(src) => Some(expr::parse(&src).map_err(|e| RegistryError::BadExpr {
                rule: r.name.clone(),
                location: "when".into(),
                src,
                err: e.to_string(),
            })?),
            None => None,
        };
        let mut do_steps = Vec::with_capacity(r.do_steps.len());
        for ds in r.do_steps {
            let mut parsed_args = Vec::with_capacity(ds.args.len());
            // Sort so the evaluation order is deterministic across runs
            // (HashMap iteration order isn't, and downstream assertions
            // expect stable layout).
            let mut arg_pairs: Vec<(String, String)> = ds.args.into_iter().collect();
            arg_pairs.sort_by(|a, b| a.0.cmp(&b.0));
            for (k, v) in arg_pairs {
                let e = expr::parse(&v).map_err(|e| RegistryError::BadExpr {
                    rule: r.name.clone(),
                    location: format!("do[].args.{k}"),
                    src: v.clone(),
                    err: e.to_string(),
                })?;
                parsed_args.push((k, e));
            }
            do_steps.push(DoStep {
                handler: ds.handler,
                args: parsed_args,
            });
        }
        Ok(Rule {
            name: r.name,
            delivery_lane: r.delivery_lane,
            trigger,
            when,
            do_steps,
            delay: r.delay,
            version: r.version,
            station: r.station,
        })
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("toml parse: {0}")]
    Toml(String),
    #[error("registry storage: {0}")]
    Storage(String),
    #[error("invalid topic {topic:?}: {reason}")]
    InvalidTopic { topic: String, reason: String },
    #[error("rule {rule:?} {location} could not parse {src:?}: {err}")]
    BadExpr {
        rule: String,
        location: String,
        src: String,
        err: String,
    },
    #[error("duplicate rule name {0:?}")]
    DuplicateName(String),
    #[error("rule {rule:?} names unregistered dispatcher handler {handler:?}")]
    UnknownHandler { rule: String, handler: String },
    #[error("rule {0:?} has neither on_event nor schedule (exactly one required)")]
    MissingTrigger(String),
    #[error("rule {0:?} has both on_event and schedule (exactly one allowed)")]
    AmbiguousTrigger(String),
    /// A file in the authored registry directory that cannot be read as
    /// one named, justified rule. Names the FILE, so the author of a
    /// sixty-file registry is not sent to grep for the row.
    #[error("{file}: {reason}")]
    RuleFile { file: String, reason: String },
    /// A name the role resolver would not count as one of the family the
    /// rule signs under (backlog 1a172f43): its writes would resolve to
    /// no registry row. `boss_core::role_of_record::is_family_member`
    /// decides; the message names the actor so the author sees why.
    #[error(
        "rule name {rule:?} is refused: its writes would sign as {family}{rule}, which the role \
         resolver does not recognise as a member of the {family} family — a rule name is \
         `:`-separated segments of letters, digits and `-`, none empty"
    )]
    NotAFamilyMember { rule: String, family: String },
    /// A rule declaring a `delay` (backlog 84a010cb). The field parses
    /// and is stored, but nothing executes it: the matcher drops it and
    /// the runner dispatches at once, so accepting it would publish a
    /// timing claim the system does not keep. Refused until the durable
    /// delayed-admission contract (design f1d66249) is built.
    #[error(
        "rule {rule:?} declares delay {delay:?}, which is refused: no delayed admission is \
         implemented, and the dispatcher would run its handlers immediately on the triggering \
         event (backlog 84a010cb, design f1d66249) — remove the delay"
    )]
    UnsupportedDelay { rule: String, delay: String },
    /// A rule declaring a `delay` the delayed-admission contract would
    /// refuse even once it executes (backlog 84a010cb, car 1 of design
    /// f1d66249's finish line): malformed, zero, signed or overflowing,
    /// or a shape it does not support — periodic, several effects, a
    /// handler other than `jobs.spawn`. Named apart from
    /// [`Self::UnsupportedDelay`] so the author learns the declaration
    /// itself is wrong, not merely early.
    #[error(
        "rule {rule:?} declares delay {delay:?}, which is refused: {reason} (backlog 84a010cb, \
         design f1d66249)"
    )]
    MalformedDelay {
        rule: String,
        delay: String,
        reason: super::delayed::DelayRefusal,
    },
}

// ---------------------------------------------------------------------------
// Matcher
// ---------------------------------------------------------------------------

/// A rule that matched an incoming event, with its handler invocations'
/// args resolved to concrete Values. What the side-effect handler dispatch
/// layer consumes (in the next pass).
#[derive(Debug, Clone)]
pub struct MatchedRule {
    pub rule_name: String,
    pub invocations: Vec<MatchedInvocation>,
}

#[derive(Debug, Clone)]
pub struct MatchedInvocation {
    pub handler: String,
    pub args: Vec<(String, Value)>,
}

/// Walk the registry against an incoming event and return all matched
/// rules with their args evaluated.
///
/// Pure: same inputs → same outputs. Rule iteration order is registry
/// declaration order so audit_log + tests have a stable layout.
pub fn match_event(
    registry: &Registry,
    topic: &str,
    payload: &serde_json::Value,
    helpers: &dyn HelperResolver,
) -> MatchOutcome {
    let ctx = expr::Context { payload, helpers };
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for rule in registry.rules() {
        // Schedule-triggered rules never match an incoming event; the
        // clock-stream task fires them. Skip them here.
        let Some(pattern) = rule.event_pattern() else {
            continue;
        };
        if !pattern.matches(topic) {
            continue;
        }
        // A delayed rule never fires at match time (backlog 84a010cb).
        // `authoring::validate` refuses a `delay`, but an active row is
        // loaded through `Rule::from_raw`, which does not call it — and
        // matching used to drop the delay and hand the runner its
        // handlers on the triggering event. Until the durable admission
        // contract (design f1d66249) executes the delay, refuse the rule
        // loudly here, before its predicate, so nothing fires.
        if let Some(delay) = &rule.delay {
            skipped.push(SkippedRule {
                rule: rule.name.clone(),
                err: MatchError::UnsupportedDelay {
                    rule: rule.name.clone(),
                    delay: delay.clone(),
                },
            });
            continue;
        }
        if let Some(when) = &rule.when {
            let v = match expr::eval(when, &ctx) {
                Ok(v) => v,
                Err(err) => {
                    skipped.push(SkippedRule {
                        rule: rule.name.clone(),
                        err: MatchError::PredicateFailed {
                            rule: rule.name.clone(),
                            err,
                        },
                    });
                    continue;
                }
            };
            match v.as_bool() {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    skipped.push(SkippedRule {
                        rule: rule.name.clone(),
                        err: MatchError::PredicateNotBool {
                            rule: rule.name.clone(),
                            kind: v.kind(),
                        },
                    });
                    continue;
                }
            }
        }
        let mut invocations = Vec::with_capacity(rule.do_steps.len());
        let mut arg_failure = None;
        for ds in &rule.do_steps {
            let mut args = Vec::with_capacity(ds.args.len());
            for (k, expr) in &ds.args {
                match expr::eval(expr, &ctx) {
                    // A spawn arg REQUIRES a concrete value. Since
                    // 7b756357 boss-expr resolves an absent path to
                    // `Value::Absent` (so `when` predicates evaluate
                    // false instead of erroring) — but an arg that
                    // resolved to nothing is the 2026-08-24 incident: a
                    // rule naming `job_id` where the payload carries
                    // `id` would otherwise spawn a job with an absent
                    // subject. Reject it, skip-and-name the rule, and
                    // leave the innocent neighbours on the topic firing.
                    //
                    // The check asks the VALUE, not the variant
                    // (4d53fae2): since the DSL gained list literals an
                    // arg can be `[a, b, c]`, and an element that
                    // resolved to nothing is the same hole one level
                    // down — it would reach the handler as a list with
                    // `absent` in it.
                    Ok(v) if v.has_absent() => {
                        let what = match expr {
                            Expr::Identifier(path) => path.join("."),
                            other => format!("{other:?}"),
                        };
                        arg_failure = Some(MatchError::ArgFailed {
                            rule: rule.name.clone(),
                            handler: ds.handler.clone(),
                            arg: k.clone(),
                            err: expr::EvalError::UnknownIdentifier(what),
                        });
                        break;
                    }
                    Ok(val) => args.push((k.clone(), val)),
                    Err(err) => {
                        arg_failure = Some(MatchError::ArgFailed {
                            rule: rule.name.clone(),
                            handler: ds.handler.clone(),
                            arg: k.clone(),
                            err,
                        });
                        break;
                    }
                }
            }
            if arg_failure.is_some() {
                break;
            }
            invocations.push(MatchedInvocation {
                handler: ds.handler.clone(),
                args,
            });
        }
        if let Some(err) = arg_failure {
            skipped.push(SkippedRule {
                rule: rule.name.clone(),
                err,
            });
            continue;
        }
        out.push(MatchedRule {
            rule_name: rule.name.clone(),
            invocations,
        });
    }
    MatchOutcome {
        matched: out,
        skipped,
    }
}

/// A rule that could not be evaluated for this event, and why.
///
/// Kept rather than discarded: the whole point of isolating these is
/// that they must still be LOUD. A rule that silently stops firing is
/// the silent-orphaning this layer exists to prevent - the isolation
/// changes who pays for the defect, not whether anyone hears about it.
#[derive(Debug)]
pub struct SkippedRule {
    pub rule: String,
    pub err: MatchError,
}

/// The result of matching one event against the registry.
///
/// WHY THIS IS NOT A `Result`. It used to be, and a single malformed
/// rule therefore aborted matching for the ENTIRE topic: `?` on one
/// rule's arg-resolution failure returned before any rule ran, so the
/// caller NAK'd, and every redelivery failed identically until the
/// event dead-lettered. Observed 2026-08-24: rule
/// `spawn-keg-return-on-delivery` referenced `job_id`, which is not in
/// the `jobs.job.closed` payload (the field is `id`), and
/// `expire-signals-on-job-closed`, `jobs-clear-waiting-on` and
/// `resolve-subjob-on-child-job-closed` all stopped processing that
/// event as collateral.
///
/// A malformed rule is a defect in THAT RULE. Its neighbours on the
/// topic did nothing wrong and must still fire.
#[derive(Debug, Default)]
pub struct MatchOutcome {
    pub matched: Vec<MatchedRule>,
    pub skipped: Vec<SkippedRule>,
}

#[derive(Debug, Error)]
pub enum MatchError {
    #[error("rule {rule:?} predicate evaluation failed: {err}")]
    PredicateFailed { rule: String, err: expr::EvalError },
    #[error("rule {rule:?} predicate returned non-bool {kind}")]
    PredicateNotBool { rule: String, kind: &'static str },
    #[error("rule {rule:?} handler {handler:?} arg {arg:?} failed: {err}")]
    ArgFailed {
        rule: String,
        handler: String,
        arg: String,
        err: expr::EvalError,
    },
    /// A rule declaring a `delay` reached the matcher (backlog 84a010cb):
    /// nothing executes the delay yet, so it is refused, never fired.
    #[error(
        "rule {rule:?} declares delay {delay:?}, which nothing executes: refused and not fired \
         (backlog 84a010cb, design f1d66249) — remove the delay"
    )]
    UnsupportedDelay { rule: String, delay: String },
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::super::expr::{HelperResolver, NoHelpers, Value};
    use super::*;
    // Only the tests reach for calendar-day accessors now that the
    // firing math moved to boss_core::calendar; importing it at module
    // scope would be an unused import in the lib build, which the gate
    // treats as an error.
    use chrono::Datelike;
    use serde_json::json;

    /// Date constructor used across the schedule/cadence tests.
    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    // ----- topic patterns -----

    #[test]
    fn topic_literal_match() {
        let p = TopicPattern::parse("step.done.procurement").unwrap();
        assert!(p.matches("step.done.procurement"));
        assert!(!p.matches("step.done.billing"));
        assert!(!p.matches("step.done.procurement.extra"));
    }

    #[test]
    fn topic_single_wildcard() {
        let p = TopicPattern::parse("step.done.*").unwrap();
        assert!(p.matches("step.done.procurement"));
        assert!(p.matches("step.done.billing"));
        assert!(!p.matches("step.done"));
        assert!(!p.matches("step.done.procurement.extra"));
    }

    #[test]
    fn topic_trailing_wildcard() {
        let p = TopicPattern::parse("step.done.>").unwrap();
        assert!(p.matches("step.done.procurement"));
        assert!(p.matches("step.done.procurement.extra"));
        assert!(!p.matches("step.done")); // > requires >=1 trailing
    }

    #[test]
    fn topic_rejects_trailing_in_middle() {
        assert!(matches!(
            TopicPattern::parse("step.>.done"),
            Err(RegistryError::InvalidTopic { .. })
        ));
    }

    #[test]
    fn topic_rejects_empty_segment() {
        assert!(matches!(
            TopicPattern::parse("step..done"),
            Err(RegistryError::InvalidTopic { .. })
        ));
    }

    // ----- registry load -----

    const RESTOCK_RULE_TOML: &str = r#"
[[rule]]
name = "spawn-restock-on-low-inventory"
on_event = "inventory.parts.consumed"
when = "on_hand <= reorder_point AND NOT open_po_exists(part_sku)"
[[rule.do]]
handler = "jobs.spawn"
args = { kind = "\"ingredient-restock\"", subject = "vendor_for(part_sku)" }
"#;

    #[test]
    fn loads_design_doc_canonical_rule() {
        let reg = Registry::from_toml(RESTOCK_RULE_TOML).unwrap();
        assert_eq!(reg.rules().len(), 1);
        let r = &reg.rules()[0];
        assert_eq!(r.name, "spawn-restock-on-low-inventory");
        assert_eq!(
            r.event_pattern().expect("event-triggered").raw(),
            "inventory.parts.consumed"
        );
        assert!(r.when.is_some());
        assert_eq!(r.do_steps.len(), 1);
        assert_eq!(r.do_steps[0].handler, "jobs.spawn");
        assert_eq!(r.do_steps[0].args.len(), 2);
    }

    #[test]
    fn empty_registry_is_legal() {
        let reg = Registry::from_toml("").unwrap();
        assert_eq!(reg.rules().len(), 0);
    }

    #[test]
    fn rejects_malformed_when() {
        let toml = r#"
[[rule]]
name = "bad"
on_event = "x"
when = "a AND"
"#;
        assert!(matches!(
            Registry::from_toml(toml),
            Err(RegistryError::BadExpr { location, .. }) if location == "when"
        ));
    }

    #[test]
    fn rejects_duplicate_name() {
        let toml = r#"
[[rule]]
name = "dupe"
on_event = "x"
[[rule]]
name = "dupe"
on_event = "y"
"#;
        assert!(matches!(
            Registry::from_toml(toml),
            Err(RegistryError::DuplicateName(_))
        ));
    }

    #[test]
    fn args_order_is_deterministic_across_loads() {
        // Same TOML loaded twice — the (alphabetically) sorted arg order
        // must be stable. Catches HashMap iteration drift.
        let toml = r#"
[[rule]]
name = "r"
on_event = "x"
[[rule.do]]
handler = "h"
args = { zebra = "\"z\"", alpha = "\"a\"", mango = "\"m\"" }
"#;
        let r1 = Registry::from_toml(toml).unwrap();
        let r2 = Registry::from_toml(toml).unwrap();
        let keys1: Vec<&String> = r1.rules()[0].do_steps[0]
            .args
            .iter()
            .map(|(k, _)| k)
            .collect();
        let keys2: Vec<&String> = r2.rules()[0].do_steps[0]
            .args
            .iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(keys1, keys2);
        assert_eq!(
            keys1,
            vec![
                &"alpha".to_string(),
                &"mango".to_string(),
                &"zebra".to_string()
            ]
        );
    }

    // ----- matcher -----

    struct MockHelpers;

    impl HelperResolver for MockHelpers {
        fn call(&self, name: &str, args: &[Value]) -> Result<Value, expr::EvalError> {
            match name {
                "open_po_exists" => match args.first() {
                    Some(Value::String(sku)) => Ok(Value::Bool(sku == "PKG-WITH-PO")),
                    _ => Err(expr::EvalError::TypeError {
                        expected: "string",
                        got: "other",
                    }),
                },
                "vendor_for" => match args.first() {
                    Some(Value::String(sku)) => Ok(Value::String(format!("vnd-for-{sku}"))),
                    _ => Err(expr::EvalError::TypeError {
                        expected: "string",
                        got: "other",
                    }),
                },
                _ => Err(expr::EvalError::UnknownHelper(name.to_string())),
            }
        }
    }

    #[test]
    fn matches_canonical_rule_when_predicate_true() {
        let reg = Registry::from_toml(RESTOCK_RULE_TOML).unwrap();
        let payload = json!({
            "part_sku": "PKG-CO2-50LB",
            "on_hand": 10,
            "reorder_point": 20,
        });
        let matched = match_event(&reg, "inventory.parts.consumed", &payload, &MockHelpers).matched;
        assert_eq!(matched.len(), 1);
        let m = &matched[0];
        assert_eq!(m.rule_name, "spawn-restock-on-low-inventory");
        assert_eq!(m.invocations.len(), 1);
        let inv = &m.invocations[0];
        assert_eq!(inv.handler, "jobs.spawn");
        // Args are sorted alphabetically: kind, subject.
        let args: Vec<(&str, &Value)> = inv.args.iter().map(|(k, v)| (k.as_str(), v)).collect();
        assert_eq!(
            args,
            vec![
                ("kind", &Value::String("ingredient-restock".into())),
                ("subject", &Value::String("vnd-for-PKG-CO2-50LB".into())),
            ]
        );
    }

    #[test]
    fn does_not_match_when_predicate_false() {
        let reg = Registry::from_toml(RESTOCK_RULE_TOML).unwrap();
        let payload = json!({
            "part_sku": "PKG-WITH-PO",
            "on_hand": 10,
            "reorder_point": 20,
        });
        let matched = match_event(&reg, "inventory.parts.consumed", &payload, &MockHelpers).matched;
        assert!(matched.is_empty());
    }

    #[test]
    fn does_not_match_different_topic() {
        let reg = Registry::from_toml(RESTOCK_RULE_TOML).unwrap();
        let payload = json!({
            "part_sku": "PKG-CO2-50LB",
            "on_hand": 10,
            "reorder_point": 20,
        });
        let matched = match_event(&reg, "step.done.procurement", &payload, &MockHelpers).matched;
        assert!(matched.is_empty());
    }

    #[test]
    fn matches_wildcard_topic() {
        let toml = r#"
[[rule]]
name = "log-every-step-done"
on_event = "step.done.*"
[[rule.do]]
handler = "audit.log"
"#;
        let reg = Registry::from_toml(toml).unwrap();
        let payload = json!({});
        assert_eq!(
            match_event(&reg, "step.done.procurement", &payload, &NoHelpers)
                .matched
                .len(),
            1
        );
        assert_eq!(
            match_event(&reg, "step.done.billing", &payload, &NoHelpers)
                .matched
                .len(),
            1
        );
        assert_eq!(
            match_event(&reg, "step.opened", &payload, &NoHelpers)
                .matched
                .len(),
            0
        );
    }

    #[test]
    fn multiple_rules_match_independently() {
        let toml = r#"
[[rule]]
name = "r1"
on_event = "step.done.procurement"
[[rule.do]]
handler = "h1"
[[rule]]
name = "r2"
on_event = "step.done.>"
[[rule.do]]
handler = "h2"
"#;
        let reg = Registry::from_toml(toml).unwrap();
        let payload = json!({});
        let matched = match_event(&reg, "step.done.procurement", &payload, &NoHelpers).matched;
        assert_eq!(matched.len(), 2);
        assert_eq!(matched[0].rule_name, "r1");
        assert_eq!(matched[1].rule_name, "r2");
    }

    #[test]
    fn iteration_order_is_registry_declaration_order() {
        let toml = r#"
[[rule]]
name = "second"
on_event = "x"
[[rule.do]]
handler = "h"
[[rule]]
name = "first"
on_event = "x"
[[rule.do]]
handler = "h"
"#;
        let reg = Registry::from_toml(toml).unwrap();
        let matched = match_event(&reg, "x", &json!({}), &NoHelpers).matched;
        // Declaration order: "second" then "first".
        assert_eq!(matched[0].rule_name, "second");
        assert_eq!(matched[1].rule_name, "first");
    }

    #[test]
    fn predicate_non_bool_is_match_error() {
        let toml = r#"
[[rule]]
name = "weird"
on_event = "x"
when = "42"
[[rule.do]]
handler = "h"
"#;
        let reg = Registry::from_toml(toml).unwrap();
        // A non-boolean predicate no longer aborts the topic: the rule
        // is skipped and reported, and matching continues.
        let outcome = match_event(&reg, "x", &json!({}), &NoHelpers);
        assert!(outcome.matched.is_empty());
        assert!(matches!(
            outcome.skipped.as_slice(),
            [SkippedRule {
                err: MatchError::PredicateNotBool { .. },
                ..
            }]
        ));
    }

    #[test]
    fn a_rule_with_an_unresolvable_arg_does_not_take_the_topic_with_it() {
        // The 2026-08-24 incident, as a test. `spawn-keg-return` names
        // `job_id`, which the payload does not carry - the field is
        // `id`. Before isolation this returned Err from match_event, so
        // NOTHING on the topic fired and the event dead-lettered after
        // eight redeliveries that could never have succeeded.
        let toml = r#"
[[rule]]
name = "spawn-keg-return"
on_event = "jobs.job.closed"
[[rule.do]]
handler = "jobs.spawn"
args = { subject = "job_id" }

[[rule]]
name = "expire-signals"
on_event = "jobs.job.closed"
[[rule.do]]
handler = "audit.log"
args = { subject = "id" }
"#;
        let reg = Registry::from_toml(toml).unwrap();
        let payload = json!({"id": "job-1", "kind": "wholesale-keg-order"});
        let outcome = match_event(&reg, "jobs.job.closed", &payload, &NoHelpers);

        // The innocent neighbour still fires.
        assert_eq!(outcome.matched.len(), 1);
        assert_eq!(outcome.matched[0].rule_name, "expire-signals");

        // The broken rule is skipped and NAMED - isolation must not
        // mean silence, or a rule that quietly stops firing becomes the
        // silent orphaning this layer exists to prevent.
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(outcome.skipped[0].rule, "spawn-keg-return");
        assert!(matches!(
            outcome.skipped[0].err,
            MatchError::ArgFailed { .. }
        ));
    }

    #[test]
    fn an_args_list_reaches_the_handler_whole() {
        // 4d53fae2: an ops-request is a verb plus an args LIST, and
        // until the DSL had a list literal a rule could not file one
        // — which is why `ops.file_tag_release` was written as code.
        // Elements mix constants and payload identifiers.
        let toml = r#"
[[rule]]
name = "file-tag-release"
on_event = "step.ready.task"
[[rule.do]]
handler = "jobs.spawn"
args = { kind = "\"ops-request\"", subject_kind = "\"custom\"", subject = "\"forge\"", "metadata.args" = "[\"tag-release\", workflow_kind, job_id]" }
"#;
        let reg = Registry::from_toml(toml).unwrap();
        let payload = json!({"job_id": "pkt-1", "workflow_kind": "cut-a-release"});
        let outcome = match_event(&reg, "step.ready.task", &payload, &NoHelpers);
        assert_eq!(outcome.skipped.len(), 0, "{:?}", outcome.skipped);
        assert_eq!(outcome.matched.len(), 1);
        let args = &outcome.matched[0].invocations[0].args;
        let list = args
            .iter()
            .find(|(k, _)| k == "metadata.args")
            .map(|(_, v)| v)
            .expect("the args list reaches the handler");
        assert_eq!(
            *list,
            Value::List(vec![
                Value::String("tag-release".into()),
                Value::String("cut-a-release".into()),
                Value::String("pkt-1".into()),
            ])
        );
    }

    #[test]
    fn an_args_list_with_an_unresolvable_element_skips_and_names_the_rule() {
        // The same defect as the 2026-08-24 incident, one level down:
        // an arg that resolved to nothing must not reach a handler and
        // spawn a Job with a hole in it. A list is checked through, so
        // the hole cannot hide inside one.
        let toml = r#"
[[rule]]
name = "file-tag-release"
on_event = "step.ready.task"
[[rule.do]]
handler = "jobs.spawn"
args = { "metadata.args" = "[\"tag-release\", version]" }
"#;
        let reg = Registry::from_toml(toml).unwrap();
        let payload = json!({"job_id": "pkt-1"});
        let outcome = match_event(&reg, "step.ready.task", &payload, &NoHelpers);
        assert_eq!(outcome.matched.len(), 0);
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(outcome.skipped[0].rule, "file-tag-release");
        assert!(matches!(
            outcome.skipped[0].err,
            MatchError::ArgFailed { .. }
        ));
    }

    // ----- schedule trigger: load + XOR validation -----

    #[test]
    fn loads_schedule_rule_from_toml() {
        let toml = r#"
[[rule]]
name = "daily-bank-sweep"
[rule.schedule]
cadence = "daily"
anchor_date = "2026-04-27"
business_calendar = "us-banking"
[[rule.do]]
handler = "jobs.spawn"
args = { kind = "\"bank-sweep\"", subject_kind = "\"account\"", subject = "\"acct-ops\"" }
"#;
        let reg = Registry::from_toml(toml).unwrap();
        assert_eq!(reg.rules().len(), 1);
        let r = &reg.rules()[0];
        assert!(r.event_pattern().is_none(), "schedule rule has no topic");
        let sched = r.schedule().expect("schedule-triggered");
        assert_eq!(sched.cadence, Cadence::Daily);
        assert_eq!(sched.anchor_date, d(2026, 4, 27));
        assert_eq!(sched.business_calendar.as_deref(), Some("us-banking"));
    }

    #[test]
    fn schedule_rule_without_calendar_loads() {
        let toml = r#"
[[rule]]
name = "monthly-close"
[rule.schedule]
cadence = "monthly"
anchor_date = "2026-01-31"
[[rule.do]]
handler = "h"
"#;
        let reg = Registry::from_toml(toml).unwrap();
        let sched = reg.rules()[0].schedule().unwrap();
        assert_eq!(sched.cadence, Cadence::Monthly);
        assert_eq!(sched.business_calendar, None);
    }

    #[test]
    fn rejects_rule_with_both_on_event_and_schedule() {
        let toml = r#"
[[rule]]
name = "ambiguous"
on_event = "x"
[rule.schedule]
cadence = "daily"
anchor_date = "2026-01-01"
[[rule.do]]
handler = "h"
"#;
        assert!(matches!(
            Registry::from_toml(toml),
            Err(RegistryError::AmbiguousTrigger(_))
        ));
    }

    #[test]
    fn rejects_rule_with_neither_trigger() {
        let toml = r#"
[[rule]]
name = "untriggered"
[[rule.do]]
handler = "h"
"#;
        assert!(matches!(
            Registry::from_toml(toml),
            Err(RegistryError::MissingTrigger(_))
        ));
    }

    #[test]
    fn schedule_rule_serializes_without_on_event() {
        // The seed-matches-toml drift guard compares serialized RawRule
        // structurally — a schedule rule must omit `on_event` and carry
        // `schedule`, an event rule the reverse. Guard both shapes.
        let raw_sched = RawRule {
            delivery_lane: None,
            name: "s".into(),
            on_event: None,
            schedule: Some(RawSchedule {
                cadence: Cadence::Weekly,
                anchor_date: d(2026, 4, 27),
                business_calendar: None,
            }),
            when: None,
            do_steps: vec![],
            delay: None,
            version: 1,
            station: None,
            why: None,
        };
        let v = serde_json::to_value(&raw_sched).unwrap();
        assert!(v.get("on_event").is_none(), "schedule rule omits on_event");
        assert_eq!(v["schedule"]["cadence"], "weekly");

        let raw_event = RawRule {
            delivery_lane: None,
            name: "e".into(),
            on_event: Some("step.done.x".into()),
            schedule: None,
            when: None,
            do_steps: vec![],
            delay: None,
            version: 1,
            station: None,
            why: None,
        };
        let v = serde_json::to_value(&raw_event).unwrap();
        assert_eq!(v["on_event"], "step.done.x");
        assert!(v.get("schedule").is_none(), "event rule omits schedule");
    }

    #[test]
    fn schedule_rules_have_no_event_subscription() {
        // A schedule rule must not pull a NATS subscription — the runner
        // would otherwise subscribe to a bogus topic.
        let toml = r#"
[[rule]]
name = "sched"
[rule.schedule]
cadence = "daily"
anchor_date = "2026-01-01"
[[rule.do]]
handler = "h"
"#;
        let reg = Registry::from_toml(toml).unwrap();
        assert!(reg.rules()[0].event_pattern().is_none());
        // match_event ignores it entirely.
        assert!(
            match_event(&reg, "anything.at.all", &json!({}), &NoHelpers)
                .matched
                .is_empty()
        );
    }

    // ----- Cadence::fires_on — ported from boss-sim periodic.rs -----

    #[test]
    fn daily_fires_every_day_at_or_after_anchor() {
        let anchor = d(2026, 4, 27);
        for offset in -3..30 {
            let day = anchor + chrono::Duration::days(offset);
            assert_eq!(
                Cadence::Daily.fires_on(anchor, day),
                offset >= 0,
                "Daily firing wrong on offset {offset}"
            );
        }
    }

    #[test]
    fn weekly_fires_only_on_anchor_weekday() {
        let anchor = d(2026, 4, 27); // Monday
        for offset in 0..21 {
            let day = anchor + chrono::Duration::days(offset);
            let expected = day.weekday() == chrono::Weekday::Mon;
            assert_eq!(Cadence::Weekly.fires_on(anchor, day), expected);
        }
    }

    #[test]
    fn biweekly_fires_every_other_anchor_weekday() {
        let anchor = d(2026, 4, 27); // Monday
        assert!(Cadence::Biweekly.fires_on(anchor, anchor));
        assert!(!Cadence::Biweekly.fires_on(anchor, anchor + chrono::Duration::days(7)));
        assert!(Cadence::Biweekly.fires_on(anchor, anchor + chrono::Duration::days(14)));
        assert!(!Cadence::Biweekly.fires_on(anchor, anchor + chrono::Duration::days(21)));
    }

    #[test]
    fn monthly_fires_on_day_of_month() {
        let anchor = d(2026, 4, 15);
        assert!(Cadence::Monthly.fires_on(anchor, d(2026, 4, 15)));
        assert!(Cadence::Monthly.fires_on(anchor, d(2026, 5, 15)));
        assert!(Cadence::Monthly.fires_on(anchor, d(2026, 12, 15)));
        assert!(!Cadence::Monthly.fires_on(anchor, d(2026, 5, 14)));
        assert!(!Cadence::Monthly.fires_on(anchor, d(2026, 5, 16)));
    }

    #[test]
    fn quarterly_fires_every_three_months_with_month_end_clamp() {
        let anchor = d(2026, 1, 31);
        assert!(Cadence::Quarterly.fires_on(anchor, d(2026, 1, 31)));
        // April has no 31st → a day-31 anchor CLAMPS to Apr 30.
        assert!(Cadence::Quarterly.fires_on(anchor, d(2026, 4, 30)));
        assert!(!Cadence::Quarterly.fires_on(anchor, d(2026, 4, 29)));
        assert!(Cadence::Quarterly.fires_on(anchor, d(2026, 7, 31)));
        assert!(Cadence::Quarterly.fires_on(anchor, d(2026, 10, 31)));
        assert!(Cadence::Quarterly.fires_on(anchor, d(2027, 1, 31)));
        assert!(!Cadence::Quarterly.fires_on(anchor, d(2026, 5, 31)));
    }

    #[test]
    fn annually_fires_on_anniversary() {
        let anchor = d(2024, 7, 4);
        assert!(Cadence::Annually.fires_on(anchor, d(2024, 7, 4)));
        assert!(Cadence::Annually.fires_on(anchor, d(2025, 7, 4)));
        assert!(Cadence::Annually.fires_on(anchor, d(2030, 7, 4)));
        assert!(!Cadence::Annually.fires_on(anchor, d(2025, 7, 5)));
    }

    #[test]
    fn is_coarse_classifies_sparse_cadences() {
        assert!(Cadence::Monthly.is_coarse());
        assert!(Cadence::Quarterly.is_coarse());
        assert!(Cadence::Annually.is_coarse());
        assert!(!Cadence::Daily.is_coarse());
        assert!(!Cadence::Weekly.is_coarse());
        assert!(!Cadence::Biweekly.is_coarse());
    }

    // ----- schedule_fires_on — the day-firing decision -----

    /// A weekday-only calendar (Sat+Sun off) with a couple of holidays,
    /// mirroring the kind of calendar boss-calendar seeds.
    fn weekdays_cal() -> BusinessCalendar {
        BusinessCalendar::new("weekdays-only", "Weekdays Only").with_closed([
            d(2026, 5, 25), // a Monday "holiday"
            d(2026, 7, 3),  // a Friday "holiday"
        ])
    }

    fn sched(cadence: Cadence, anchor: NaiveDate, cal: Option<&str>) -> RawSchedule {
        RawSchedule {
            cadence,
            anchor_date: anchor,
            business_calendar: cal.map(String::from),
        }
    }

    #[test]
    fn dense_no_calendar_fires_on_nominal() {
        // Daily with no calendar fires every day on/after the anchor,
        // weekends included.
        let s = sched(Cadence::Daily, d(2026, 4, 27), None);
        assert!(schedule_fires_on(&s, None, d(2026, 4, 27)));
        assert!(schedule_fires_on(&s, None, d(2026, 5, 2))); // Saturday — fires
        assert!(!schedule_fires_on(&s, None, d(2026, 4, 26))); // before anchor
    }

    #[test]
    fn dense_with_calendar_skips_weekend_and_holiday() {
        let cal = weekdays_cal();
        let s = sched(Cadence::Daily, d(2026, 4, 27), Some("weekdays-only"));
        // Monday: fires.
        assert!(schedule_fires_on(&s, Some(&cal), d(2026, 4, 27)));
        // Saturday/Sunday: SKIPPED (not postponed) for dense cadences.
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 5, 2)));
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 5, 3)));
        // Holiday Monday 2026-05-25: skipped; no make-up on the 26th
        // (Daily already fires the 26th on its own).
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 5, 25)));
        assert!(schedule_fires_on(&s, Some(&cal), d(2026, 5, 26)));
    }

    #[test]
    fn dense_weekly_skips_when_anchor_weekday_is_holiday() {
        // Weekly anchored on Monday; the holiday Monday is skipped with
        // NO make-up (dense semantics) — "every Monday" means Monday.
        let cal = weekdays_cal();
        let s = sched(Cadence::Weekly, d(2026, 4, 27), Some("weekdays-only")); // Mon
        assert!(schedule_fires_on(&s, Some(&cal), d(2026, 5, 18))); // a normal Mon
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 5, 25))); // holiday Mon — skipped
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 5, 26))); // Tue — no make-up
    }

    #[test]
    fn sparse_no_calendar_fires_exactly_on_nominal() {
        // Monthly with no calendar: nominal day only, weekend or not.
        let s = sched(Cadence::Monthly, d(2026, 1, 31), None);
        assert!(schedule_fires_on(&s, None, d(2026, 1, 31)));
        assert!(schedule_fires_on(&s, None, d(2026, 4, 30))); // clamped
        assert!(!schedule_fires_on(&s, None, d(2026, 2, 2)));
    }

    #[test]
    fn sparse_postpones_off_weekend() {
        // Quarterly day-31 on a weekday-only calendar. 2026-01-31 is a
        // Saturday, so the Jan-quarter fire carries forward to Monday
        // 2026-02-02 — not dropped for the whole quarter.
        let cal = weekdays_cal();
        let s = sched(Cadence::Quarterly, d(2024, 1, 31), Some("weekdays-only"));
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 1, 31))); // Sat — nominal
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 2, 1))); // Sun
        assert!(schedule_fires_on(&s, Some(&cal), d(2026, 2, 2))); // Mon — postponed
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 2, 3))); // Tue — no double-fire
        // A weekday nominal fires on the day itself (2025-07-31 is a Thu).
        assert!(schedule_fires_on(&s, Some(&cal), d(2025, 7, 31)));
        // The clamped April nominal fires (2025-04-30 is a Wed).
        assert!(schedule_fires_on(&s, Some(&cal), d(2025, 4, 30)));
        // A plain non-nominal business day never fires.
        assert!(!schedule_fires_on(&s, Some(&cal), d(2025, 6, 16)));
    }

    #[test]
    fn sparse_postpones_off_holiday() {
        // Annually anchored on 2026-07-03 (a Friday) which IS a holiday
        // on the cal → postpones to the next business day, Monday 07-06
        // (Sat 07-04 + Sun 07-05 are weekend).
        let cal = weekdays_cal();
        let s = sched(Cadence::Annually, d(2026, 7, 3), Some("weekdays-only"));
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 7, 3))); // holiday Fri
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 7, 4))); // Sat
        assert!(!schedule_fires_on(&s, Some(&cal), d(2026, 7, 5))); // Sun
        assert!(schedule_fires_on(&s, Some(&cal), d(2026, 7, 6))); // Mon — postponed
    }

    #[test]
    fn schedule_method_matches_free_fn() {
        let cal = weekdays_cal();
        let s = Schedule {
            cadence: Cadence::Quarterly,
            anchor_date: d(2024, 1, 31),
            business_calendar: Some("weekdays-only".into()),
        };
        assert!(s.fires_on(Some(&cal), d(2026, 2, 2)));
        assert!(!s.fires_on(Some(&cal), d(2026, 1, 31)));
    }

    // ----- the rule registry DIRECTORY -----
    //
    // One file per rule (CLAUDE.md §9a): adding a rule is dropping a
    // file in, so two rule cars touch no shared line. The same collapse
    // `infra/postgres/schema/` and `infra/platform/workflows/` already
    // had.

    fn rule_file(name: &str, why: &str) -> String {
        format!(
            "[[rule]]\nname = \"{name}\"\nwhy = \"\"\"\n{why}\n\"\"\"\non_event = \"x.y\"\n[[rule.do]]\nhandler = \"noop\"\n"
        )
    }

    /// A directory is the registry: every `*.toml` in it, read in
    /// file-name order regardless of the order they were written.
    /// Anything that is not a rule file (a README) is ignored.
    #[test]
    fn a_rule_directory_loads_its_files_in_name_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("zeta.toml"), rule_file("zeta", "a timer")).unwrap();
        std::fs::write(dir.path().join("alpha.toml"), rule_file("alpha", "a timer")).unwrap();
        std::fs::write(dir.path().join("README.md"), "# not a rule file\n").unwrap();
        let raw = parse_raw_path(dir.path()).expect("directory loads");
        let names: Vec<&str> = raw.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "zeta"]);
        let files = rule_files(dir.path()).unwrap();
        let stems: Vec<_> = files
            .iter()
            .map(|f| f.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(stems, vec!["alpha.toml", "zeta.toml"]);
    }

    /// The file name IS the rule list. A file named for a rule it does
    /// not hold, or holding two, is refused by name — read wrong, it
    /// would carry a reaction nobody can find by `ls`.
    #[test]
    fn a_rule_file_must_hold_exactly_the_rule_it_is_named_for() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("liar.toml"), rule_file("truth", "a timer")).unwrap();
        let e = parse_raw_path(dir.path()).unwrap_err().to_string();
        assert!(e.contains("liar.toml"), "{e}");
        assert!(e.contains("expected rule `liar`"), "{e}");
        assert!(e.contains("truth"), "{e}");

        let dir = tempfile::tempdir().unwrap();
        let two = format!(
            "{}{}",
            rule_file("pair", "a timer"),
            rule_file("other", "a timer")
        );
        std::fs::write(dir.path().join("pair.toml"), two).unwrap();
        let e = parse_raw_path(dir.path()).unwrap_err().to_string();
        assert!(
            e.contains("pair.toml") && e.contains("exactly one [[rule]]"),
            "{e}"
        );
    }

    /// THE RATCHET'S SURVIVING PROPERTY. The old ratchet was a
    /// hand-typed integer whose bump forced a sentence saying why a
    /// reaction could not be a protocol consequence. The integer was a
    /// contended tail line; the justification was the point. It now
    /// lives per rule, in the rule's own file, and a rule file without
    /// one does not load.
    #[test]
    fn a_rule_file_must_say_why_the_rule_exists() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mute.toml"),
            "[[rule]]\nname = \"mute\"\non_event = \"x.y\"\n[[rule.do]]\nhandler = \"noop\"\n",
        )
        .unwrap();
        let e = parse_raw_path(dir.path()).unwrap_err().to_string();
        assert!(e.contains("mute.toml"), "{e}");
        assert!(e.contains("why"), "{e}");

        // Present but empty is the same as absent — a `why = ""` would
        // satisfy a grep and say nothing.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("blank.toml"), rule_file("blank", "   ")).unwrap();
        let e = parse_raw_path(dir.path()).unwrap_err().to_string();
        assert!(e.contains("blank.toml") && e.contains("why"), "{e}");
    }

    /// A TENANT'S REGISTRY IS ONE FILE OF MANY RULES (backlog 458971ef):
    /// `seeds/rules.toml`, in the product file's own `[[rule]]` shape,
    /// read by the SAME serde shape and the SAME `why` check as the
    /// product's directory — one parser, so the contract cannot drift
    /// from the product's (CLAUDE.md §9a). What differs is only what a
    /// directory pins by construction: a rule is named in the file
    /// rather than by it, so names must be unique, and every rule
    /// still says why it exists. An empty file is zero rules, not an
    /// error — a tenant with no reactors is a tenant, not a typo.
    #[test]
    fn a_rule_file_of_many_rules_loads_each_with_its_why() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.toml");
        std::fs::write(
            &path,
            format!(
                "{}{}",
                rule_file(
                    "complete-site-live-on-converge-closed",
                    "a cross-protocol reactor"
                ),
                rule_file("thank-a-sponsor-on-sponsored", "external glue")
            ),
        )
        .unwrap();
        let raw = parse_raw_file(&path).expect("a multi-rule file loads");
        let names: Vec<&str> = raw.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "complete-site-live-on-converge-closed",
                "thank-a-sponsor-on-sponsored"
            ]
        );

        std::fs::write(&path, "# no reactors yet\n").unwrap();
        assert!(parse_raw_file(&path).unwrap().rules.is_empty());

        // The why guard, per rule and by name.
        std::fs::write(
            &path,
            format!(
                "{}[[rule]]\nname = \"mute\"\non_event = \"x.y\"\n[[rule.do]]\nhandler = \"noop\"\n",
                rule_file("said", "a timer")
            ),
        )
        .unwrap();
        let e = parse_raw_file(&path).unwrap_err().to_string();
        assert!(
            e.contains("rules.toml") && e.contains("`mute`") && e.contains("why"),
            "{e}"
        );

        // Two rules under one name would be two rows racing for one
        // active slot; refused by name.
        std::fs::write(
            &path,
            format!(
                "{}{}",
                rule_file("twin", "a timer"),
                rule_file("twin", "a timer")
            ),
        )
        .unwrap();
        let e = parse_raw_file(&path).unwrap_err().to_string();
        assert!(e.contains("`twin`") && e.contains("twice"), "{e}");
    }

    /// A registry directory with no rule files is a wrong path, not an
    /// empty registry — a reader must not report "no rules" over a typo.
    #[test]
    fn an_empty_rule_directory_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "# nothing here\n").unwrap();
        let e = parse_raw_path(dir.path()).unwrap_err().to_string();
        assert!(e.contains("no *.toml rule files"), "{e}");
    }

    /// The read surface has to answer "and why" — and the runtime
    /// registry row holds no justification, so the authored directory
    /// is where `why` comes from: `name -> why`.
    #[test]
    fn authored_why_maps_each_rule_to_its_justification() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("sweep.toml"),
            rule_file("sweep", "a timer: no packet causes a day passing"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("glue.toml"),
            rule_file("glue", "external glue: the effect lives outside"),
        )
        .unwrap();
        std::fs::write(dir.path().join("README.md"), "# not a rule\n").unwrap();

        let why = authored_why(dir.path()).unwrap();
        assert_eq!(why.len(), 2, "{why:?}");
        assert!(why["sweep"].contains("a timer"), "{why:?}");
        assert!(why["glue"].contains("external glue"), "{why:?}");
    }

    /// A wrong target must ERROR, not answer (CLAUDE.md §Doors). An
    /// absent or rule-less directory answering an empty map would read
    /// on the wire as "no rule records a why" — well-formed, confident
    /// and wrong, which is the failure this whole surface exists to
    /// make impossible.
    #[test]
    fn authored_why_errors_rather_than_answering_empty() {
        assert!(
            authored_why(Path::new("/nonexistent/dispatcher/rules")).is_err(),
            "an absent directory answered instead of erroring"
        );

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "# nothing here\n").unwrap();
        let e = authored_why(dir.path()).unwrap_err().to_string();
        assert!(e.contains("no *.toml rule files"), "{e}");
    }

    /// The status the read surface REPORTS and the status the query
    /// SELECTS are one fact, so they are one constant (CLAUDE.md §9a)
    /// — a label that could drift from its own filter would tell a
    /// reader the system enforces rows it does not.
    #[test]
    fn the_enforced_status_is_the_one_the_query_selects() {
        assert_eq!(ENFORCED_STATUS, "active");
    }

    /// A rule-file key the loader does not read is a declaration that
    /// reaches no mechanism — the same hole that let `owning_team` be
    /// decorative on 64 Workflow bundle rows (backlog a2358e7c, F1/F2;
    /// this is F3). A registry whose whole point is that behaviour
    /// lands as DATA cannot drop a key in silence: a misspelled
    /// `on_event` would read as a schedule-less, event-less rule, and
    /// a misspelled `handler` arg as a handler called with nothing.
    #[test]
    fn a_rule_key_the_loader_does_not_read_is_refused() {
        let unknown_on_rule = "[[rule]]\nname = \"typo\"\nwhy = \"\"\"a timer\"\"\"\n\
             onevent = \"x.y\"\n[[rule.do]]\nhandler = \"noop\"\n";
        let e = parse_raw(unknown_on_rule).unwrap_err().to_string();
        assert!(e.contains("onevent"), "{e}");

        let unknown_on_do = "[[rule]]\nname = \"typo\"\nwhy = \"\"\"a timer\"\"\"\n\
             on_event = \"x.y\"\n[[rule.do]]\nhandler = \"noop\"\nargz = {}\n";
        let e = parse_raw(unknown_on_do).unwrap_err().to_string();
        assert!(e.contains("argz"), "{e}");

        let unknown_on_schedule = "[[rule]]\nname = \"typo\"\nwhy = \"\"\"a timer\"\"\"\n\
             schedule = { cadence = \"daily\", anchor_date = 2026-01-01, calendar = \"us-banking\" }\n\
             [[rule.do]]\nhandler = \"noop\"\n";
        let e = parse_raw(unknown_on_schedule).unwrap_err().to_string();
        assert!(e.contains("calendar"), "{e}");
    }

    /// `why` is authoring metadata, not part of the rule's runtime
    /// shape: it must not reach the serialized form the DB registry is
    /// compared against, or every rule would read as drifted.
    #[test]
    fn why_is_not_part_of_the_serialized_rule() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("solo.toml"),
            rule_file("solo", "a cross-protocol reactor"),
        )
        .unwrap();
        let raw = parse_raw_path(dir.path()).unwrap();
        let json = serde_json::to_value(&raw.rules[0]).unwrap();
        assert!(json.get("why").is_none(), "{json}");
    }
}
