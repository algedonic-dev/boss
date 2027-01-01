//! `cadence.silence.sweep` — a DECLARED cadence with no packet files
//! an alarm (backlog ecca2f43).
//!
//! THE SILENCE THE SYSTEM OF RECORD DID NOT SPEAK ABOUT. Two of them,
//! both measured by hand on 2026-09-08:
//!
//! - `maintenance-ml-inference-batch` had been dead for 23 nights
//!   (e109f57e). Its unit died in ExecStartPre every night, so the run
//!   never started and the packet never opened; the ML predictions went
//!   three weeks stale. ZERO packets of that kind exist.
//! - `maintenance-estate-observe-units` had been quiet for four days
//!   (408c81f6) — a five-minute observer whose newest packet was opened
//!   2026-09-04 and never closed.
//!
//! Both are DECLARED cadences. Both stopped arriving. Nothing said so.
//! The estate alarm's silence sweep (`estate_alarm::stale_series`) is
//! the right idea one layer over: it watches the estate OBSERVATION
//! series and notices a host that stopped being observed. It cannot
//! see a chore that stopped running, because a chore's evidence is a
//! PACKET, not an observation.
//!
//! CLAUDE.md §Diagnosis states the class twice — "a check nobody reads
//! is a check that is not running" and "an alarm that reports through
//! its subject dies with it". A cadence that stops is the first;
//! this sweep is the reader.
//!
//! WHAT IT DOES, once a sim-day:
//! 1. Build the roster from BOTH its sources — the DECLARED cadences on
//!    its own rule row's args (see "where the declaration lives" below)
//!    and the cadences DERIVED from the clock rules that spawn packets
//!    (see "the roster has a second source").
//! 2. For each, read the newest packet of that identity from the system
//!    of record.
//! 3. Age past [`SILENCE_MULTIPLIER`]x the declared interval — or no
//!    packet at all, ever — is a finding. With no packet ever the age is
//!    measured from the kind's DECLARATION (its earliest workflow
//!    version) plus one interval, the bound on its first slot — not
//!    from the beginning of time (48690ed6: the playground crawl was
//!    raised eighty minutes after landing, four hours before its first
//!    slot). A kind inside that window is a `NotYetDue` READING.
//! 4. For a cadence with a dedup guard, ask the guard's own question
//!    before raising: a silence a still-open packet explains is reported
//!    as SUPPRESSED and names that packet, and stays quiet entirely
//!    while the block is younger than [`SUPPRESSION_INTERVALS`]
//!    intervals.
//! 5. File ONE urgent packet per quiet cadence, naming the identity, its
//!    expected interval, the age of the last packet, and — when it is
//!    blocked — the packet to drain.
//! 6. Idempotent: an open alarm for that cadence is UPDATED with the
//!    fresh measurement, never twinned. When packets start
//!    arriving again the alarm CLOSES ITSELF (`stale` — the claim no
//!    longer holds), stamped so the settled-suppression below can tell
//!    a machine clear from a human's answer. It closes at the step the
//!    packet is waiting on — `triage`, or the ready `build`/`measure` a
//!    person routed it to — and where the machine may not complete that
//!    step it says RECOVERED on the packet instead (backlog a2d8bad3,
//!    `common::retraction`).
//!
//! AN OPENED PACKET IS NOT A FINISHED RUN (backlog 6aa68b63). The
//! audit-log integrity run of 2026-12-14 opened its packet (e0f2fcbc) at
//! 03:30:01Z and was killed, exit 137 on w-4, at 03:40:09Z, before it
//! recorded a verdict. Aged from its `opened_at`, the packet read as a
//! healthy night at the next midnight; the next night's run adopted it
//! (boss-maintenance-wrap.sh reuses an open packet whose run is
//! unfinished) and closed it with its own verdict, so the kill never
//! reached anyone. The 50 newest packets of each of the 27 timer kinds,
//! read 2026-12-15, held four more of the shape (a two-night backup, two
//! codebase-metrics nights, one surface-usage night). So a timer
//! cadence whose newest packet is open with its `run` step unfinished
//! past [`unfinished_window_min`] is a finding in its own right,
//! `Unfinished`, on the same one alarm per cadence, naming the packet;
//! the run that adopts it and records a verdict clears it. Only a timer
//! cadence is judged this way ([`Watched::judges_its_run`]): a clock
//! rule's packet is a workflow that stands open by design, and its guard
//! speaks for it.
//!
//! WHERE THE DECLARATION LIVES, and why it is not the workflow row.
//! CLAUDE.md §9 prefers registry data on the Workflow, and that was
//! the first choice. It does not work today: `boss-platform-workflow-
//! seed` is INSERT-IF-MISSING by design (protocols-as-data Q1, David
//! 2026-08-15 — "the seed binary inserts what is missing and touches
//! nothing that exists"), so adding `expected_interval_minutes` to an
//! already-seeded kind's `metadata` in `infra/platform/workflows.toml`
//! never reaches the registry, and minting a new workflow VERSION for
//! eighteen kinds to carry one integer each is not proportionate to
//! the fact being declared.
//!
//! The DISPATCHER RULE ROW is registry data with the same properties —
//! append-only, versioned, editable through `/api/dispatcher/rules`
//! with no deploy — and it is already one of this change's three
//! homes. So each declared cadence is one arg on the rule:
//!
//! ```toml
//! args = { "interval_minutes.maintenance-ml-inference-batch" = "1440" }
//! ```
//!
//! Same idiom as `credential.rotate.forgejo`, whose args ARE one
//! credential's registry declaration. Changing a cadence is a rule-row
//! edit, not a code change — which is the property §9 is actually
//! about.
//!
//! THE FACT LIVES TWICE, SO IT IS PINNED (CLAUDE.md §9a). The interval
//! is also stated by the systemd timer that executes the chore.
//! `infra/lint/timers-leave-a-packet.sh` check 8 compares the two and
//! names the offending kind when they drift, so a timer retuned from
//! 5min to hourly cannot leave this rule alarming every day.
//!
//! THE ROSTER HAS A SECOND SOURCE, AND IT IS DERIVED, NOT DECLARED
//! (backlog cf0f5e2d, measured 2026-09-10). The args above cover the
//! kinds a systemd TIMER executes. The dispatcher also fires daily CLOCK
//! RULES that spawn a chore packet with no timer anywhere, and such a
//! cadence was outside this roster *by construction*: eight of them
//! existed, none were watched, and three families had been silent for
//! nine to nineteen days. The public mirror drifted 238 commits / 763
//! files behind and a human noticed by hand. So the second source is the
//! RULE REGISTRY itself — see [`super::cadence_roster`] for the
//! derivation and for why it is derived (the identity of a clock cadence
//! is the rule, not the kind: seven sweep rules share the kind
//! `maintenance-sweep` and differ only in subject).
//!
//! A SUPPRESSED FIRING IS NOT A SILENT ONE, and the judgement lives
//! here rather than in every rule. Each dead rule fires only
//! `NOT open_job_exists(<kind>, <target>)`: the guard's intent is right
//! (do not stack duplicate chores) but its effect is that ONE packet
//! nobody finished converts a cadence into never-again. The alternative
//! fix was to have each rule record its own suppression, which spreads
//! the logic across sixty-odd rule rows and still leaves the judgement
//! ("how long is too long?") nowhere. Instead this sweep reads the
//! guard, asks the guard's own question, and reports the silence as
//! SUPPRESSED — naming the packet that is holding the cadence, which is
//! also the remedy — once the block has outlasted
//! [`SUPPRESSION_INTERVALS`] of the declared interval. A block younger
//! than that is the guard doing its job, and stays quiet.
//!
//! FAIL-CLOSED. A kind declared with something that is not a positive
//! integer of minutes is reported as `undetermined`, never silently
//! skipped: "I cannot tell whether this is silent" is itself the
//! finding. The other half of fail-closed lives in the lint — a
//! rostered timer whose kind this rule does not declare AT ALL is
//! invisible to a runtime sweep, and CI is where that gap is caught.
//!
//! WHAT IT DOES NOT COVER. This sweep reports THROUGH the jobs API it
//! reads. If the system of record itself is down, it files nothing and
//! says nothing — the same architectural gap CLAUDE.md §Diagnosis names
//! ("an alarm that reports through its subject dies with it"), tracked
//! as backlog 6bf34846 and deliberately NOT addressed here. What this
//! does buy is that a chore dying while the SoR is healthy — which is
//! both measured instances — is spoken about within a day.

use boss_jobs::channels::InputChannel;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use serde_json::{Map, Value, json};

use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_dispatcher::rules::registry::RawRule;

use super::alarm_item::{self, Occurrence, Raised};
use super::cadence_roster::{ClockCadence, Guard, clock_cadences};
use super::common::{
    Retraction, TRIAGE_SLUG, api_client, complete_step, empty_roster_refusal, get_json,
    owner_for_filing, recovery_note, retraction, rows_or_refuse, write_json,
};

/// Arg-key prefix for one declared cadence. `interval_minutes.<kind>`
/// = "a packet of `<kind>` is expected every N minutes".
const ARG_PREFIX: &str = "interval_minutes.";

/// How many of its own declared intervals a kind may go without a
/// packet before it is silent. Two, from the packet that asked for
/// this (ecca2f43): one missed firing is weather — a reboot, a timer's
/// AccuracySec, a deploy roll — and two in a row is the chore not
/// running. Deliberately looser than the estate alarm's
/// `STALE_MULTIPLIER` of 3, because this sweep runs DAILY rather than
/// every few minutes: three intervals of a daily chore is most of a
/// week, and the ML batch went 23 nights before a human noticed.
const SILENCE_MULTIPLIER: i64 = 2;

/// FLOOR on the silence window, in minutes. Six hours.
///
/// The threshold is [`SILENCE_MULTIPLIER`]x the declared interval, and
/// for a five-minute chore that is ten minutes — a window this sweep
/// cannot honestly judge, because it fires once a sim-DAY (the
/// dispatcher's schedule runner has day granularity and nothing finer).
/// A deploy roll or a slow tick during the one pass would read as a
/// dead observer, and an alarm that cries wolf trains operators to
/// ignore it (the estate alarm's calibration, and the reason it demands
/// persistence).
///
/// So no cadence is judged silent inside six hours. For a five-minute
/// observer that is seventy-two consecutive missed firings; for
/// anything daily the 2x threshold is already larger and this floor
/// never binds. Both silences that motivated this sweep — four days and
/// twenty-three nights — clear it by a wide margin. The honest cost is
/// stated rather than hidden: a fast chore that dies is spoken about
/// within a day, not within ten minutes.
const MIN_SILENCE_WINDOW_MIN: i64 = 360;

/// How many of its own declared intervals a cadence may stay SUPPRESSED
/// by its dedup guard before the suppression is itself the finding.
///
/// Three, one more than [`SILENCE_MULTIPLIER`], because an explained
/// silence is not the same event as an unexplained one: for the first
/// day or two the guard is doing exactly its job — yesterday's chore is
/// still open, so today has nothing new to say, and spawning a twin
/// would duplicate the obligation rather than discharge it (0517387b,
/// 9f0c566a). Past three intervals that reading stops being credible:
/// nobody is finishing the packet, and the cadence has been converted
/// into never-again. The two measured cases cleared this by a wide
/// margin — nine days for the seven sweeps, NINETEEN for the mirror
/// (cf0f5e2d) — and the number is deliberately a constant rather than a
/// rule arg, like [`SILENCE_MULTIPLIER`] beside it: it is a calibration
/// of this sweep's own judgement, not a per-cadence fact.
const SUPPRESSION_INTERVALS: i64 = 3;

/// What fraction of its own interval a timer chore's run may stay open,
/// unfinished, before it is a finding: half (see [`unfinished_window_min`]).
///
/// Derived from the interval and not declared per chore (backlog
/// 6aa68b63's triage), and shorter than a whole interval on purpose:
/// this sweep reads once a day at midnight, and a daily chore killed at
/// its 03:30 slot is 20.5 hours open at the next midnight and adopted by
/// the following night's run before the midnight after. A whole-interval
/// bound would never see it. Half an interval is still nine times the
/// longest run any timer kind recorded for itself (the forge backup's 82
/// minutes, read 2026-12-15), and the floor keeps a fast chore's slow run
/// out of it.
const UNFINISHED_DIVISOR: i64 = 2;

/// The slug of the step a chore's run completes — the one
/// boss-step.sh writes the verdict on, and the one the wrap reads to
/// tell a finished packet from an unfinished one.
const RUN_SLUG: &str = "run";

/// How long a finding a HUMAN settled stays settled — the estate
/// alarm's constant and its reasoning: an alarm the operator has just
/// answered is noise until the answer can change. A close this sweep
/// made ITSELF does not suppress (see [`settled_recently`]): the
/// machine closes an alarm because the kind came back, and a kind that
/// goes quiet again is a new fact.
const SETTLED_DAYS: i64 = 7;

/// The dedup read's page size — the jobs API's own `MAX_LIMIT`. A
/// `total` past it trips the truncation HOLD rather than raising blind.
const DEDUP_PAGE: usize = 1000;

/// Stamped on a triage completion this sweep made, so
/// [`settled_recently`] can tell a machine clear from a human's answer.
const CLEARED_BY: &str = "cadence.silence.sweep";

pub struct CadenceSilenceSweep {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    /// The rules the dispatcher is ENFORCING — the roster's second
    /// source (see [`super::cadence_roster`]).
    ///
    /// This is the registry snapshot the rules runner loaded at startup,
    /// handed in as an argument, not fetched. Two reasons, in order.
    /// First, it is what is actually FIRING: a published row the runner
    /// has not picked up yet (hot-reload is a planned follow-up) is a
    /// rule nothing is running, and a sweep that judged silence against
    /// rules nobody enforces would report a cadence as watched when it
    /// is not. Second, a handler that reports through the service it
    /// lives inside inherits that service's outages — CLAUDE.md
    /// §Diagnosis, "an alarm that reports through its subject dies with
    /// it" — and the rows are right here. The shape is exactly what
    /// `GET /api/dispatcher/rules` serves, so the derivation is
    /// unchanged if the reader ever becomes that surface.
    rules: Vec<RawRule>,
    /// Who the packets this handler files are owned by — the platform
    /// owner through the port (backlog 3c23662d), resolved once per
    /// invocation by `common::owner_for_filing`; never a literal.
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl CadenceSilenceSweep {
    pub fn new(
        jobs_base: impl Into<String>,
        rules: Vec<RawRule>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
            rules,
            owner,
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// Ask one cadence's dedup guard its OWN question — is there an open
    /// packet of `(kind, subject)`? — and answer with the one that has
    /// been open longest, which is the packet holding the cadence and the
    /// remedy for it.
    ///
    /// `Ok(None)` is "nothing is holding it", which leaves the silence
    /// unexplained and therefore still a finding.
    async fn blocking_packet(
        &self,
        kind: &str,
        subject: &str,
        guard: &str,
        rule_name: &str,
    ) -> Result<Option<Block>, HandlerError> {
        let url = format!(
            "{}/api/jobs?kind={kind}&status=open&subject_id={subject}&limit={DEDUP_PAGE}",
            self.base()
        );
        let listing = get_json(&self.client, &url, rule_name).await?;
        // No `data` array is no answer, not "nothing is holding it":
        // read as zero rows it was a silent NO-BLOCK, and a suppressed
        // cadence was reported dead with its remedy unnamed (d4698bc2).
        let rows: Vec<Value> = rows_or_refuse(&listing, &format!("the guard read ({url})"))
            .map_err(HandlerError::Downstream)?;
        let block = oldest_open_block(&rows, guard);
        if block.is_none()
            && (!rows.is_empty() || listing.get("total").and_then(Value::as_u64) != Some(0))
        {
            return Err(HandlerError::Downstream(format!(
                "the guard read ({url}) cannot establish an absent block: \
                 {} row(s), total {}, no readable holder",
                rows.len(),
                listing.get("total").unwrap_or(&Value::Null)
            )));
        }
        Ok(block)
    }
}

// ---------------------------------------------------------------------------
// The declaration
// ---------------------------------------------------------------------------

/// What one rule arg declares about one kind's cadence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Declared {
    /// A packet is expected every N minutes, N > 0.
    Minutes(i64),
    /// The kind is declared as cadenced, but its interval cannot be
    /// read. Reported as a finding — never skipped.
    Undetermined(String),
}

/// The declared cadences carried by this rule's args, kind-sorted so a
/// pass is deterministic. Args not prefixed [`ARG_PREFIX`] are ignored
/// (room for future scalar parameters); a prefixed arg is ALWAYS a
/// declaration, so a mistyped one becomes [`Declared::Undetermined`]
/// rather than vanishing.
pub fn declarations(
    args: &[(String, boss_dispatcher::rules::expr::Value)],
) -> Vec<(String, Declared)> {
    use boss_dispatcher::rules::expr::Value as ExprValue;
    let mut out: BTreeMap<String, Declared> = BTreeMap::new();
    for (key, value) in args {
        let Some(kind) = key.strip_prefix(ARG_PREFIX) else {
            continue;
        };
        if kind.is_empty() {
            continue;
        }
        let declared = match value {
            ExprValue::Int(n) if *n > 0 => Declared::Minutes(*n),
            ExprValue::Int(n) => Declared::Undetermined(format!(
                "declared interval {n} is not a positive number of minutes"
            )),
            other => Declared::Undetermined(format!(
                "declared interval is a {}, not a positive number of minutes",
                other.kind()
            )),
        };
        out.insert(kind.to_string(), declared);
    }
    out.into_iter().collect()
}

/// Where one watched cadence's declaration came from. Carried into the
/// alarm so a reader knows which registry row to edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// An `interval_minutes.<kind>` arg on this sweep's own rule row —
    /// the timer-executed chores.
    Args,
    /// Derived from the clock rule that spawns the packet.
    ClockRule(String),
}

impl Source {
    fn as_value(&self) -> Value {
        match self {
            Source::Args => json!("cadence-silence-sweep-daily:args"),
            Source::ClockRule(rule) => json!(format!("rule:{rule}")),
        }
    }
}

/// One cadence this sweep watches: what identifies its packets, how
/// often they are expected, where that was declared, and what may
/// legitimately suppress the firing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watched {
    /// The identity, in one string: `<kind>` for a timer-declared
    /// cadence, `<kind>/<subject>` for a clock-rule one. The dedup key
    /// and the name in every message.
    pub label: String,
    pub kind: String,
    /// Set only when the cadence is identified by subject as well as
    /// kind — seven sweep rules share one kind.
    pub subject: Option<String>,
    pub declared: Declared,
    pub source: Source,
    /// The guard that can legitimately hold this cadence, when it has
    /// one. Only a clock rule has a guard; a timer has no `when`.
    pub guard: Option<Guard>,
    /// When THIS cadence began counting, if its declaration says: a
    /// clock rule's `schedule.anchor_date` at midnight UTC, the day
    /// boundary its `clock.day` firings fall on. A timer arg has none.
    /// See [`Watched::measured_from`].
    pub anchor: Option<DateTime<Utc>>,
}

impl Watched {
    /// A cadence declared by one of this sweep's own args.
    pub fn from_arg(kind: impl Into<String>, declared: Declared) -> Self {
        let kind = kind.into();
        Self {
            label: kind.clone(),
            kind,
            subject: None,
            declared,
            source: Source::Args,
            guard: None,
            anchor: None,
        }
    }

    /// A cadence derived from a clock rule.
    pub fn from_clock_rule(c: &ClockCadence) -> Self {
        Self {
            label: c.label(),
            kind: c.kind.clone(),
            subject: Some(c.subject.clone()),
            declared: Declared::Minutes(c.interval_min),
            source: Source::ClockRule(c.rule.clone()),
            guard: c.guard.clone(),
            anchor: Some(c.anchor_date.and_time(NaiveTime::MIN).and_utc()),
        }
    }

    /// The instant a NEVER-FILED cadence's silence is measured from: the
    /// LATER of the kind's first workflow version (`kind_declared`, from
    /// [`declared_at`]) and this cadence's own [`Watched::anchor`].
    ///
    /// THE DEFECT THIS ENDS (backlog 428be0b3). The kind alone stood in
    /// for every subject on it, so a new clock rule on a long-lived kind
    /// was measured from that kind's first version, and on its first due
    /// day read NEVER FILED instead of not yet due. That happened twice:
    /// `ops-request/node-trim` (anchor 2026-10-08) alarmed at
    /// 2026-10-09T00:00:12Z as d1d8e97c, and
    /// `ops-request/suspended-chores` (anchor 2026-11-11) alarmed at
    /// 2026-11-12T00:01:49Z as e2302c79. Both were measured from the
    /// kind's 2026-09-16T23:54:56Z, and in both the rule's first packet
    /// arrived within the same second. The rule row carries no landing
    /// stamp, but its anchor is the day the cadence counts from, which is
    /// finer than the kind's first version whenever it is later.
    ///
    /// The LATER of the two, because an anchor older than the kind (one
    /// copied from another rule) is no evidence the cadence existed then.
    /// An unread kind (`None`) stays `None`, so it still gets the loud
    /// judgement: a known anchor does not stand in for a kind that has no
    /// readable version.
    pub fn measured_from(&self, kind_declared: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
        kind_declared.map(|k| self.anchor.map_or(k, |a| k.max(a)))
    }

    /// Is this cadence judged by whether its newest RUN finished, as
    /// well as by when its newest packet opened? Only a timer chore's
    /// (backlog 6aa68b63): a machine opens that packet and a machine
    /// closes it, so one left open is a run that never reached its
    /// verdict. A clock rule's packet is work people and agents finish
    /// in their own time, and its own guard and the SUPPRESSED reading
    /// already speak for it when it holds the cadence.
    pub fn judges_its_run(&self) -> bool {
        self.source == Source::Args
    }

    /// The listing that answers "when did a packet of this identity last
    /// arrive?" — `limit=1`, because only the newest matters.
    fn newest_packet_path(&self) -> String {
        match &self.subject {
            Some(s) => format!("/api/jobs?kind={}&subject_id={}&limit=1", self.kind, s),
            None => format!("/api/jobs?kind={}&limit=1", self.kind),
        }
    }

    /// The listing that answers "when was this kind declared?" — every
    /// version of its workflow, read only when no packet has ever
    /// arrived (see [`declared_at`]). A clock-rule cadence is identified
    /// by subject as well, and its rule row carries no landing stamp, so
    /// the KIND's declaration is the floor and the rule's anchor raises
    /// it ([`Watched::measured_from`], backlog 428be0b3).
    fn declaration_path(&self) -> String {
        format!("/api/workflows/{}/versions", self.kind)
    }
}

/// THE roster: both sources, merged, label-sorted so a pass is
/// deterministic.
///
/// A label claimed twice becomes [`Declared::Undetermined`] rather than
/// one entry silently winning — the same fail-closed posture an
/// unreadable interval gets. (The coarser collision — an arg declaring a
/// KIND that a clock rule declares per subject — cannot be seen from one
/// label and is pinned in CI instead, by
/// `no_clock_rule_kind_is_also_declared_on_the_sweeps_args`.)
pub fn watched_cadences(
    args: &[(String, boss_dispatcher::rules::expr::Value)],
    rules: &[RawRule],
) -> Vec<Watched> {
    let mut out: BTreeMap<String, Watched> = declarations(args)
        .into_iter()
        .map(|(kind, declared)| (kind.clone(), Watched::from_arg(kind, declared)))
        .collect();
    let (cadences, _skipped) = clock_cadences(rules);
    for c in &cadences {
        let w = Watched::from_clock_rule(c);
        match out.get_mut(&w.label) {
            Some(existing) => {
                let first = match &existing.source {
                    Source::Args => "this sweep's own args".to_string(),
                    Source::ClockRule(r) => format!("clock rule `{r}`"),
                };
                existing.declared = Declared::Undetermined(format!(
                    "`{}` is declared twice — by {first} and by clock rule `{}`; one fact in \
                     two places, so neither is trusted",
                    w.label, c.rule
                ));
            }
            None => {
                out.insert(w.label.clone(), w);
            }
        }
    }
    out.into_values().collect()
}

// ---------------------------------------------------------------------------
// The measurement
// ---------------------------------------------------------------------------

/// When the newest packet in a jobs listing came into being.
///
/// Preference order, most precise first:
/// 1. `metadata.opened_at` — the RFC3339 stamp a maintenance packet
///    carries. Exact.
/// 2. `opened_on` — a DATE, read as the END of that day (23:59:59Z),
///    which is the LATEST instant the packet could have opened and so
///    the SMALLEST age consistent with the data. An alarm that cries
///    wolf trains operators to ignore it, so date-only granularity
///    costs at most one interval of latency and never a false alarm.
///
/// Returns the maximum over the rows, so the caller may pass a page
/// rather than trusting the listing's order.
///
/// A packet whose `run` step COMPLETED later than it opened is as new as
/// that completion (backlog 6aa68b63). A run that dies leaves its packet
/// open, and the next run adopts it rather than filing its own
/// (boss-maintenance-wrap.sh), so the adopting night's evidence is the
/// run's completion and not the packet's `opened_at`. Measured on
/// maintenance-backup 7f1ec8c1, opened 2026-10-25T09:10Z and recorded by
/// the run of 2026-10-27T09:41Z: aged from `opened_at` alone the cadence
/// read 62 hours SILENT the midnight after it ran.
pub fn newest_packet_at(rows: &[Value]) -> Option<DateTime<Utc>> {
    rows.iter()
        .filter_map(|row| packet_at(row).max(run_completed_at(row)))
        .max()
}

/// When the row's `run` step completed, if it has one that did.
fn run_completed_at(row: &Value) -> Option<DateTime<Utc>> {
    run_step(row)
        .filter(|s| s.get("status").and_then(Value::as_str) == Some("completed"))?
        .get("completed_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

fn run_step(row: &Value) -> Option<&Value> {
    row.get("steps")?
        .as_array()?
        .iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(RUN_SLUG))
}

/// A chore's newest packet, open with its run unfinished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRun {
    pub job_id: String,
    pub title: String,
    pub opened: DateTime<Utc>,
}

/// The NEWEST packet in a listing, when it is open and its `run` step
/// has neither completed nor been skipped — the run never recorded a
/// verdict (backlog 6aa68b63). `None` for a finished newest packet, so
/// an older open one behind it never speaks for the cadence.
///
/// The run step, not the packet's status, decides: files-gc 29e20aee
/// recorded `ok` at 2026-10-30T04:19Z and its packet closed seven hours
/// later, and a run that recorded its verdict finished. A packet with no
/// readable `run` step at all is open with nothing finished on it, and
/// is read as unfinished — loud rather than quiet.
pub fn unfinished_run(rows: &[Value]) -> Option<OpenRun> {
    let newest = rows.iter().max_by_key(|row| packet_at(row))?;
    if newest.get("status").and_then(Value::as_str) != Some("open") {
        return None;
    }
    let finished = run_step(newest)
        .and_then(|s| s.get("status").and_then(Value::as_str))
        .is_some_and(|s| s == "completed" || s == "skipped");
    if finished {
        return None;
    }
    Some(OpenRun {
        job_id: newest.get("id").and_then(Value::as_str)?.to_string(),
        title: newest
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("(untitled)")
            .to_string(),
        opened: packet_at(newest)?,
    })
}

/// How long a timer chore's run may stay open, unfinished, before it is
/// a finding: its interval over [`UNFINISHED_DIVISOR`], never less than
/// [`MIN_SILENCE_WINDOW_MIN`].
pub fn unfinished_window_min(interval_min: i64) -> i64 {
    (interval_min / UNFINISHED_DIVISOR).max(MIN_SILENCE_WINDOW_MIN)
}

/// Fold an unfinished newest run into the verdict.
///
/// A `Fresh` or `Silent` reading of a cadence whose newest run has been
/// open past [`unfinished_window_min`] becomes [`Verdict::Unfinished`].
/// It replaces `Silent` too: a chore killed every night is adopted every
/// night, so its packet ages into silence while the chore does run, and
/// the truer finding names the packet that never finishes. Every other
/// verdict passes through.
pub fn left_unfinished(
    base: Verdict,
    interval_min: i64,
    run: &OpenRun,
    now: DateTime<Utc>,
) -> Verdict {
    if !matches!(base, Verdict::Fresh | Verdict::Silent { .. }) {
        return base;
    }
    let open_min = (now - run.opened).num_minutes();
    let bound_min = unfinished_window_min(interval_min);
    if open_min <= bound_min {
        return base;
    }
    Verdict::Unfinished {
        interval_min,
        open_min,
        bound_min,
        since: run.opened.to_rfc3339(),
        job: run.job_id.clone(),
        title: run.title.clone(),
    }
}

fn packet_at(row: &Value) -> Option<DateTime<Utc>> {
    if let Some(exact) = row
        .get("metadata")
        .and_then(|m| m.get("opened_at"))
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    {
        return Some(exact.with_timezone(&Utc));
    }
    let day = row
        .get("opened_on")
        .and_then(Value::as_str)
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())?;
    // End of that day: the most generous reading, so a date-only
    // packet can never manufacture a false alarm.
    day.and_hms_opt(23, 59, 59)
        .and_then(|dt| Utc.from_local_datetime(&dt).single())
}

/// What one declared kind's newest packet says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// A packet arrived inside the window. Nothing to say.
    Fresh,
    /// The newest packet is older than [`SILENCE_MULTIPLIER`]x the
    /// declared interval.
    Silent {
        interval_min: i64,
        age_min: i64,
        last: String,
    },
    /// No packet of this kind has EVER been filed — the ML batch's
    /// shape, and the loudest one, because there is not even a
    /// history to be stale.
    ///
    /// `declared_at` is the instant the silence was measured FROM (see
    /// [`Verdict::NotYetDue`]); `None` when the declaration could not
    /// be read, in which case the sweep falls back to its older
    /// judgement — silent from the beginning of time — and says so.
    NeverFiled {
        interval_min: i64,
        declared_at: Option<String>,
    },
    /// No packet yet, and none is OWED yet: the kind was declared
    /// recently enough that its silence window has not run out. A
    /// reading, never a finding (backlog 48690ed6, measured 2026-09-19:
    /// the playground crawl's CronJob landed at 23:18Z with a 04:45
    /// slot and was raised at 00:40Z as "never arrived").
    ///
    /// Silence starts at the LATER of the declaration and the first
    /// slot. The sweep cannot read the cron expression — it lives on
    /// the CronJob manifest or the `.timer` unit, not on the record it
    /// reads — but the declared interval bounds the first slot at
    /// `declared_at + interval`, and measuring from that bound can only
    /// ever be late, never a false alarm. So `first_slot_by` is that
    /// bound, `silent_at` is [`silence_window_min`] past it, and
    /// `first_slot_passed` tells the headline which of two true things
    /// to say: "not yet due" before the bound, "inside its window"
    /// after it.
    NotYetDue {
        interval_min: i64,
        declared_at: String,
        first_slot_by: String,
        silent_at: String,
        first_slot_passed: bool,
    },
    /// Silent, and the cadence's OWN dedup guard is why: an open packet
    /// the guard asks about has been sitting there. Not a dead chore — a
    /// BLOCKED one, whose remedy is the named packet.
    ///
    /// `alarming` is the judgement [`SUPPRESSION_INTERVALS`] encodes: a
    /// young block is the guard working as designed and says nothing,
    /// while a block past the window has converted the cadence into
    /// never-again. It is also true when the silence STARTED before the
    /// block (`age_min` much larger than `blocked_min`), because a block
    /// cannot explain a quiet that predates it.
    Suppressed {
        interval_min: i64,
        age_min: i64,
        last: String,
        /// How long the blocking packet has been open.
        blocked_min: i64,
        since: String,
        by_job: String,
        by_title: String,
        /// The guard verbatim, so the alarm quotes what an operator will
        /// go and read.
        guard: String,
        alarming: bool,
    },
    /// A timer chore's newest packet is open and its run has not recorded
    /// a verdict past [`unfinished_window_min`]: the run was killed, or is
    /// stuck, before its last line (backlog 6aa68b63). `job` is the
    /// packet, named because it is the record of the run that died.
    Unfinished {
        interval_min: i64,
        /// How long the packet has been open, unfinished.
        open_min: i64,
        /// The bound it passed.
        bound_min: i64,
        since: String,
        job: String,
        title: String,
    },
    /// The declaration could not be read. Fail-closed: reported, not
    /// skipped.
    Undetermined { reason: String },
}

impl Verdict {
    /// Is this verdict worth a packet?
    pub fn is_finding(&self) -> bool {
        match self {
            Verdict::Fresh => false,
            // Nothing owed yet is nothing missing (48690ed6).
            Verdict::NotYetDue { .. } => false,
            // A suppression inside its window is the guard doing its job.
            Verdict::Suppressed { alarming, .. } => *alarming,
            _ => true,
        }
    }

    /// Is this a silence the guard EXPLAINS but that is not yet worth
    /// waking anyone for? Neither a finding nor a clear: the cadence is
    /// quiet on purpose, so a standing alarm must not be closed as
    /// "arriving again" either.
    pub fn is_explained(&self) -> bool {
        matches!(
            self,
            Verdict::Suppressed {
                alarming: false,
                ..
            }
        )
    }
}

/// The open packet one cadence's guard is holding it behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub job_id: String,
    pub title: String,
    pub opened: DateTime<Utc>,
    /// The guard that asked about it, verbatim.
    pub guard: String,
}

/// The OLDEST open packet in a guard's listing — the one nobody drained,
/// which is both the longest-standing block and the actionable remedy.
/// A row whose open instant cannot be read is skipped here and cannot
/// suppress anything, which keeps an unreadable row loud rather than
/// quiet.
pub fn oldest_open_block(rows: &[Value], guard: &str) -> Option<Block> {
    rows.iter()
        .filter_map(|row| {
            Some(Block {
                job_id: row.get("id").and_then(Value::as_str)?.to_string(),
                title: row
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("(untitled)")
                    .to_string(),
                opened: packet_at(row)?,
                guard: guard.to_string(),
            })
        })
        .min_by_key(|b| b.opened)
}

/// How long a cadence may stay suppressed before the suppression is the
/// finding: [`SUPPRESSION_INTERVALS`]x its interval, never less than
/// [`MIN_SILENCE_WINDOW_MIN`].
pub fn suppression_window_min(interval_min: i64) -> i64 {
    (SUPPRESSION_INTERVALS * interval_min).max(MIN_SILENCE_WINDOW_MIN)
}

/// Fold the packet that explains a silence into the verdict.
///
/// Only a [`Verdict::Silent`] can be explained this way. `NeverFiled`
/// deliberately is not: for every shipped guard the blocking packet IS a
/// packet of the measured identity, so "no packet ever" plus "a packet is
/// open" is a contradiction the sweep reports rather than reconciles.
pub fn explained_by(base: Verdict, block: &Block, now: DateTime<Utc>) -> Verdict {
    let Verdict::Silent {
        interval_min,
        age_min,
        last,
    } = base
    else {
        return base;
    };
    let blocked_min = (now - block.opened).num_minutes();
    // Quiet that predates the block is quiet the block cannot account
    // for, so it still alarms — a one-hour block must not bury five days
    // of unexplained silence.
    let unexplained_min = age_min - blocked_min;
    let alarming = blocked_min > suppression_window_min(interval_min)
        || unexplained_min > silence_window_min(interval_min);
    Verdict::Suppressed {
        interval_min,
        age_min,
        last,
        blocked_min,
        since: block.opened.to_rfc3339(),
        by_job: block.job_id.clone(),
        by_title: block.title.clone(),
        guard: block.guard.clone(),
        alarming,
    }
}

/// How long a kind may stay quiet before it is silent:
/// [`SILENCE_MULTIPLIER`]x its declared interval, never less than
/// [`MIN_SILENCE_WINDOW_MIN`].
pub fn silence_window_min(interval_min: i64) -> i64 {
    (SILENCE_MULTIPLIER * interval_min).max(MIN_SILENCE_WINDOW_MIN)
}

/// When a kind was DECLARED, as the record holds it: the `created_at`
/// of its earliest workflow version (`GET /api/workflows/{kind}/versions`).
///
/// Why that row and not the cadence declaration itself: the interval
/// is an arg on this sweep's rule row, and a rule row carries no
/// landing time (`RawRule` has a version, not a stamp). The workflow
/// row is written insert-if-missing by the platform seed on the
/// converge that lands the kind — for the playground crawl, the same
/// converge that applied its CronJob (#463) — so it is the one instant
/// on the record that says "this kind exists as of here". The EARLIEST
/// version, because a re-versioned kind was declared when v1 landed.
/// A row whose stamp cannot be read is skipped; no readable row at all
/// is `None`, and the caller falls back to the loud judgement.
pub fn declared_at(versions: &[Value]) -> Option<DateTime<Utc>> {
    versions
        .iter()
        .filter_map(|v| v.get("created_at").and_then(Value::as_str))
        .filter_map(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
        .min()
}

/// THE decision, pure: given one declaration, the newest packet's
/// instant (if any), the instant the kind was declared (if readable —
/// consulted only when there is no packet) and `now`, is this cadence
/// silent?
pub fn verdict(
    declared: &Declared,
    newest: Option<DateTime<Utc>>,
    declared_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Verdict {
    let interval_min = match declared {
        Declared::Undetermined(reason) => {
            return Verdict::Undetermined {
                reason: reason.clone(),
            };
        }
        Declared::Minutes(m) => *m,
    };
    let Some(last) = newest else {
        // No packet ever. Silence starts at the first slot, bounded by
        // one interval after the declaration (see `NotYetDue`), and the
        // window past that is the same 2x the Silent arm uses.
        let Some(declared_at) = declared_at else {
            return Verdict::NeverFiled {
                interval_min,
                declared_at: None,
            };
        };
        let first_slot_by = declared_at + chrono::Duration::minutes(interval_min);
        let silent_at = first_slot_by + chrono::Duration::minutes(silence_window_min(interval_min));
        if now > silent_at {
            return Verdict::NeverFiled {
                interval_min,
                declared_at: Some(declared_at.to_rfc3339()),
            };
        }
        return Verdict::NotYetDue {
            interval_min,
            declared_at: declared_at.to_rfc3339(),
            first_slot_by: first_slot_by.to_rfc3339(),
            silent_at: silent_at.to_rfc3339(),
            first_slot_passed: now > first_slot_by,
        };
    };
    let age_min = (now - last).num_minutes();
    if age_min > silence_window_min(interval_min) {
        Verdict::Silent {
            interval_min,
            age_min,
            last: last.to_rfc3339(),
        }
    } else {
        Verdict::Fresh
    }
}

// ---------------------------------------------------------------------------
// Dedup — the same idioms the estate alarm raises with
// ---------------------------------------------------------------------------

/// The dedup identity of one silent kind. One condition per kind, so a
/// kind that stays silent for a week is ONE packet updated daily, not
/// seven.
pub fn silence_key(kind: &str) -> String {
    format!("cadence-silence:{kind}")
}

/// Open alarm packets by their `cadence_silence` key.
pub fn open_alarms(open_jobs: &[Value]) -> BTreeMap<String, Value> {
    open_jobs
        .iter()
        .filter_map(|j| {
            let key = j
                .get("metadata")?
                .get("cadence_silence")?
                .as_str()?
                .to_string();
            Some((key, j.clone()))
        })
        .collect()
}

/// Keys a HUMAN settled within [`SETTLED_DAYS`] — suppressed, because
/// an alarm the operator has just answered is noise until the answer
/// can change.
///
/// A close THIS SWEEP made is excluded: it stamps `cleared_by` on the
/// triage step, and its own clear must not suppress the next genuine
/// silence. A five-minute observer that flaps back and quiet again
/// inside a week is two conditions, not one.
pub fn settled_recently(closed_jobs: &[Value], now: DateTime<Utc>) -> BTreeSet<String> {
    closed_jobs
        .iter()
        .filter_map(|j| {
            let key = j
                .get("metadata")?
                .get("cadence_silence")?
                .as_str()?
                .to_string();
            let closed_on = j.get("closed_on")?.as_str()?;
            let closed = NaiveDate::parse_from_str(closed_on, "%Y-%m-%d").ok()?;
            if (now.date_naive() - closed).num_days() > SETTLED_DAYS {
                return None;
            }
            let machine_cleared = j
                .get("steps")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|s| s.get("metadata")?.get("cleared_by")?.as_str())
                .any(|c| c == CLEARED_BY);
            (!machine_cleared).then_some(key)
        })
        .collect()
}

/// Did the dedup read return every matching row? A page shorter than
/// the list's own `total` was TRUNCATED and cannot prove a finding
/// unraised; the caller HOLDs rather than raising blind.
pub fn dedup_page_complete(rows: usize, total: usize) -> bool {
    rows >= total
}

// ---------------------------------------------------------------------------
// The packets
// ---------------------------------------------------------------------------

fn human_minutes(min: i64) -> String {
    if min < 120 {
        format!("{min}m")
    } else if min < 2880 {
        format!("{:.1}h", min as f64 / 60.0)
    } else {
        format!("{:.1}d", min as f64 / 1440.0)
    }
}

/// The one-line condition a finding states — title and detail share it.
fn headline(label: &str, v: &Verdict) -> String {
    match v {
        Verdict::Fresh => format!("{label} is arriving on cadence"),
        Verdict::Silent {
            interval_min,
            age_min,
            ..
        } => format!(
            "{label} has filed no packet for {} — it is declared every {}",
            human_minutes(*age_min),
            human_minutes(*interval_min)
        ),
        Verdict::NeverFiled {
            interval_min,
            declared_at,
        } => format!(
            "{label} is declared every {} and NO packet of that kind has ever been filed{}",
            human_minutes(*interval_min),
            match declared_at {
                Some(d) => format!(" — declared {d}, silent from one interval after that"),
                None => " — its declaration instant could not be read, so silence is \
                          measured from the beginning of time"
                    .to_string(),
            }
        ),
        Verdict::NotYetDue {
            interval_min,
            declared_at,
            first_slot_by,
            silent_at,
            first_slot_passed,
        } => {
            if *first_slot_passed {
                format!(
                    "{label} is declared every {} and has no packet yet, inside its window — \
                     declared {declared_at}, first slot by {first_slot_by}, silent at {silent_at}",
                    human_minutes(*interval_min)
                )
            } else {
                format!(
                    "{label} is declared every {} and not yet due (first slot by \
                     {first_slot_by}) — declared {declared_at}, silent at {silent_at}",
                    human_minutes(*interval_min)
                )
            }
        }
        Verdict::Suppressed {
            interval_min,
            age_min,
            blocked_min,
            by_job,
            guard,
            ..
        } => format!(
            "{label} has filed no packet for {} — it is declared every {}, and its own guard \
             ({guard}) has been held open for {} by packet {by_job}",
            human_minutes(*age_min),
            human_minutes(*interval_min),
            human_minutes(*blocked_min)
        ),
        Verdict::Unfinished {
            interval_min,
            open_min,
            since,
            job,
            ..
        } => format!(
            "{label}'s newest run never finished: packet {job}, opened {since}, has been open \
             at `{RUN_SLUG}` for {} with no verdict recorded — it is declared every {}",
            human_minutes(*open_min),
            human_minutes(*interval_min)
        ),
        Verdict::Undetermined { .. } => {
            format!("{label} is declared as cadenced but its interval cannot be read")
        }
    }
}

/// What to DO about this finding — the sentence that separates a dead
/// chore from a blocked one. A verdict someone must go re-derive is not
/// a verdict (CLAUDE.md §Diagnosis).
fn remedy(label: &str, v: &Verdict) -> String {
    match v {
        Verdict::Suppressed {
            by_job,
            by_title,
            since,
            guard,
            blocked_min,
            interval_min,
            ..
        } => format!(
            "This cadence is not dead, it is BLOCKED, and the block is the remedy: the rule \
             fires only when `{guard}`, and packet {by_job} (\"{by_title}\") has been open \
             since {since} — {} against a declared interval of {}. Drive that packet to a \
             terminal and the next clock day spawns `{label}` again. ONE unfinished packet \
             converts a cadence into never-again: measured 2026-09-10 (cf0f5e2d), an open \
             publish packet from 2026-08-22 held the daily mirror check for NINETEEN days \
             while the public mirror drifted 238 commits / 763 files behind, and seven \
             undrained sweep packets from 2026-09-01 held their seven rules for nine days. \
             The threshold for saying so is {SUPPRESSION_INTERVALS} intervals, never under \
             {MIN_SILENCE_WINDOW_MIN} minutes.",
            human_minutes(*blocked_min),
            human_minutes(*interval_min)
        ),
        Verdict::Unfinished { job, bound_min, .. } => format!(
            "This cadence is not silent, its newest run is UNFINISHED: packet {job} opened and \
             its `{RUN_SLUG}` step never recorded a verdict, the shape of a run killed before its \
             last line. The packet holds no exit status, because a killed run records nothing; \
             its executor does, for a while: a CronJob's retained failed Job \
             (failedJobsHistoryLimit) and the pod's termination record, or the timer unit's \
             journal. Read it there before it ages out. The next run of `{label}` adopts this \
             packet (boss-maintenance-wrap.sh) and its verdict closes the packet and this alarm; \
             a run killed again leaves both open. Measured: the audit-log integrity run of \
             2026-12-14 exited 137 on w-4 and its packet e0f2fcbc stood open for a day, read as \
             a healthy night (6aa68b63). The bound is half the declared interval, never under \
             {MIN_SILENCE_WINDOW_MIN} minutes ({} here), so one slow run of a fast chore is not \
             a finding.",
            human_minutes(*bound_min)
        ),
        _ => format!(
            "The interval is declared on this sweep's own dispatcher rule row \
             (`{ARG_PREFIX}{label}`) or derived from the clock rule that spawns the packet \
             (see cadence_roster); the actual is the newest packet of that identity in the \
             system of record. Threshold is {SILENCE_MULTIPLIER}x the declared interval and \
             never under {MIN_SILENCE_WINDOW_MIN} minutes, so one missed firing is weather \
             and a daily sweep cannot cry wolf about a five-minute chore."
        ),
    }
}

/// The measured facts a finding carries — written on the raise AND, as
/// a metadata merge, on every refresh of a standing alarm, so the
/// packet always shows TODAY's measurement rather than the day it was
/// first raised.
pub fn measurement(w: &Watched, v: &Verdict, now: DateTime<Utc>) -> Map<String, Value> {
    let mut m = Map::new();
    // `cadence_kind` stays the packet KIND, as it has been since the
    // sweep's first alarm; `cadence` is the full identity, which for a
    // clock-rule cadence is kind + target.
    m.insert("cadence_kind".into(), json!(w.kind));
    m.insert("cadence".into(), json!(w.label));
    m.insert(
        "cadence_target".into(),
        w.subject.as_ref().map_or(Value::Null, |s| json!(s)),
    );
    m.insert("cadence_declared_by".into(), w.source.as_value());
    m.insert("last_measured_at".into(), json!(now.to_rfc3339()));
    m.insert("condition".into(), json!(headline(&w.label, v)));
    match v {
        Verdict::Fresh => {}
        Verdict::Silent {
            interval_min,
            age_min,
            last,
        } => {
            m.insert("expected_interval_minutes".into(), json!(interval_min));
            m.insert("silent_for_minutes".into(), json!(age_min));
            m.insert("last_packet_at".into(), json!(last));
        }
        Verdict::NeverFiled {
            interval_min,
            declared_at,
        } => {
            m.insert("expected_interval_minutes".into(), json!(interval_min));
            m.insert("silent_for_minutes".into(), Value::Null);
            m.insert("last_packet_at".into(), Value::Null);
            m.insert("declared_at".into(), json!(declared_at));
        }
        Verdict::NotYetDue {
            interval_min,
            declared_at,
            first_slot_by,
            silent_at,
            first_slot_passed,
        } => {
            m.insert("expected_interval_minutes".into(), json!(interval_min));
            m.insert("silent_for_minutes".into(), Value::Null);
            m.insert("last_packet_at".into(), Value::Null);
            m.insert("declared_at".into(), json!(declared_at));
            m.insert("first_slot_by".into(), json!(first_slot_by));
            m.insert("silent_at".into(), json!(silent_at));
            m.insert("first_slot_passed".into(), json!(first_slot_passed));
        }
        Verdict::Suppressed {
            interval_min,
            age_min,
            last,
            blocked_min,
            since,
            by_job,
            by_title,
            guard,
            alarming,
        } => {
            m.insert("expected_interval_minutes".into(), json!(interval_min));
            m.insert("silent_for_minutes".into(), json!(age_min));
            m.insert("last_packet_at".into(), json!(last));
            m.insert("suppressed".into(), json!(true));
            m.insert("suppressed_for_minutes".into(), json!(blocked_min));
            m.insert("suppressed_since".into(), json!(since));
            m.insert("suppressed_by_job".into(), json!(by_job));
            m.insert("suppressed_by_title".into(), json!(by_title));
            m.insert("suppression_guard".into(), json!(guard));
            m.insert(
                "suppression_threshold_minutes".into(),
                json!(suppression_window_min(*interval_min)),
            );
            m.insert("past_suppression_threshold".into(), json!(alarming));
        }
        Verdict::Unfinished {
            interval_min,
            open_min,
            bound_min,
            since,
            job,
            title,
        } => {
            m.insert("expected_interval_minutes".into(), json!(interval_min));
            m.insert("last_packet_at".into(), json!(since));
            // A packet arrived; the run did not finish. Not a silence.
            m.insert("silent_for_minutes".into(), Value::Null);
            m.insert("unfinished".into(), json!(true));
            m.insert("unfinished_job".into(), json!(job));
            m.insert("unfinished_title".into(), json!(title));
            m.insert("unfinished_since".into(), json!(since));
            m.insert("unfinished_for_minutes".into(), json!(open_min));
            m.insert("unfinished_threshold_minutes".into(), json!(bound_min));
        }
        Verdict::Undetermined { reason } => {
            m.insert("expected_interval_minutes".into(), json!("undetermined"));
            m.insert("undetermined_reason".into(), json!(reason));
        }
    }
    m
}

/// The urgent packet one silent kind becomes.
pub fn alarm_body(
    w: &Watched,
    v: &Verdict,
    evidence: &str,
    now: DateTime<Utc>,
    owner: &str,
) -> Value {
    let label = &w.label;
    let mut metadata = measurement(w, v, now);
    metadata.insert("area".into(), json!("estate-observation"));
    metadata.insert("cadence_silence".into(), json!(silence_key(label)));
    metadata.insert("reporter".into(), json!("cadence.silence.sweep"));
    metadata.insert(
        "detail".into(),
        json!(format!(
            "Raised by cadence.silence.sweep (backlog ecca2f43): {}. {} This alarm UPDATES \
             itself on each daily pass and CLOSES itself (`stale`) the moment a packet of \
             `{label}` arrives again — or, once a person has routed it somewhere the machine \
             may not close, says RECOVERED on the packet — so if it is still open without \
             that, the cadence is still quiet. \
             Precedent for why this exists: maintenance-ml-inference-batch died in \
             ExecStartPre for 23 nights (e109f57e) and the five-minute \
             maintenance-estate-observe-units observer was quiet for four days (408c81f6); \
             both were found by hand, as was the nineteen-day mirror drift the suppression \
             half of this sweep exists for (cf0f5e2d). Evidence: {evidence}.",
            headline(label, v),
            remedy(label, v)
        )),
    );
    json!({
        "kind": "backlog-item",
        "title": alarm_title(label, v),
        "subject": {"subject_kind": "custom", "id": "bosspipeline"},
        // The platform owner as the registry answers it, or nobody for
        // the jobs API to resolve from the kind's owner_role (3c23662d).
        "owner_id": owner,
        "priority": "critical",
        "status": "open",
        "tags": [],
        "metadata": super::common::with_lane(Value::Object(metadata), InputChannel::Telemetry),
    })
}

fn alarm_title(label: &str, v: &Verdict) -> String {
    match v {
        Verdict::Fresh => format!("CADENCE OK: {label}"),
        Verdict::Silent { age_min, .. } => format!(
            "CADENCE SILENT: {label} — no packet for {}",
            human_minutes(*age_min)
        ),
        Verdict::NeverFiled { .. } => {
            format!("CADENCE SILENT: {label} — no packet has ever arrived")
        }
        // Never filed as a packet (`is_finding` is false); the title
        // exists so a clear's evidence and a log line have one wording.
        Verdict::NotYetDue { first_slot_by, .. } => {
            format!("CADENCE NOT YET DUE: {label} — first slot by {first_slot_by}")
        }
        // A blocked cadence reads differently from a dead one on
        // purpose: the title carries the remedy's shape, because the
        // operator's next move is a packet, not a host.
        Verdict::Suppressed { blocked_min, .. } => format!(
            "CADENCE SUPPRESSED: {label} — its own guard held {} by an open packet",
            human_minutes(*blocked_min)
        ),
        // The packet is in the title: it is the record of the run that
        // died, and the operator's first read.
        Verdict::Unfinished { open_min, job, .. } => format!(
            "CADENCE UNFINISHED: {label} — packet {job} open {} with no verdict",
            human_minutes(*open_min)
        ),
        Verdict::Undetermined { .. } => {
            format!("CADENCE UNDECLARED: {label} — expected interval cannot be read")
        }
    }
}

/// The metadata merge that refreshes a STANDING alarm instead of
/// filing a twin. `PATCH /api/jobs/{id}/metadata` merges top-level
/// keys, so this is exactly the fields that change between passes.
///
/// A standing recovery note ([`recovered_patch`]) is withdrawn beside
/// it when the cadence goes quiet again — a routed alarm the machine
/// could not close is told RECOVERED, and that note is then false
/// (a2d8bad3) — by `alarm_item`, which records that relapse as an
/// occurrence on the alarm (backlog f4b0ad41), rather than here.
fn refresh_patch(w: &Watched, v: &Verdict, now: DateTime<Utc>, block_absent: bool) -> Value {
    let mut fields = measurement(w, v, now);
    // A merge keeps omitted keys. Only a completed guard read (or a
    // declaration with no guard) can replace the earlier block instance;
    // a failed read must not turn that old evidence into an all-clear.
    if block_absent {
        fields.insert("suppressed".into(), json!(false));
        for key in [
            "suppressed_by_job",
            "suppressed_by_title",
            "suppressed_since",
            "suppressed_for_minutes",
            "past_suppression_threshold",
        ] {
            fields.insert(key.into(), Value::Null);
        }
    }
    // The same for a standing UNFINISHED reading (6aa68b63): a finding
    // that is now something else must not keep naming a packet whose run
    // it no longer measured as unfinished.
    if !matches!(v, Verdict::Unfinished { .. }) {
        fields.insert("unfinished".into(), json!(false));
        for key in [
            "unfinished_job",
            "unfinished_title",
            "unfinished_since",
            "unfinished_for_minutes",
            "unfinished_threshold_minutes",
        ] {
            fields.insert(key.into(), Value::Null);
        }
    }
    Value::Object(fields)
}

/// The merge onto a standing alarm whose cadence came back but which
/// the machine may not close — routed to design, or to a step an
/// executor holds ([`Retraction::Annotate`], backlog a2d8bad3). Today's
/// measurement plus the recovery, so the packet stops showing the day
/// it was raised: a6a4ae18's `last_measured_at` stayed at 2026-09-20
/// for three days after its cadence returned.
pub fn recovered_patch(w: &Watched, v: &Verdict, now: DateTime<Utc>, why_open: &str) -> Value {
    let mut m = measurement(w, v, now);
    m.extend(recovery_note(
        &arriving_again(&w.label, v),
        CLEARED_BY,
        &now.to_rfc3339(),
        why_open,
    ));
    Value::Object(m)
}

/// The sentence both a close and a recovery note state.
fn arriving_again(label: &str, v: &Verdict) -> String {
    format!(
        "cadence.silence.sweep re-measured `{label}` and it is arriving again: {}.",
        match v {
            Verdict::Fresh => "its newest packet is inside the declared window".to_string(),
            other => headline(label, other),
        }
    )
}

/// The fields that CLOSE a standing alarm when the kind starts
/// arriving again — at `triage`, or at the `build`/`measure` a person
/// routed it to (`common::retraction`, a2d8bad3). `disposition =
/// "stale"` is the backlog-item terminal titled "Closed — the claim no
/// longer holds", which is precisely true: the cadence is no longer
/// silent.
///
/// ONLY these: they ride the step merge door, which keeps every key the
/// step holds (`authority_role` among them) — the caller used to carry
/// the step's own keys through for a PUT that replaced them wholesale
/// (backlog e39a9d2a).
pub fn clear_step_fields(label: &str, v: &Verdict) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("disposition".into(), json!("stale"));
    fields.insert(
        "evidence".into(),
        json!(format!(
            "{} The claim this alarm carried no longer holds; closed by machine, not by \
             judgement.",
            arriving_again(label, v)
        )),
    );
    fields.insert("cleared_by".into(), json!(CLEARED_BY));
    fields
}

// ---------------------------------------------------------------------------
// The shell
// ---------------------------------------------------------------------------

#[async_trait]
impl Handler for CadenceSilenceSweep {
    fn name(&self) -> &'static str {
        "cadence.silence.sweep"
    }

    async fn invoke(
        &self,
        args: &[(String, boss_dispatcher::rules::expr::Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let watched = watched_cadences(args, &self.rules);
        if watched.is_empty() {
            // A sweep declaring nothing watches nothing, and would
            // report "all clear" forever. That is the silent-check
            // class this handler exists to end, so it is an error —
            // stated through the shared floor since 86ebf7fc, which is
            // where the reasoning lives now that a second handler
            // (retro.open) refuses its empty roster the same way.
            return Err(empty_roster_refusal(
                self.name(),
                "cadence",
                "the rule row declares no `interval_minutes.<kind>` args AND no enforced clock \
                 rule spawns a packet on a schedule",
            ));
        }
        // THE ANCHOR EVERY AGE IS MEASURED AGAINST, DEFINED ON PURPOSE
        // (backlog 2b03a2df). The sweep's rule fires as `clock.day`, which
        // carries its day and no instant (eabc5943), so the anchor is the
        // midnight that day fell due — a fact of the calendar, the same on
        // every replay — not the clock service at the moment the
        // dispatcher consumed the firing, which a catch-up or redelivery
        // moves and then writes into `silent_for_minutes`. A firing that
        // carries an instant keeps it; one with neither is refused.
        let now = ctx.firing_instant_or_day_start()?;
        let evidence = format!(
            "cadence.silence.sweep firing on rule {} (event {} / topic {})",
            ctx.rule_name, ctx.triggering_event_id, ctx.triggering_topic
        );

        // Best-effort accumulator, the estate alarm's posture: one
        // cadence's failed read must never block every other cadence.
        // Every sub-op that failed surfaces as ONE error at the end, so
        // a transient still NAKs for retry (dedup makes the retry
        // idempotent) while every alarm that COULD raise, did.
        let mut errors: Vec<String> = Vec::new();
        let mut findings: Vec<(&Watched, Verdict, bool)> = Vec::new();
        let mut clear: Vec<(&Watched, Verdict)> = Vec::new();

        for w in &watched {
            // An undetermined declaration needs no read: the finding is
            // that we cannot measure it.
            if let Declared::Undetermined(_) = &w.declared {
                findings.push((w, verdict(&w.declared, None, None, now), false));
                continue;
            }
            // A listing with no `data` array fails like a failed read:
            // read as zero rows it said "this kind never filed", which is
            // a silence finding raised on the far side's bad answer
            // (d4698bc2).
            let rows: Vec<Value> = match get_json(
                &self.client,
                &format!("{}{}", self.base(), w.newest_packet_path()),
                &ctx.rule_name,
            )
            .await
            .and_then(|l| {
                rows_or_refuse(
                    &l,
                    &format!("the newest-packet read ({})", w.newest_packet_path()),
                )
                .map_err(HandlerError::Downstream)
            }) {
                Ok(rows) => rows,
                Err(e) => {
                    errors.push(format!(
                        "newest-packet read for {} failed; other cadences still swept: {e}",
                        w.label
                    ));
                    continue;
                }
            };
            let newest = newest_packet_at(&rows);
            // No packet ever gets ONE more read: when was the kind
            // declared? Silence starts there, not at the beginning of
            // time (48690ed6). A failed read still judges — loud, from
            // the beginning of time, and says so — because losing the
            // declaration is better than losing the alarm; the error
            // NAKs the pass so the next one reads it again.
            let declared_at = if newest.is_none() {
                match get_json(
                    &self.client,
                    &format!("{}{}", self.base(), w.declaration_path()),
                    &ctx.rule_name,
                )
                .await
                {
                    Ok(versions) => {
                        let kind = declared_at(versions.as_array().map_or(&[], Vec::as_slice));
                        w.measured_from(kind)
                    }
                    Err(e) => {
                        errors.push(format!(
                            "declaration read for {} failed, so its silence is measured from \
                             the beginning of time: {e}",
                            w.label
                        ));
                        None
                    }
                }
            } else {
                None
            };
            let mut v = verdict(&w.declared, newest, declared_at, now);
            // A timer chore's newest packet is also asked whether its RUN
            // finished: opened is not done (backlog 6aa68b63). Read off the
            // same row, so it costs no request.
            if w.judges_its_run()
                && let Declared::Minutes(interval_min) = w.declared
                && let Some(run) = unfinished_run(&rows)
            {
                v = left_unfinished(v, interval_min, &run, now);
            }
            let mut block_absent = w.guard.is_none();
            // A silence with a guard gets ONE more question: is the
            // cadence blocked rather than dead? Asked only when there is
            // already a finding — a cadence arriving on time needs no
            // explanation — so the common pass costs nothing.
            if v.is_finding()
                && let Some(Guard::OpenPacket {
                    kind,
                    subject,
                    source,
                }) = &w.guard
            {
                match self
                    .blocking_packet(kind, subject, source, &ctx.rule_name)
                    .await
                {
                    Ok(Some(block)) => v = explained_by(v, &block, now),
                    Ok(None) => block_absent = true,
                    Err(e) => {
                        // The silence still raises, as an UNEXPLAINED
                        // one — losing the explanation is better than
                        // losing the alarm.
                        errors.push(format!(
                            "guard read for {} failed, so its silence is reported \
                             unexplained: {e}",
                            w.label
                        ));
                    }
                }
            }
            if v.is_finding() {
                findings.push((w, v, block_absent));
            } else if v.is_explained() {
                // Quiet on purpose: the guard is holding it and has not
                // held it long enough to be the defect. Neither raise
                // nor clear — clearing would claim the cadence is
                // arriving again, which is not what was measured.
                tracing::info!(
                    cadence = %w.label,
                    "cadence.silence.sweep: suppressed by an open packet, inside the window"
                );
            } else {
                if let Verdict::NotYetDue { .. } = &v {
                    // The sweep's READING of a kind that owes nothing
                    // yet — logged so the journal shows it was looked
                    // at, and cleared like a fresh kind so a premature
                    // alarm (8f9df2b1's shape) closes itself.
                    tracing::info!(
                        cadence = %w.label,
                        reading = %headline(&w.label, &v),
                        "cadence.silence.sweep: no packet yet and none owed yet"
                    );
                }
                clear.push((w, v));
            }
        }

        // ONE bounded dedup read answers three questions: which alarms
        // are open (update, don't twin), which were settled by a human
        // inside the window (stay quiet), and which standing alarms
        // belong to a kind that came back (close them).
        //
        // `metadata_has=cadence_silence` narrows it to the only packets
        // all three questions read (backlog c5ac71de, the sibling of the
        // estate alarm's dde64482). Without it every backlog-item of the
        // week counted toward the page: on 2026-09-26 that was 1054 rows,
        // 3 of them cadence alarms, so the HOLD below engaged on every
        // pass and no CADENCE SILENT or SUPPRESSED alarm could be filed.
        // The HOLD stays as the fail-safe; it now needs a thousand
        // cadence alarms in a week to engage.
        let listing = get_json(
            &self.client,
            &format!(
                "{}/api/jobs?kind=backlog-item&closed_within={SETTLED_DAYS}&metadata_has=cadence_silence&full=true&limit={DEDUP_PAGE}",
                self.base()
            ),
            &ctx.rule_name,
        )
        .await;
        let body = match listing {
            Ok(b) => b,
            Err(e) => {
                errors.push(format!(
                    "dedup fetch failed; {} finding(s) held for retry to avoid duplicate alarms ({e})",
                    findings.len()
                ));
                return finish(errors);
            }
        };
        // No `data` array was held before only by accident of the
        // truncation check below (a count with no rows looks short); it
        // is refused now for what it is (d4698bc2).
        let rows: Vec<Value> = match rows_or_refuse(&body, "the dedup read (GET /api/jobs)") {
            Ok(rows) => rows,
            Err(why) => {
                errors.push(format!(
                    "{why}; {} finding(s) held for retry to avoid duplicate alarms",
                    findings.len()
                ));
                return finish(errors);
            }
        };
        // The list's own `total` is authoritative over the page length;
        // a missing `total` is treated as truncated (fail-safe).
        let complete = body
            .get("total")
            .and_then(Value::as_u64)
            .map(|t| usize::try_from(t).unwrap_or(usize::MAX))
            .is_some_and(|total| dedup_page_complete(rows.len(), total));
        if !complete {
            errors.push(format!(
                "dedup read truncated ({} rows, total {:?}); {} finding(s) held for retry to \
                 avoid duplicate alarms",
                rows.len(),
                body.get("total").and_then(Value::as_u64),
                findings.len()
            ));
            return finish(errors);
        }

        let (open_rows, closed_rows): (Vec<Value>, Vec<Value>) = rows
            .into_iter()
            .partition(|j| j.get("status").and_then(Value::as_str) == Some("open"));
        let open = open_alarms(&open_rows);
        let settled = settled_recently(&closed_rows, now);

        // Raise or refresh, one packet per quiet cadence.
        let owner = owner_for_filing(self.owner.as_ref(), &ctx.rule_name).await;
        for (w, v, block_absent) in &findings {
            let label = &w.label;
            let key = silence_key(label);
            let existing = open.get(&key);
            if existing.is_some_and(|e| e.get("id").and_then(Value::as_str).is_none()) {
                errors.push(format!("open alarm for {label} has no id; not refreshed"));
                continue;
            }
            if existing.is_none() && settled.contains(&key) {
                tracing::info!(cadence = %label, "cadence.silence.sweep: settled by a human inside the window — not re-raising");
                continue;
            }
            // Through the one helper every alarm raises with (backlog
            // f4b0ad41): a standing alarm takes today's measurement, and
            // a silence back on one told it had RECOVERED is an
            // occurrence that withdraws the note.
            let refresh = match refresh_patch(w, v, now, *block_absent) {
                Value::Object(m) => m,
                _ => Default::default(),
            };
            let occ = Occurrence::new(now.to_rfc3339(), headline(label, v));
            match alarm_item::raise(
                &self.client,
                self.base(),
                existing,
                alarm_body(w, v, &evidence, now, &owner),
                &occ,
                refresh,
                &ctx.rule_name,
            )
            .await
            {
                Ok(Raised::Filed(_)) => {
                    tracing::info!(cadence = %label, "cadence.silence.sweep raised a packet");
                }
                Ok(_) => {
                    tracing::info!(cadence = %label, "cadence.silence.sweep refreshed a standing alarm");
                }
                Err(e) if existing.is_some() => {
                    errors.push(format!("refresh of the open alarm for {label} failed: {e}"));
                }
                Err(e) => {
                    errors.push(format!(
                        "raise for {label} failed; other findings still raised: {e}"
                    ));
                }
            }
        }

        // A cadence that came back closes its own alarm.
        for (w, v) in &clear {
            let label = &w.label;
            let Some(existing) = open.get(&silence_key(label)) else {
                continue;
            };
            let Some(id) = existing.get("id").and_then(Value::as_str) else {
                errors.push(format!("open alarm for {label} has no id; not cleared"));
                continue;
            };
            // The step the packet is WAITING ON, not always triage: a
            // person may already have routed it (a2d8bad3).
            match retraction(existing) {
                None => {
                    errors.push(format!(
                        "open alarm for {label} has no `{TRIAGE_SLUG}` step; cannot close itself"
                    ));
                }
                // The fields through the step merge door, then the flip
                // (e39a9d2a).
                Some(Retraction::Complete { slug, step_id }) => {
                    if let Err(e) = complete_step(
                        &self.client,
                        self.base(),
                        id,
                        &step_id,
                        clear_step_fields(label, v),
                        &ctx.rule_name,
                    )
                    .await
                    {
                        errors.push(format!(
                            "auto-close of the alarm for {label} at its `{slug}` step failed: {e}"
                        ));
                        continue;
                    }
                    tracing::info!(cadence = %label, step = %slug, "cadence.silence.sweep closed its own alarm — the cadence is arriving again");
                }
                Some(Retraction::Annotate { why_open }) => {
                    if let Err(e) = write_json(
                        &self.client,
                        reqwest::Method::PATCH,
                        &format!("{}/api/jobs/{id}/metadata", self.base()),
                        &recovered_patch(w, v, now, &why_open),
                        &ctx.rule_name,
                    )
                    .await
                    {
                        errors.push(format!(
                            "recovery note on the routed alarm for {label} failed: {e}"
                        ));
                        continue;
                    }
                    tracing::info!(cadence = %label, why_open = %why_open, "cadence.silence.sweep: the cadence is arriving again; told the routed alarm it has recovered");
                }
            }
        }

        finish(errors)
    }
}

/// One aggregated exit: every alarm that could raise did; any sub-op
/// that failed NAKs the firing for redelivery, where dedup makes the
/// retry idempotent.
fn finish(errors: Vec<String>) -> Result<(), HandlerError> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(HandlerError::Downstream(format!(
            "cadence.silence.sweep: {} sub-operation(s) failed this pass (every alarm that \
             could raise did; the rest retry): {}",
            errors.len(),
            errors.join(" | ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::super::common::RECOVERED_AT;
    use super::*;
    use boss_dispatcher::rules::expr::Value as ExprValue;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s)
            .expect("test timestamp parses")
            .with_timezone(&Utc)
    }

    fn packet(opened_at: &str) -> Value {
        json!({
            "id": "pkt-1",
            "opened_on": &opened_at[..10],
            "metadata": {"chore": "x", "opened_at": opened_at},
        })
    }

    /// A timer-declared cadence, the shape every pre-existing alarm has.
    fn watched(kind: &str) -> Watched {
        Watched::from_arg(kind, Declared::Minutes(1440))
    }

    /// The image-freshness sweep as the registry holds it — the rule that
    /// went nine days dead behind its own guard (cf0f5e2d).
    fn image_freshness_rule() -> RawRule {
        RawRule {
            delivery_lane: None,
            name: "maintenance-sweep-image-freshness-daily".into(),
            on_event: None,
            schedule: Some(boss_dispatcher::rules::registry::RawSchedule {
                cadence: boss_core::calendar::Cadence::Daily,
                anchor_date: "2026-08-14".parse().expect("a date"),
                business_calendar: None,
            }),
            when: Some(r#"NOT open_job_exists("maintenance-sweep", "image-freshness")"#.into()),
            do_steps: vec![boss_dispatcher::rules::registry::RawDoStep {
                handler: "jobs.spawn".into(),
                args: [
                    ("kind".to_string(), r#""maintenance-sweep""#.to_string()),
                    ("subject".to_string(), r#""image-freshness""#.to_string()),
                ]
                .into_iter()
                .collect(),
            }],
            delay: None,
            version: 2,
            station: None,
            why: None,
        }
    }

    /// `check-suspended-chores-daily` as it landed in train #1685
    /// (2026-11-11): a NEW daily clock rule, no guard, anchored
    /// 2026-11-11, on the long-lived `ops-request` kind (backlog
    /// 428be0b3's second recurrence).
    fn suspended_chores_rule() -> RawRule {
        RawRule {
            delivery_lane: None,
            name: "check-suspended-chores-daily".into(),
            on_event: None,
            schedule: Some(boss_dispatcher::rules::registry::RawSchedule {
                cadence: boss_core::calendar::Cadence::Daily,
                anchor_date: "2026-11-11".parse().expect("a date"),
                business_calendar: None,
            }),
            when: None,
            do_steps: vec![boss_dispatcher::rules::registry::RawDoStep {
                handler: "jobs.spawn".into(),
                args: [
                    ("kind".to_string(), r#""ops-request""#.to_string()),
                    ("subject".to_string(), r#""suspended-chores""#.to_string()),
                ]
                .into_iter()
                .collect(),
            }],
            delay: None,
            version: 1,
            station: None,
            why: None,
        }
    }

    /// The open packet that held it: spawned 2026-09-01, never drained.
    fn blocking_packet() -> Value {
        json!({
            "id": "c7a48d7f-0000-0000-0000-000000000000",
            "status": "open",
            "title": "CI image freshness sweep",
            "opened_on": "2026-09-01",
            "metadata": {"opened_at": "2026-09-01T03:05:00+00:00", "target": "image-freshness"},
        })
    }

    // -- the declaration -------------------------------------------------

    #[test]
    fn declarations_read_prefixed_int_args_and_ignore_the_rest() {
        let args = vec![
            (
                "interval_minutes.maintenance-ml-inference-batch".to_string(),
                ExprValue::Int(1440),
            ),
            (
                "interval_minutes.maintenance-estate-observe-units".to_string(),
                ExprValue::Int(5),
            ),
            ("some_other_knob".to_string(), ExprValue::Int(7)),
        ];
        assert_eq!(
            declarations(&args),
            vec![
                (
                    "maintenance-estate-observe-units".to_string(),
                    Declared::Minutes(5)
                ),
                (
                    "maintenance-ml-inference-batch".to_string(),
                    Declared::Minutes(1440)
                ),
            ]
        );
    }

    /// FAIL-CLOSED. A declared kind whose interval cannot be read is a
    /// finding, never a silent skip — "I cannot tell whether this is
    /// silent" is exactly the state this sweep exists to end.
    #[test]
    fn an_unreadable_interval_is_reported_as_undetermined_not_skipped() {
        let args = vec![
            (
                "interval_minutes.maintenance-mystery".to_string(),
                ExprValue::String("soonish".into()),
            ),
            (
                "interval_minutes.maintenance-zero".to_string(),
                ExprValue::Int(0),
            ),
        ];
        let decls = declarations(&args);
        assert_eq!(decls.len(), 2, "neither declaration may vanish");
        for (kind, d) in &decls {
            assert!(
                matches!(d, Declared::Undetermined(_)),
                "{kind} must be undetermined, got {d:?}"
            );
            assert!(
                verdict(d, None, None, at("2026-09-08T12:00:00Z")).is_finding(),
                "{kind} must produce a finding"
            );
        }
    }

    // -- the measurement -------------------------------------------------

    #[test]
    fn the_exact_opened_at_stamp_wins_over_the_date() {
        let rows = vec![packet("2026-09-08T03:30:01+00:00")];
        assert_eq!(
            newest_packet_at(&rows),
            Some(at("2026-09-08T03:30:01Z")),
            "metadata.opened_at is the precise stamp"
        );
    }

    /// A date-only packet is read as the END of its day — the latest
    /// instant it could have opened, so the age is the SMALLEST
    /// consistent with the data and a date-only row can never
    /// manufacture a false alarm.
    #[test]
    fn a_date_only_packet_is_read_generously() {
        let rows = vec![json!({"id": "p", "opened_on": "2026-09-06"})];
        assert_eq!(newest_packet_at(&rows), Some(at("2026-09-06T23:59:59Z")));
    }

    #[test]
    fn no_rows_means_no_newest() {
        assert_eq!(newest_packet_at(&[]), None);
    }

    // -- the decision ----------------------------------------------------

    /// THE headline case, in the numbers that were actually measured:
    /// the five-minute unit observer whose newest packet was opened
    /// 2026-09-04 and never followed (backlog 408c81f6).
    #[test]
    fn a_kind_silent_past_twice_its_interval_is_a_finding() {
        let now = at("2026-09-08T12:00:00Z");
        let v = verdict(
            &Declared::Minutes(5),
            newest_packet_at(&[packet("2026-09-04T09:15:00+00:00")]),
            None,
            now,
        );
        match v {
            Verdict::Silent {
                interval_min,
                age_min,
                ..
            } => {
                assert_eq!(interval_min, 5);
                assert_eq!(
                    age_min, 5925,
                    "four days two and three-quarter hours, in minutes"
                );
            }
            other => panic!("expected Silent, got {other:?}"),
        }
    }

    /// The ML batch's shape: the kind is declared and NO packet of it
    /// has ever been filed (23 nights of ExecStartPre failures,
    /// backlog e109f57e). A cadence with no history at all must alarm
    /// — "nothing to compare against" is the loudest finding, not an
    /// excuse to stay quiet.
    #[test]
    fn a_declared_kind_with_no_packet_at_all_is_a_finding() {
        let v = verdict(
            &Declared::Minutes(1440),
            None,
            None,
            at("2026-09-08T12:00:00Z"),
        );
        assert_eq!(
            v,
            Verdict::NeverFiled {
                interval_min: 1440,
                declared_at: None
            }
        );
        assert!(v.is_finding());
    }

    /// THE measured false alarm (backlog 48690ed6): the nightly
    /// playground crawl's CronJob landed 2026-09-18 23:18Z (#463,
    /// schedule 45 4 * * *) and at 00:40Z — eighty-two minutes later,
    /// four hours before its first slot — the sweep raised "no packet
    /// has ever arrived" (8f9df2b1). A kind declared minutes ago cannot
    /// be silent yet: its silence starts at its first slot, which the
    /// interval bounds at one interval after the declaration.
    #[test]
    fn a_kind_declared_minutes_ago_with_its_first_slot_hours_away_is_not_yet_due() {
        let declared = at("2026-09-18T23:18:00Z");
        let now = at("2026-09-19T00:40:00Z");
        let v = verdict(&Declared::Minutes(1440), None, Some(declared), now);
        match &v {
            Verdict::NotYetDue {
                interval_min,
                declared_at,
                first_slot_by,
                silent_at,
                first_slot_passed,
            } => {
                assert_eq!(*interval_min, 1440);
                assert_eq!(declared_at, "2026-09-18T23:18:00+00:00");
                assert_eq!(first_slot_by, "2026-09-19T23:18:00+00:00");
                assert_eq!(
                    silent_at, "2026-09-21T23:18:00+00:00",
                    "silent only after 2x the interval past the first slot"
                );
                assert!(!first_slot_passed);
            }
            other => panic!("expected NotYetDue, got {other:?}"),
        }
        assert!(!v.is_finding(), "a reading, not an alarm");
        assert!(!v.is_explained());
        let line = headline("maintenance-playground-crawl", &v);
        assert!(
            line.contains("not yet due (first slot by 2026-09-19T23:18:00+00:00)"),
            "{line}"
        );
    }

    /// Past its first slot but inside its window the kind is DUE, not
    /// silent — the same one-missed-firing-is-weather reading a packet
    /// gets. Still a reading: nothing has arrived, so the headline must
    /// not say "not yet due" either.
    #[test]
    fn a_kind_past_its_first_slot_but_inside_the_window_is_a_reading_not_a_finding() {
        let declared = at("2026-09-18T23:18:00Z");
        let now = at("2026-09-20T12:00:00Z");
        let v = verdict(&Declared::Minutes(1440), None, Some(declared), now);
        match &v {
            Verdict::NotYetDue {
                first_slot_passed, ..
            } => assert!(first_slot_passed),
            other => panic!("expected NotYetDue, got {other:?}"),
        }
        assert!(!v.is_finding());
        let line = headline("maintenance-playground-crawl", &v);
        assert!(!line.contains("not yet due"), "{line}");
        assert!(line.contains("inside its window"), "{line}");
    }

    /// Two intervals past the first slot with no packet is the ML
    /// batch's shape again — raised, and the alarm carries the
    /// declaration instant it was measured from.
    #[test]
    fn a_kind_whose_first_slot_passed_two_intervals_ago_with_no_packet_is_raised() {
        let declared = at("2026-09-18T23:18:00Z");
        // first slot by 09-19 23:18; 2x1440 past that is 09-21 23:18.
        let now = at("2026-09-21T23:19:00Z");
        let v = verdict(&Declared::Minutes(1440), None, Some(declared), now);
        assert_eq!(
            v,
            Verdict::NeverFiled {
                interval_min: 1440,
                declared_at: Some("2026-09-18T23:18:00+00:00".into()),
            }
        );
        assert!(v.is_finding());
        // One minute earlier it is still inside the window.
        assert!(
            !verdict(
                &Declared::Minutes(1440),
                None,
                Some(declared),
                at("2026-09-21T23:18:00Z")
            )
            .is_finding()
        );
    }

    /// The declaration instant on the record is the kind's EARLIEST
    /// workflow version — a re-versioned kind was declared when v1
    /// landed, not when v3 did.
    #[test]
    fn the_declaration_instant_is_the_earliest_workflow_version() {
        let versions = vec![
            json!({"kind": "k", "version": 2, "created_at": "2026-09-18T23:18:00Z"}),
            json!({"kind": "k", "version": 1, "created_at": "2026-09-10T08:00:00Z"}),
            json!({"kind": "k", "version": 3}),
        ];
        assert_eq!(declared_at(&versions), Some(at("2026-09-10T08:00:00Z")));
        assert_eq!(declared_at(&[]), None);
    }

    /// THE PIN of backlog 428be0b3: a new clock rule on an old kind is
    /// measured from the LATER of the kind's first version and its own
    /// anchor. `ops-request` was declared 2026-09-16T23:54:56Z;
    /// `check-suspended-chores-daily` is anchored 2026-11-11 and was swept
    /// at 2026-11-12T00:01:49Z with no packet yet. That is NOT YET DUE
    /// (first slot by 11-12 00:00, silent at 11-14 00:00), not NEVER
    /// FILED, and it raises once its own window has run out.
    #[test]
    fn a_new_clock_rule_on_an_old_kind_is_measured_from_its_anchor() {
        let kind_declared = declared_at(&[json!({
            "kind": "ops-request", "version": 1, "created_at": "2026-09-16T23:54:56Z"
        })]);
        let roster = watched_cadences(&[], &[suspended_chores_rule()]);
        let w = &roster[0];
        assert_eq!(w.label, "ops-request/suspended-chores");
        let from = w.measured_from(kind_declared);
        assert_eq!(from, Some(at("2026-11-11T00:00:00Z")));

        let v = verdict(&w.declared, None, from, at("2026-11-12T00:01:49Z"));
        assert_eq!(
            v,
            Verdict::NotYetDue {
                interval_min: 1440,
                declared_at: "2026-11-11T00:00:00+00:00".into(),
                first_slot_by: "2026-11-12T00:00:00+00:00".into(),
                silent_at: "2026-11-14T00:00:00+00:00".into(),
                first_slot_passed: true,
            }
        );
        assert!(!v.is_finding(), "the first due day is not a silence");

        // Still never filed after its own window: raised, from the anchor.
        assert_eq!(
            verdict(&w.declared, None, from, at("2026-11-14T00:00:01Z")),
            Verdict::NeverFiled {
                interval_min: 1440,
                declared_at: Some("2026-11-11T00:00:00+00:00".into()),
            }
        );
    }

    /// The anchor only ever RAISES the floor. A cadence with no anchor (a
    /// timer arg) keeps today's judgement from the kind's first version;
    /// an anchor older than the kind leaves the kind's instant; and an
    /// unreadable kind stays unread, so its loud judgement is kept.
    #[test]
    fn a_cadence_without_a_later_anchor_keeps_the_kinds_declaration() {
        let kind_declared = Some(at("2026-09-16T23:54:56Z"));
        let now = at("2026-11-12T00:01:49Z");

        let timer = watched("ops-request");
        assert_eq!(timer.anchor, None);
        assert_eq!(timer.measured_from(kind_declared), kind_declared);
        assert_eq!(
            verdict(
                &timer.declared,
                None,
                timer.measured_from(kind_declared),
                now
            ),
            Verdict::NeverFiled {
                interval_min: 1440,
                declared_at: Some("2026-09-16T23:54:56+00:00".into()),
            }
        );

        // image-freshness is anchored 2026-08-14, before its kind.
        let roster = watched_cadences(&[], &[image_freshness_rule()]);
        let old_anchor = &roster[0];
        assert_eq!(old_anchor.anchor, Some(at("2026-08-14T00:00:00Z")));
        assert_eq!(old_anchor.measured_from(kind_declared), kind_declared);

        let roster = watched_cadences(&[], &[suspended_chores_rule()]);
        assert_eq!(roster[0].measured_from(None), None);
    }

    #[test]
    fn a_kind_with_fresh_packets_is_not_a_finding() {
        let now = at("2026-09-08T12:00:00Z");
        // A daily chore that ran this morning.
        let v = verdict(
            &Declared::Minutes(1440),
            newest_packet_at(&[packet("2026-09-08T03:30:01+00:00")]),
            None,
            now,
        );
        assert_eq!(v, Verdict::Fresh);
        assert!(!v.is_finding());
    }

    /// ONE missed firing is weather. The threshold is 2x, so a daily
    /// chore that skipped exactly one night stays quiet.
    #[test]
    fn exactly_one_missed_interval_is_still_fresh() {
        let now = at("2026-09-08T12:00:00Z");
        let v = verdict(
            &Declared::Minutes(1440),
            Some(at("2026-09-06T13:00:00Z")), // 2820 minutes, under 2880
            None,
            now,
        );
        assert_eq!(v, Verdict::Fresh);
    }

    /// A five-minute chore is NOT judged on a ten-minute window: this
    /// sweep fires once a sim-day, and a deploy roll during that one
    /// pass would read as a dead observer. The floor is six hours —
    /// seventy-two missed firings — and it binds only for the fast
    /// cadences, never for a daily one.
    #[test]
    fn a_fast_cadence_gets_a_floor_so_the_daily_sweep_cannot_cry_wolf() {
        assert_eq!(silence_window_min(5), MIN_SILENCE_WINDOW_MIN);
        assert_eq!(silence_window_min(10), MIN_SILENCE_WINDOW_MIN);
        assert_eq!(
            silence_window_min(1440),
            2880,
            "the floor never binds daily"
        );

        let now = at("2026-09-08T12:00:00Z");
        // Twenty minutes quiet — four missed firings of a five-minute
        // observer, and nothing worth waking anyone for.
        assert_eq!(
            verdict(
                &Declared::Minutes(5),
                Some(at("2026-09-08T11:40:00Z")),
                None,
                now
            ),
            Verdict::Fresh
        );
        // Seven hours quiet is past the floor, and the same observer's
        // real four-day silence is far past it.
        assert!(
            verdict(
                &Declared::Minutes(5),
                Some(at("2026-09-08T05:00:00Z")),
                None,
                now
            )
            .is_finding()
        );
    }

    // -- idempotence -----------------------------------------------------

    /// A second pass over the same silence must UPDATE the standing
    /// alarm, not file a twin. The mechanism is the dedup key: the
    /// open packet already carries it, so the raise path never runs.
    #[test]
    fn a_second_pass_finds_the_open_alarm_by_its_key() {
        let now = at("2026-09-09T12:00:00Z");
        let kind = "maintenance-ml-inference-batch";
        let v = Verdict::NeverFiled {
            interval_min: 1440,
            declared_at: None,
        };
        let raised = alarm_body(
            &watched(kind),
            &v,
            "first pass",
            at("2026-09-08T12:00:00Z"),
            "emp-owner",
        );
        // The packet as the jobs API would list it back.
        let open = json!({
            "id": "alarm-1",
            "status": "open",
            "kind": "backlog-item",
            "metadata": raised["metadata"].clone(),
            "steps": [{"id": "s-1", "spec_slug": "triage", "status": "ready",
                "metadata": {"authority_role": "platform-admin"}}],
        });
        let index = open_alarms(&[open]);
        assert!(
            index.contains_key(&silence_key(kind)),
            "the raised packet must be found by the same key the next pass computes"
        );

        // And the refresh carries the NEW measurement, so a standing
        // alarm shows today's age rather than the day it was raised.
        let patch = refresh_patch(&watched(kind), &v, now, true);
        assert_eq!(
            patch["last_measured_at"],
            json!(now.to_rfc3339()),
            "a refresh re-stamps the measurement"
        );
        assert_eq!(patch["cadence_kind"], json!(kind));
    }

    /// When the kind comes back, the alarm closes ITSELF: the
    /// `backlog-item` triage step completes with the `stale`
    /// disposition, whose terminal is titled "Closed — the claim no
    /// longer holds". The step's existing metadata survives because the
    /// fields ride the merge door and name none of it (e39a9d2a).
    #[test]
    fn a_returning_kind_closes_its_own_alarm_without_losing_step_metadata() {
        let open = json!({
            "id": "alarm-1",
            "status": "open",
            "steps": [
                {"id": "s-0", "spec_slug": "filed", "metadata": {}},
                {"id": "s-1", "spec_slug": "triage", "status": "ready",
                    "metadata": {"authority_role": "platform-admin"}}
            ],
        });
        let Some(Retraction::Complete { step_id, .. }) = retraction(&open) else {
            panic!("an untriaged alarm withdraws at its triage step");
        };
        assert_eq!(step_id, "s-1");
        let fields = clear_step_fields("maintenance-views-catchup", &Verdict::Fresh);
        assert_eq!(fields["disposition"], json!("stale"));
        assert_eq!(fields["cleared_by"], json!(CLEARED_BY));
        let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["cleared_by", "disposition", "evidence"],
            "its own fields only — the merge door keeps `authority_role`"
        );
    }

    /// Backlog a2d8bad3 — alarm a6a4ae18 as the jobs API held it: raised
    /// 2026-09-20, triaged to `build` the same morning, its cadence back
    /// from 2026-09-21. The sweep's only exit was the completed triage
    /// step; now it withdraws at the ready build step, with the build's
    /// own keys carried through and the machine's stamp on it.
    #[test]
    fn a_returning_kind_whose_alarm_was_routed_to_build_closes_at_the_build_step() {
        let open = json!({
            "id": "a6a4ae18-59ec-42c2-92d8-f6b9324fd533",
            "status": "open",
            "metadata": {"cadence_silence": silence_key("ops-request/github-mirror")},
            "steps": [
                {"id": "s-0", "spec_slug": "filed", "status": "completed", "metadata": {}},
                {"id": "s-1", "spec_slug": "triage", "status": "completed",
                 "metadata": {"authority_role": "platform-admin", "disposition": "build"}},
                {"id": "s-5", "spec_slug": "build", "status": "ready",
                 "metadata": {"authority_role": "platform-admin", "agent_profile": "builder"}}
            ],
        });
        let Some(Retraction::Complete { slug, step_id }) = retraction(&open) else {
            panic!("a ready build is where a routed alarm withdraws");
        };
        assert_eq!((slug.as_str(), step_id.as_str()), ("build", "s-5"));
        let fields = clear_step_fields("ops-request/github-mirror", &Verdict::Fresh);
        assert_eq!(
            fields["disposition"],
            json!("stale"),
            "build's `stale` routes to the terminal \"Closed — the claim no longer holds\""
        );
        assert_eq!(fields["cleared_by"], json!(CLEARED_BY));

        // And the machine's close on a HUMAN-routed packet is still a
        // machine clear: the triage step a person completed carries no
        // stamp, the build step does, and the stamp is what the settle
        // window reads — a cadence that goes quiet again re-raises.
        let mut closed = open.clone();
        closed["status"] = json!("closed");
        closed["closed_on"] = json!("2026-09-21");
        // The build step as the merge door leaves it: its own keys,
        // plus the fields.
        for (k, v) in &fields {
            closed["steps"][2]["metadata"][k] = v.clone();
        }
        let settled = settled_recently(&[closed], at("2026-09-22T00:00:00Z"));
        assert!(
            settled.is_empty(),
            "a machine clear at the build step must not suppress the next silence"
        );
    }

    /// The design route, or a build an executor holds, cannot be
    /// completed by the machine — so the packet is TOLD: the recovery
    /// and today's measurement, merged onto its metadata. a6a4ae18's
    /// `last_measured_at` stayed at the raise for three days.
    #[test]
    fn a_returning_kind_whose_alarm_cannot_be_closed_says_so_on_the_packet() {
        let now = at("2026-09-21T00:00:03Z");
        let w = watched("ops-request/github-mirror");
        let patch = recovered_patch(&w, &Verdict::Fresh, now, "triage routed it to `design`");
        assert_eq!(patch["last_measured_at"], json!(now.to_rfc3339()));
        assert_eq!(patch[RECOVERED_AT], json!(now.to_rfc3339()));
        assert_eq!(patch["recovered_by"], json!(CLEARED_BY));
        let text = patch["recovery"].as_str().expect("a sentence");
        assert!(text.contains("arriving again"), "{text}");
        assert!(text.contains("triage routed it to `design`"), "{text}");
        assert_eq!(
            patch["condition"],
            json!("ops-request/github-mirror is arriving on cadence"),
            "the condition line is today's, not the raise's"
        );
    }

    /// A cadence that goes quiet AGAIN while its alarm is open refreshes
    /// the alarm — and the refresh withdraws any recovery note, so the
    /// packet does not say RECOVERED over a live silence. The raise
    /// decides it (`alarm_item::plan`), and counts the relapse as an
    /// occurrence on the alarm (backlog f4b0ad41).
    #[test]
    fn a_refresh_withdraws_a_standing_recovery_note() {
        let v = Verdict::Silent {
            interval_min: 1440,
            age_min: 4000,
            last: "2026-09-19T00:00:00+00:00".into(),
        };
        let now = at("2026-09-22T00:00:00Z");
        let Value::Object(refresh) = refresh_patch(&watched("k"), &v, now, true) else {
            panic!("a refresh is a merge object");
        };
        let told = json!({"id": "alarm-1", "status": "open",
                          "metadata": {"cadence_silence": silence_key("k"),
                                       RECOVERED_AT: "2026-09-21T00:00:00Z",
                                       "recovered_by": CLEARED_BY, "recovery": "RECOVERED — ..."}});
        let occ = Occurrence::new(now.to_rfc3339(), headline("k", &v));
        let alarm_item::Plan::Patch {
            merge, appended, ..
        } = alarm_item::plan(Some(&told), json!({}), &occ, refresh)
        else {
            panic!("a told alarm going quiet again is written");
        };
        assert!(appended, "the relapse is an occurrence");
        let patch = Value::Object(merge);
        assert_eq!(patch["last_measured_at"], json!(now.to_rfc3339()));
        for key in [RECOVERED_AT, "recovered_by", "recovery"] {
            assert_eq!(
                patch[key],
                Value::Null,
                "{key} must be deleted by the merge"
            );
            assert!(
                patch.as_object().expect("object").contains_key(key),
                "{key} must be SENT as null — an absent key is left as it was"
            );
        }
    }

    /// A successful empty guard read replaces the old block instance;
    /// an unavailable guard must not manufacture that same answer.
    #[tokio::test]
    async fn a_guard_refresh_clears_only_an_authoritatively_absent_block() {
        use crate::handlers::listing_stub::{empty_listing, no_data_array, serve};
        let old = json!({
            "id": "standing-block", "status": "open",
            "metadata": {
                "cadence_silence": silence_key("maintenance-sweep/image-freshness"),
                "suppressed": true,
                "suppressed_by_job": "closed-holder",
                "suppressed_by_title": "the old holder",
                "suppressed_since": "2026-09-01T00:00:00Z",
                "suppressed_for_minutes": 12000,
                "past_suppression_threshold": true,
                "suppression_guard": "NOT open_job_exists(...)",
                "owned_decision": "keep this and the historical evidence"
            }
        });
        for (guard, absent, readable) in [
            (empty_listing(), true, true),
            (no_data_array(), false, false),
            (json!({"data": [], "total": 1}), false, false),
            (json!({"data": [], "total": null}), false, false),
            (
                json!({"data": [{"id": "unreadable-holder"}], "total": 1}),
                false,
                false,
            ),
            (
                json!({"data": [blocking_packet()], "total": 1}),
                false,
                true,
            ),
        ] {
            let stub = serve(vec![
                (
                    "/api/jobs?kind=backlog-item&metadata_has=cadence_silence",
                    json!({"data": [old.clone()], "total": 1}),
                ),
                (
                    "/api/jobs?kind=maintenance-sweep&status=open",
                    guard.clone(),
                ),
                (
                    "/api/jobs?kind=maintenance-sweep",
                    json!({"data": [packet("2026-09-01T00:00:00Z")], "total": 1}),
                ),
            ])
            .await;
            let handler = CadenceSilenceSweep {
                rules: vec![image_freshness_rule()],
                ..sweep(&stub.base)
            };
            let result = handler.invoke(&[], &sweep_ctx()).await;
            assert_eq!(
                result.is_ok(),
                readable,
                "guard={guard:?}, result={result:?}"
            );
            let sent = stub.sent();
            let patch = &sent
                .iter()
                .find(|(path, _)| path == "PATCH /api/jobs/standing-block/metadata")
                .expect("the current measurement refreshes the same alarm")
                .1;
            if absent {
                assert_eq!(patch["suppressed"], json!(false));
                for key in [
                    "suppressed_by_job",
                    "suppressed_by_title",
                    "suppressed_since",
                    "suppressed_for_minutes",
                    "past_suppression_threshold",
                ] {
                    assert_eq!(
                        patch.get(key),
                        Some(&Value::Null),
                        "{key} must be sent as null, not omitted by a merge"
                    );
                }
                assert!(
                    patch["condition"]
                        .as_str()
                        .unwrap()
                        .contains("has filed no packet")
                );
            } else {
                assert_ne!(
                    patch.get("suppressed"),
                    Some(&json!(false)),
                    "a failed or still-blocked guard cannot clear a recorded block"
                );
                if readable {
                    assert_eq!(
                        patch
                            .get("suppressed")
                            .unwrap_or(&old["metadata"]["suppressed"]),
                        &json!(true),
                        "{patch:?}"
                    );
                    assert_eq!(patch["suppressed_by_job"], blocking_packet()["id"]);
                } else {
                    for key in [
                        "suppressed_by_job",
                        "suppressed_by_title",
                        "suppressed_since",
                        "suppressed_for_minutes",
                        "past_suppression_threshold",
                    ] {
                        assert!(
                            patch.get(key).is_none(),
                            "an unread guard must preserve the previous {key}"
                        );
                    }
                }
            }
            assert!(
                patch.get("owned_decision").is_none(),
                "only measured keys are written"
            );
            assert!(
                !stub.writes().iter().any(|path| path == "POST /api/jobs"),
                "a refresh must not create a second alarm"
            );
        }
    }

    /// A close THIS SWEEP made must not suppress the next raise: a
    /// five-minute observer that comes back and goes quiet again
    /// inside the settle window is a NEW condition. A human's `stale`
    /// close does suppress, for SETTLED_DAYS.
    #[test]
    fn a_machine_clear_does_not_suppress_but_a_human_close_does() {
        let now = at("2026-09-09T12:00:00Z");
        let closed = |key: &str, cleared_by: Value| {
            json!({
                "id": "x", "status": "closed", "closed_on": "2026-09-08",
                "metadata": {"cadence_silence": key},
                "steps": [{"spec_slug": "triage", "metadata": {"disposition": "stale", "cleared_by": cleared_by}}],
            })
        };
        let rows = vec![
            closed("cadence-silence:by-machine", json!(CLEARED_BY)),
            closed("cadence-silence:by-human", Value::Null),
        ];
        let settled = settled_recently(&rows, now);
        assert!(
            !settled.contains("cadence-silence:by-machine"),
            "the sweep's own clear must not suppress the next genuine silence"
        );
        assert!(
            settled.contains("cadence-silence:by-human"),
            "an answer a human just gave stays settled"
        );
    }

    #[test]
    fn a_human_close_older_than_the_window_stops_suppressing() {
        let now = at("2026-09-30T12:00:00Z");
        let rows = vec![json!({
            "id": "x", "status": "closed", "closed_on": "2026-09-08",
            "metadata": {"cadence_silence": "cadence-silence:k"},
            "steps": [{"spec_slug": "triage", "metadata": {"disposition": "stale"}}],
        })];
        assert!(settled_recently(&rows, now).is_empty());
    }

    #[test]
    fn a_truncated_dedup_page_is_not_complete() {
        assert!(!dedup_page_complete(1000, 1204));
        assert!(dedup_page_complete(12, 12));
    }

    // -- the packet ------------------------------------------------------

    #[test]
    fn the_alarm_names_the_kind_its_interval_and_the_age() {
        let now = at("2026-09-08T12:00:00Z");
        let v = Verdict::Silent {
            interval_min: 5,
            age_min: 6165,
            last: "2026-09-04T09:15:00+00:00".into(),
        };
        let body = alarm_body(
            &Watched::from_arg("maintenance-estate-observe-units", Declared::Minutes(5)),
            &v,
            "evidence",
            now,
            "emp-owner",
        );
        let title = body["title"].as_str().expect("a title");
        assert!(
            title.contains("maintenance-estate-observe-units"),
            "{title}"
        );
        assert!(title.starts_with("CADENCE SILENT:"), "{title}");
        assert_eq!(body["priority"], json!("critical"));
        assert_eq!(body["metadata"]["expected_interval_minutes"], json!(5));
        assert_eq!(body["metadata"]["silent_for_minutes"], json!(6165));
        assert_eq!(
            body["metadata"]["last_packet_at"],
            json!("2026-09-04T09:15:00+00:00")
        );
        assert_eq!(
            body["metadata"]["cadence_silence"],
            json!("cadence-silence:maintenance-estate-observe-units")
        );
    }

    // -- the roster's two sources ----------------------------------------

    /// The timer kinds and the clock-rule cadences land in ONE roster,
    /// and a clock cadence is identified by kind AND subject — the
    /// distinction seven sibling sweep rules need.
    #[test]
    fn the_roster_merges_the_args_with_the_clock_rules() {
        let args = vec![(
            "interval_minutes.maintenance-backup".to_string(),
            ExprValue::Int(1440),
        )];
        let roster = watched_cadences(&args, &[image_freshness_rule()]);
        let labels: Vec<&str> = roster.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["maintenance-backup", "maintenance-sweep/image-freshness"]
        );

        let timer = &roster[0];
        assert_eq!(timer.source, Source::Args);
        assert_eq!(timer.guard, None, "a timer has no `when` to suppress it");
        assert_eq!(
            timer.newest_packet_path(),
            "/api/jobs?kind=maintenance-backup&limit=1"
        );

        let clock = &roster[1];
        assert_eq!(
            clock.source,
            Source::ClockRule("maintenance-sweep-image-freshness-daily".into())
        );
        assert_eq!(clock.declared, Declared::Minutes(1440));
        assert_eq!(
            clock.newest_packet_path(),
            "/api/jobs?kind=maintenance-sweep&subject_id=image-freshness&limit=1",
            "a clock cadence is measured per TARGET; six silent siblings hid behind the kind"
        );
    }

    /// §9a at runtime: one identity declared by both sources is trusted
    /// from neither. (CI pins the coarser case — an arg for a KIND a
    /// clock rule declares per subject — since one label cannot see it.)
    #[test]
    fn an_identity_declared_by_both_sources_is_undetermined() {
        let args = vec![(
            "interval_minutes.maintenance-sweep/image-freshness".to_string(),
            ExprValue::Int(1440),
        )];
        let roster = watched_cadences(&args, &[image_freshness_rule()]);
        assert_eq!(roster.len(), 1, "one identity stays one entry");
        assert!(
            matches!(roster[0].declared, Declared::Undetermined(_)),
            "{:?}",
            roster[0].declared
        );
        assert!(
            verdict(&roster[0].declared, None, None, at("2026-09-10T12:00:00Z")).is_finding(),
            "a double declaration is reported, not silently resolved"
        );
    }

    // -- suppression: a blocked cadence is not a dead one ----------------

    /// THE measured case. `maintenance-sweep/image-freshness` was silent
    /// nine days because the packet its own guard asks about was opened
    /// 2026-09-01 and never drained. Before this, that was reported as a
    /// plain silence — or rather, not reported at all, since the cadence
    /// was off the roster entirely.
    #[test]
    fn a_block_past_three_intervals_is_reported_as_suppression_and_names_the_packet() {
        let now = at("2026-09-10T03:05:00Z");
        let base = verdict(
            &Declared::Minutes(1440),
            newest_packet_at(&[blocking_packet()]),
            None,
            now,
        );
        assert!(matches!(base, Verdict::Silent { .. }), "{base:?}");

        let block = oldest_open_block(
            &[blocking_packet()],
            r#"NOT open_job_exists("maintenance-sweep", "image-freshness")"#,
        )
        .expect("the open packet is readable");
        let v = explained_by(base, &block, now);

        let Verdict::Suppressed {
            blocked_min,
            by_job,
            by_title,
            alarming,
            ..
        } = &v
        else {
            panic!("expected Suppressed, got {v:?}");
        };
        assert!(*alarming, "nine days is past three daily intervals");
        assert_eq!(*blocked_min, 12_960, "nine days, in minutes");
        assert_eq!(by_job, "c7a48d7f-0000-0000-0000-000000000000");
        assert_eq!(by_title, "CI image freshness sweep");
        assert!(v.is_finding());

        let (mut cadences, _) = clock_cadences(&[image_freshness_rule()]);
        let w = Watched::from_clock_rule(&cadences.remove(0));
        let body = alarm_body(&w, &v, "evidence", now, "emp-owner");
        let title = body["title"].as_str().expect("a title");
        assert!(title.starts_with("CADENCE SUPPRESSED:"), "{title}");
        assert!(
            title.contains("maintenance-sweep/image-freshness"),
            "{title}"
        );
        let meta = &body["metadata"];
        assert_eq!(meta["suppressed"], json!(true));
        assert_eq!(
            meta["suppressed_by_job"],
            json!("c7a48d7f-0000-0000-0000-000000000000"),
            "a verdict must name what failed — here, the packet to drain"
        );
        assert_eq!(meta["suppressed_since"], json!("2026-09-01T03:05:00+00:00"));
        assert_eq!(meta["suppression_threshold_minutes"], json!(4320));
        assert_eq!(meta["cadence_target"], json!("image-freshness"));
        assert_eq!(
            meta["cadence_declared_by"],
            json!("rule:maintenance-sweep-image-freshness-daily"),
            "the alarm says which registry row declares the cadence"
        );
        let detail = meta["detail"].as_str().expect("a detail");
        assert!(
            detail.contains("Drive that packet to a terminal"),
            "the remedy must be in the packet, not re-derived: {detail}"
        );
    }

    /// The guard doing its job says nothing. Yesterday's chore still
    /// open is exactly why the guard exists (0517387b) — an alarm there
    /// would fire on every healthy two-day chore and train operators to
    /// ignore it.
    #[test]
    fn a_block_inside_the_window_is_explained_and_stays_quiet() {
        let now = at("2026-09-10T12:00:00Z");
        let base = Verdict::Silent {
            interval_min: 1440,
            age_min: 4320, // three days
            last: "2026-09-07T12:00:00+00:00".into(),
        };
        let block = Block {
            job_id: "open-1".into(),
            title: "CI image freshness sweep".into(),
            opened: at("2026-09-08T12:00:00Z"), // two days
            guard: "NOT open_job_exists(...)".into(),
        };
        let v = explained_by(base, &block, now);
        assert!(!v.is_finding(), "{v:?}");
        assert!(v.is_explained(), "{v:?}");
    }

    /// A young block must not bury an old silence: quiet that predates
    /// the block is quiet the block cannot account for.
    #[test]
    fn a_silence_that_started_before_the_block_still_alarms() {
        let now = at("2026-09-10T12:00:00Z");
        let base = Verdict::Silent {
            interval_min: 1440,
            age_min: 14_400, // ten days
            last: "2026-08-31T12:00:00+00:00".into(),
        };
        let block = Block {
            job_id: "open-2".into(),
            title: "filed by hand an hour ago".into(),
            opened: at("2026-09-10T11:00:00Z"),
            guard: "NOT open_job_exists(...)".into(),
        };
        let v = explained_by(base, &block, now);
        assert!(
            v.is_finding(),
            "ten days of silence with a one-hour block is still a finding: {v:?}"
        );
    }

    /// `NeverFiled` is never explained away: for every shipped guard the
    /// blocking packet IS a packet of the measured identity, so "no
    /// packet ever" plus "a packet is open" is a contradiction to report.
    #[test]
    fn a_kind_that_never_filed_is_not_explained_by_a_block() {
        let now = at("2026-09-10T12:00:00Z");
        let block = Block {
            job_id: "open-3".into(),
            title: "x".into(),
            opened: at("2026-01-01T00:00:00Z"),
            guard: "g".into(),
        };
        let v = explained_by(
            Verdict::NeverFiled {
                interval_min: 1440,
                declared_at: None,
            },
            &block,
            now,
        );
        assert_eq!(
            v,
            Verdict::NeverFiled {
                interval_min: 1440,
                declared_at: None
            }
        );
        assert!(v.is_finding());
    }

    /// The block named is the OLDEST open packet — the one nobody
    /// drained, which is both the longest-standing block and the
    /// actionable remedy.
    #[test]
    fn the_oldest_open_packet_is_the_named_block() {
        let rows = vec![
            json!({"id": "newer", "title": "n", "metadata": {"opened_at": "2026-09-08T00:00:00+00:00"}}),
            json!({"id": "oldest", "title": "o", "metadata": {"opened_at": "2026-09-01T00:00:00+00:00"}}),
            json!({"id": "unreadable", "title": "u"}),
        ];
        let block = oldest_open_block(&rows, "g").expect("a block");
        assert_eq!(block.job_id, "oldest");
    }

    #[test]
    fn the_suppression_window_is_three_intervals_with_the_same_floor() {
        assert_eq!(suppression_window_min(1440), 4320);
        assert_eq!(suppression_window_min(5), MIN_SILENCE_WINDOW_MIN);
        assert!(
            suppression_window_min(1440) > silence_window_min(1440),
            "an explained silence gets more rope than an unexplained one"
        );
    }

    #[test]
    fn an_undetermined_declaration_files_a_distinct_alarm() {
        let now = at("2026-09-08T12:00:00Z");
        let v = Verdict::Undetermined {
            reason: "declared interval is a string, not a positive number of minutes".into(),
        };
        let body = alarm_body(
            &Watched::from_arg(
                "maintenance-mystery",
                Declared::Undetermined("unreadable".into()),
            ),
            &v,
            "evidence",
            now,
            "emp-owner",
        );
        assert!(
            body["title"]
                .as_str()
                .is_some_and(|t| t.starts_with("CADENCE UNDECLARED:")),
            "{:?}",
            body["title"]
        );
        assert_eq!(
            body["metadata"]["expected_interval_minutes"],
            json!("undetermined")
        );
    }

    // ----- the reads and writes, end to end against a stub jobs API -----
    //
    // Until d4698bc2 nothing in this module spoke HTTP: every test above
    // is of a pure decision, so no test could see a read that took an
    // error body for an empty list, or a close the step API refuses.

    /// The sweep against `base`. It holds no clock: the instant it
    /// measures at is the firing's own (2b03a2df) — see [`sweep_ctx`].
    fn sweep(base: &str) -> CadenceSilenceSweep {
        CadenceSilenceSweep {
            client: api_client(),
            jobs_base: base.to_string(),
            rules: Vec::new(),
            owner: Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        }
    }

    const NOW: &str = "2026-09-23T12:00:00Z";

    fn hourly(kind: &str) -> Vec<(String, ExprValue)> {
        vec![(format!("{ARG_PREFIX}{kind}"), ExprValue::Int(60))]
    }

    fn sweep_ctx() -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "cadence-silence-daily".into(),
            triggering_event_id: "clock-2026-09-23".into(),
            triggering_topic: "schedule".into(),
            // A firing that carries its instant, [`NOW`], as a tick does.
            event_payload: json!({ "_at": NOW }),
        }
    }

    /// Backlog d4698bc2: the guard's read with no `data` array read as
    /// "nothing is holding it" — a silent NO-BLOCK, so a suppressed
    /// cadence was reported as dead and its real remedy, the packet
    /// holding it, was never named. It refuses by name now, and the
    /// caller reports the silence unexplained and NAKs.
    #[tokio::test]
    async fn a_guard_read_with_no_data_array_refuses_rather_than_finding_no_block() {
        use crate::handlers::listing_stub::{no_data_array, serve};
        let stub = serve(vec![("/api/jobs", no_data_array())]).await;
        let why = sweep(&stub.base)
            .blocking_packet("ops-request", "github-mirror", "guard", "rule")
            .await
            .expect_err("no `data` array is no answer");
        let HandlerError::Downstream(why) = why else {
            panic!("a bad answer is retryable: {why:?}");
        };
        assert!(why.contains("no `data` array"), "{why}");
        assert!(why.contains("the guard read"), "{why}");
    }

    /// The newest-packet read: no `data` array read as "this kind has
    /// never filed", which is a silence finding — an alarm raised on
    /// the far side's bad answer rather than on the cadence.
    #[tokio::test]
    async fn a_newest_packet_read_with_no_data_array_refuses_and_raises_nothing() {
        use crate::handlers::listing_stub::{
            assert_refused_by_name, empty_listing, no_data_array, serve,
        };
        let stub = serve(vec![
            (
                "/api/jobs?kind=backlog-item&metadata_has=cadence_silence",
                empty_listing(),
            ),
            ("/api/jobs?kind=maintenance-k", no_data_array()),
        ])
        .await;
        let res = sweep(&stub.base)
            .invoke(&hourly("maintenance-k"), &sweep_ctx())
            .await;
        assert_eq!(stub.writes(), Vec::<String>::new(), "no alarm raised");
        assert_refused_by_name(res, "the newest-packet read");
    }

    /// The dedup read was already held, but only by accident of its
    /// truncation check (a count with no rows looked truncated). It
    /// now refuses for what it is.
    #[tokio::test]
    async fn a_dedup_read_with_no_data_array_refuses_by_name() {
        use crate::handlers::listing_stub::{assert_refused_by_name, no_data_array, serve};
        let stub = serve(vec![
            (
                "/api/jobs?kind=backlog-item&metadata_has=cadence_silence",
                no_data_array(),
            ),
            (
                "/api/jobs?kind=maintenance-k",
                json!({ "data": [packet("2026-09-23T11:30:00Z")], "total": 1 }),
            ),
        ])
        .await;
        let res = sweep(&stub.base)
            .invoke(&hourly("maintenance-k"), &sweep_ctx())
            .await;
        assert_eq!(stub.writes(), Vec::<String>::new());
        assert_refused_by_name(res, "the dedup read");
    }

    /// A returning kind whose alarm a person routed to `build` closes at
    /// the build step — against a stub that refuses a write to the
    /// answered triage with 409 as the step API does, so the a2d8bad3
    /// regression (completing triage) fails here rather than live.
    #[tokio::test]
    async fn a_returning_kind_closes_its_routed_alarm_at_build_through_an_honest_step_api() {
        use crate::handlers::listing_stub::serve;
        let alarm = json!({
            "id": "a6a4ae18",
            "status": "open",
            "metadata": {"cadence_silence": silence_key("maintenance-k")},
            "steps": [
                {"id": "a6a4ae18-triage", "spec_slug": "triage", "status": "completed",
                 "metadata": {"authority_role": "platform-admin", "disposition": "build"}},
                {"id": "a6a4ae18-build", "spec_slug": "build", "status": "ready",
                 "metadata": {"authority_role": "platform-admin"}},
            ],
        });
        let stub = serve(vec![
            (
                "/api/jobs?kind=backlog-item&metadata_has=cadence_silence",
                json!({ "data": [alarm], "total": 1 }),
            ),
            (
                "/api/jobs?kind=maintenance-k",
                json!({ "data": [packet("2026-09-23T11:30:00Z")], "total": 1 }),
            ),
        ])
        .await;
        sweep(&stub.base)
            .invoke(&hourly("maintenance-k"), &sweep_ctx())
            .await
            .expect("the close answered");
        assert_eq!(
            stub.writes(),
            vec![
                "PATCH /api/jobs/a6a4ae18/steps/a6a4ae18-build/metadata".to_string(),
                "PUT /api/jobs/a6a4ae18/steps/a6a4ae18-build".to_string(),
            ]
        );
        let sent = stub.sent();
        assert_eq!(sent[0].1["disposition"], "stale");
        assert_eq!(
            sent[1].1,
            json!({"status": "completed"}),
            "the flip carries the status alone (e39a9d2a)"
        );
    }

    /// THE DEDUP READS ONLY CADENCE ALARMS (backlog c5ac71de). Unfiltered,
    /// the read counted every backlog-item open or closed this week; on
    /// 2026-09-26 that was 1054 against a 1000-row page, so the
    /// truncation HOLD engaged on every pass and no CADENCE SILENT or
    /// SUPPRESSED alarm could be filed — the estate alarm's defect
    /// (dde64482) in its sibling. The stub answers as the jobs API does:
    /// the `metadata_has` read returns only the packets carrying the key,
    /// the unfiltered one a truncated page of unrelated items. The sweep
    /// must still see the alarm it holds, and raise the silence no packet
    /// carries.
    #[tokio::test]
    async fn a_backlog_past_one_page_does_not_hold_a_new_cadence_alarm() {
        use crate::handlers::listing_stub::{UNRELATED_BACKLOG, backlog_listing, serve};
        const {
            assert!(
                UNRELATED_BACKLOG > DEDUP_PAGE,
                "the fixture outgrows a page"
            )
        };
        let standing = json!({
            "id": "b7c1d2e3",
            "status": "open",
            "metadata": {"cadence_silence": silence_key("maintenance-other")},
        });
        let stub = serve(vec![
            (
                "/api/jobs?kind=backlog-item&metadata_has=cadence_silence",
                json!({ "data": [standing], "total": 1 }),
            ),
            (
                "/api/jobs?kind=backlog-item",
                backlog_listing(&[], None, Some(DEDUP_PAGE)),
            ),
            (
                "/api/jobs?kind=maintenance-k",
                json!({ "data": [packet("2026-09-20T11:30:00Z")], "total": 1 }),
            ),
            (
                "/api/jobs?kind=maintenance-other",
                json!({ "data": [packet("2026-09-20T11:30:00Z")], "total": 1 }),
            ),
        ])
        .await;
        let mut args = hourly("maintenance-k");
        args.extend(hourly("maintenance-other"));
        let res = sweep(&stub.base).invoke(&args, &sweep_ctx()).await;
        assert!(
            res.is_ok(),
            "a new silence must raise, not be held: {res:?}"
        );
        let posts: Vec<(String, Value)> = stub
            .sent()
            .into_iter()
            .filter(|(w, _)| w == "POST /api/jobs")
            .collect();
        assert_eq!(posts.len(), 1, "{posts:?}");
        assert_eq!(
            posts[0].1["metadata"]["cadence_silence"],
            json!(silence_key("maintenance-k")),
            "the standing alarm is refreshed; only the new silence files"
        );
        assert_eq!(
            stub.writes()
                .iter()
                .filter(|w| w.as_str() == "PATCH /api/jobs/b7c1d2e3/metadata")
                .count(),
            1,
            "{:?}",
            stub.writes()
        );
    }

    /// A CLOCK-DAY SWEEP MEASURES FROM ITS DAY'S MIDNIGHT (backlog
    /// 2b03a2df). The daily rule fires as `clock.day`, whose payload is
    /// `{"_day": ...}` and nothing else; the sweep read `now` off the
    /// clock service when it got round to the firing, so a catch-up or a
    /// redelivery wrote a different `silent_for_minutes` for the same
    /// day. The anchor is the midnight the day rule fell due; measured
    /// against the clock service at noon, this test read 5040 minutes.
    #[tokio::test]
    async fn a_day_firing_measures_silence_from_its_days_midnight() {
        use crate::handlers::listing_stub::{empty_listing, serve};
        let routes = || {
            vec![
                (
                    "/api/jobs?kind=backlog-item&metadata_has=cadence_silence",
                    empty_listing(),
                ),
                (
                    "/api/jobs?kind=maintenance-k",
                    json!({ "data": [packet("2026-09-20T00:00:00Z")], "total": 1 }),
                ),
            ]
        };
        let day = InvocationContext {
            triggering_event_id: "clock-day:2026-09-23".into(),
            triggering_topic: "clock.day".into(),
            event_payload: json!({ "_day": "2026-09-23" }),
            ..sweep_ctx()
        };
        let stub = serve(routes()).await;
        sweep(&stub.base)
            .invoke(&hourly("maintenance-k"), &day)
            .await
            .expect("the silence raises");
        let posts: Vec<Value> = stub
            .sent()
            .into_iter()
            .filter(|(w, _)| w == "POST /api/jobs")
            .map(|(_, b)| b)
            .collect();
        assert_eq!(posts.len(), 1, "{posts:?}");
        assert_eq!(
            posts[0]["metadata"]["silent_for_minutes"],
            json!(3 * 1440),
            "three days to 2026-09-23T00:00Z, not to the clock's noon"
        );
        assert_eq!(
            posts[0]["metadata"]["last_measured_at"],
            json!("2026-09-23T00:00:00+00:00")
        );

        // Neither a day nor an instant: refused, nothing raised.
        let dark = serve(routes()).await;
        let none = InvocationContext {
            event_payload: json!({}),
            ..day
        };
        let err = sweep(&dark.base)
            .invoke(&hourly("maintenance-k"), &none)
            .await
            .expect_err("no anchor");
        assert!(err.is_permanent(), "{err}");
        assert_eq!(dark.writes(), Vec::<String>::new());
    }

    /// THE SECOND RECURRENCE of backlog 428be0b3, end to end, as the
    /// record held it on 2026-11-12: `check-suspended-chores-daily`
    /// (anchor 2026-11-11) on the long-lived `ops-request` kind (first
    /// version 2026-09-16T23:54:56Z), swept at 00:01:49Z on its first due
    /// day, 0.58 s before its first packet arrived. Measured from the
    /// kind it raised urgent alarm e2302c79; measured from the rule's
    /// anchor it owes nothing until 2026-11-14 and the pass writes
    /// nothing. The control is the same kind declared by a timer arg,
    /// which has no anchor and keeps today's judgement.
    #[tokio::test]
    async fn a_new_clock_rule_on_an_old_kind_raises_nothing_on_its_first_due_day() {
        use crate::handlers::listing_stub::{empty_listing, serve};
        let routes = || {
            vec![
                (
                    "/api/jobs?kind=backlog-item&metadata_has=cadence_silence",
                    empty_listing(),
                ),
                ("/api/jobs?kind=ops-request", empty_listing()),
                (
                    "/api/workflows/ops-request/versions",
                    json!([{"kind": "ops-request", "version": 1,
                            "created_at": "2026-09-16T23:54:56Z"}]),
                ),
            ]
        };
        let first_due_day = InvocationContext {
            triggering_event_id: "clock-day:2026-11-12".into(),
            triggering_topic: "clock.day".into(),
            event_payload: json!({ "_at": "2026-11-12T00:01:49Z" }),
            ..sweep_ctx()
        };

        let stub = serve(routes()).await;
        let clock = CadenceSilenceSweep {
            rules: vec![suspended_chores_rule()],
            ..sweep(&stub.base)
        };
        clock
            .invoke(&[], &first_due_day)
            .await
            .expect("a quiet pass");
        assert_eq!(
            stub.writes(),
            Vec::<String>::new(),
            "a clock rule anchored 2026-11-11 owes nothing on 2026-11-12"
        );

        let control = serve(routes()).await;
        sweep(&control.base)
            .invoke(
                &[(format!("{ARG_PREFIX}ops-request"), ExprValue::Int(1440))],
                &first_due_day,
            )
            .await
            .expect("the timer cadence raises");
        let posts: Vec<Value> = control
            .sent()
            .into_iter()
            .filter(|(w, _)| w == "POST /api/jobs")
            .map(|(_, b)| b)
            .collect();
        assert_eq!(posts.len(), 1, "{posts:?}");
        assert_eq!(
            posts[0]["metadata"]["declared_at"],
            json!("2026-09-16T23:54:56+00:00"),
            "no anchor: still measured from the kind's first version"
        );
    }

    // -- the unfinished run (backlog 6aa68b63) ----------------------------

    const KILLED_AUDIT_RUN: &str = "e0f2fcbc-84e7-4984-8fe1-ddca8078bc71";

    /// The audit-log integrity packet as the record held it at the
    /// midnight after its run was killed: opened 2026-12-14T03:30:01Z by
    /// the wrap, the run killed (exit 137 on w-4, 03:40:09Z) before it
    /// recorded anything, so `run` still waits and the packet is open.
    fn killed_audit_packet() -> Value {
        json!({
            "id": KILLED_AUDIT_RUN,
            "status": "open",
            "title": "Audit-log integrity check — 2026-12-14",
            "opened_on": "2026-12-14",
            "metadata": {"chore": "maintenance-audit-integrity",
                         "opened_at": "2026-12-14T03:30:01.873338234+00:00"},
            "steps": [
                {"spec_slug": "scheduled", "status": "completed",
                 "completed_at": "2026-12-14T03:30:01.873338Z"},
                {"spec_slug": "run", "status": "ready", "completed_at": null},
                {"spec_slug": "completed", "status": "pending"},
                {"spec_slug": "failed", "status": "pending"},
            ],
        })
    }

    /// The same packet the next night: the 2026-12-15 run adopted it
    /// (boss-maintenance-wrap.sh reuses an open packet whose run is
    /// unfinished) and its verdict closed it at 03:41:38Z.
    fn adopted_audit_packet() -> Value {
        let mut p = killed_audit_packet();
        p["status"] = json!("closed");
        p["steps"][1] = json!({"spec_slug": "run", "status": "completed",
                               "completed_at": "2026-12-15T03:41:38.447229Z",
                               "metadata": {"result": "ok", "exit_status": "0"}});
        p
    }

    #[test]
    fn the_unfinished_bound_is_half_the_interval_with_the_silence_floor() {
        assert_eq!(unfinished_window_min(1440), 720);
        assert_eq!(unfinished_window_min(60), MIN_SILENCE_WINDOW_MIN);
        assert_eq!(unfinished_window_min(5), MIN_SILENCE_WINDOW_MIN);
        assert_eq!(unfinished_window_min(1), MIN_SILENCE_WINDOW_MIN);
        // Longer than every normal run: measured 2026-12-15 over the last
        // 50 packets of each of the 27 timer kinds, the longest run that
        // recorded its own verdict was the forge backup's 82 minutes.
        assert!(unfinished_window_min(1) > 82);
    }

    /// THE DEFECT, as the record held it: opened 20.5 hours before the
    /// sweep's midnight and never finished, the packet read as a healthy
    /// night because only its `opened_at` was aged.
    #[test]
    fn the_killed_audit_run_of_2026_12_14_is_unfinished_at_the_next_midnight() {
        let rows = [killed_audit_packet()];
        let now = at("2026-12-15T00:00:00Z");
        let base = verdict(&Declared::Minutes(1440), newest_packet_at(&rows), None, now);
        assert_eq!(
            base,
            Verdict::Fresh,
            "opened_at alone reads a healthy night"
        );

        let run = unfinished_run(&rows).expect("its run never recorded a verdict");
        assert_eq!(run.job_id, KILLED_AUDIT_RUN);
        let v = left_unfinished(base, 1440, &run, now);
        let Verdict::Unfinished {
            open_min,
            bound_min,
            job,
            ..
        } = &v
        else {
            panic!("an open run past its bound is unfinished: {v:?}");
        };
        assert_eq!(*open_min, 1229, "03:30:01Z to midnight");
        assert_eq!(*bound_min, 720);
        assert_eq!(job, KILLED_AUDIT_RUN);
        assert!(v.is_finding());

        let w = watched("maintenance-audit-integrity");
        let body = alarm_body(&w, &v, "test", now, "emp-owner");
        assert_eq!(
            body["metadata"]["cadence_silence"],
            json!(silence_key("maintenance-audit-integrity")),
            "one alarm per cadence: the same key a silence raises on"
        );
        assert_eq!(body["metadata"]["unfinished_job"], json!(KILLED_AUDIT_RUN));
        assert_eq!(body["metadata"]["unfinished_for_minutes"], json!(1229));
        assert_eq!(body["metadata"]["unfinished_threshold_minutes"], json!(720));
        let title = body["title"].as_str().expect("a title");
        assert!(
            title.starts_with("CADENCE UNFINISHED: maintenance-audit-integrity"),
            "{title}"
        );
        assert!(
            title.contains(KILLED_AUDIT_RUN),
            "the title names the packet: {title}"
        );
        let detail = body["metadata"]["detail"].as_str().expect("a detail");
        assert!(
            detail.contains("no exit status"),
            "it says where the exit status is NOT, and where it is: {detail}"
        );
    }

    /// files-gc 29e20aee, 2026-10-30: the run recorded `ok` at 04:19:13Z
    /// and the packet closed at 11:45:37Z. A run that recorded its verdict
    /// finished, however late its packet closed — so the finding reads
    /// the `run` step, never the packet's status alone.
    #[test]
    fn a_run_that_recorded_its_verdict_is_not_unfinished_however_late_its_packet_closes() {
        let late_close = json!({
            "id": "29e20aee", "status": "open",
            "metadata": {"opened_at": "2026-10-30T04:19:12+00:00"},
            "steps": [{"spec_slug": "run", "status": "completed",
                       "completed_at": "2026-10-30T04:19:13Z"}],
        });
        assert_eq!(unfinished_run(&[late_close]), None);
        let mut skipped = killed_audit_packet();
        skipped["steps"][1]["status"] = json!("skipped");
        assert_eq!(unfinished_run(&[skipped]), None);
        assert_eq!(unfinished_run(&[adopted_audit_packet()]), None);
        assert_eq!(unfinished_run(&[]), None);
        // Only the NEWEST packet speaks for the cadence: an older open
        // one behind a finished newer one is not this sweep's finding.
        let mut newer = adopted_audit_packet();
        newer["id"] = json!("newer");
        newer["metadata"]["opened_at"] = json!("2026-12-15T03:30:00+00:00");
        assert_eq!(unfinished_run(&[killed_audit_packet(), newer]), None);
    }

    /// The trap the triage named: a five-minute cadence must not alarm
    /// on one slow run. Forty minutes open is weather; past the six-hour
    /// floor the run is unfinished.
    #[test]
    fn one_slow_run_of_a_fast_cadence_is_not_unfinished() {
        let opened = "2026-12-15T00:00:00+00:00";
        let mut row = killed_audit_packet();
        row["metadata"]["opened_at"] = json!(opened);
        let rows = [row];
        let run = unfinished_run(&rows).expect("open at run");

        let soon = at("2026-12-15T00:40:00Z");
        let base = verdict(&Declared::Minutes(5), newest_packet_at(&rows), None, soon);
        assert_eq!(left_unfinished(base, 5, &run, soon), Verdict::Fresh);

        let late = at("2026-12-15T07:00:00Z");
        let base = verdict(&Declared::Minutes(5), newest_packet_at(&rows), None, late);
        assert!(
            matches!(base, Verdict::Silent { .. }),
            "past the floor opened_at alone says SILENT: {base:?}"
        );
        assert!(
            matches!(
                left_unfinished(base, 5, &run, late),
                Verdict::Unfinished { open_min: 420, .. }
            ),
            "and the truer reading names the packet that never finished"
        );
    }

    /// maintenance-backup 7f1ec8c1: opened 2026-10-25T09:10:11Z, its run
    /// killed twice and recorded by the run of 2026-10-27, which adopted
    /// it. The cadence ran that morning, so the next midnight must read it
    /// as arriving — aged from `opened_at` alone it was 62 hours SILENT,
    /// and an unfinished alarm would have turned into a silence one
    /// instead of clearing.
    #[test]
    fn a_packet_adopted_by_a_later_run_is_as_new_as_that_runs_verdict() {
        let row = json!({
            "id": "7f1ec8c1", "status": "closed",
            "metadata": {"opened_at": "2026-10-25T09:10:11+00:00"},
            "steps": [{"spec_slug": "run", "status": "completed",
                       "completed_at": "2026-10-27T09:41:12.000000Z"}],
        });
        let rows = [row];
        assert_eq!(newest_packet_at(&rows), Some(at("2026-10-27T09:41:12Z")));
        assert_eq!(
            verdict(
                &Declared::Minutes(1440),
                newest_packet_at(&rows),
                None,
                at("2026-10-28T00:00:00Z")
            ),
            Verdict::Fresh
        );
    }

    /// A clock rule's packet is a workflow people and agents work, open
    /// by design until they finish it; its own guard and the SUPPRESSED
    /// reading already speak for it. Only a timer-executed chore, whose
    /// packet a machine opens and a machine closes, is judged by its run.
    #[test]
    fn only_a_timer_cadence_is_judged_by_its_run() {
        assert!(watched("maintenance-audit-integrity").judges_its_run());
        let (cadences, _) = clock_cadences(&[image_freshness_rule()]);
        let clock = Watched::from_clock_rule(&cadences[0]);
        assert!(!clock.judges_its_run());
    }

    /// End to end against a stub jobs API: the midnight after the kill
    /// raises ONE alarm naming the packet; the midnight after the
    /// adopting run recorded its verdict closes that alarm at triage.
    #[tokio::test]
    async fn the_killed_audit_run_raises_one_alarm_and_its_adopting_run_clears_it() {
        use crate::handlers::listing_stub::{empty_listing, serve};
        let audit = || {
            vec![(
                format!("{ARG_PREFIX}maintenance-audit-integrity"),
                ExprValue::Int(1440),
            )]
        };
        let day = |d: &str| InvocationContext {
            triggering_event_id: format!("clock-day:{d}"),
            triggering_topic: "clock.day".into(),
            event_payload: json!({ "_day": d }),
            ..sweep_ctx()
        };

        let killed = serve(vec![
            (
                "/api/jobs?kind=backlog-item&metadata_has=cadence_silence",
                empty_listing(),
            ),
            (
                "/api/jobs?kind=maintenance-audit-integrity",
                json!({ "data": [killed_audit_packet()], "total": 89 }),
            ),
        ])
        .await;
        sweep(&killed.base)
            .invoke(&audit(), &day("2026-12-15"))
            .await
            .expect("the unfinished run raises");
        let posts: Vec<Value> = killed
            .sent()
            .into_iter()
            .filter(|(w, _)| w == "POST /api/jobs")
            .map(|(_, b)| b)
            .collect();
        assert_eq!(posts.len(), 1, "{posts:?}");
        assert_eq!(
            posts[0]["metadata"]["unfinished_job"],
            json!(KILLED_AUDIT_RUN)
        );
        assert_eq!(posts[0]["priority"], json!("critical"));

        let standing = json!({
            "id": "alarm-6aa6",
            "status": "open",
            "metadata": {"cadence_silence": silence_key("maintenance-audit-integrity"),
                         "unfinished_job": KILLED_AUDIT_RUN},
            "steps": [
                {"id": "alarm-6aa6-triage", "spec_slug": "triage", "status": "ready",
                 "metadata": {"authority_role": "platform-admin"}},
            ],
        });
        let adopted = serve(vec![
            (
                "/api/jobs?kind=backlog-item&metadata_has=cadence_silence",
                json!({ "data": [standing], "total": 1 }),
            ),
            (
                "/api/jobs?kind=maintenance-audit-integrity",
                json!({ "data": [adopted_audit_packet()], "total": 89 }),
            ),
        ])
        .await;
        sweep(&adopted.base)
            .invoke(&audit(), &day("2026-12-16"))
            .await
            .expect("the recovered cadence clears");
        assert_eq!(
            adopted.writes(),
            vec![
                "PATCH /api/jobs/alarm-6aa6/steps/alarm-6aa6-triage/metadata".to_string(),
                "PUT /api/jobs/alarm-6aa6/steps/alarm-6aa6-triage".to_string(),
            ],
            "the adopting run's verdict closes the alarm, nothing else is written"
        );
    }
}
