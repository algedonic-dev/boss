//! What counts as an agent-run MOVING: one judgement, two readers
//! (design 4b7a304d Decision 1, item 740b25b2; CLAUDE.md §9a).
//!
//! `agent-run-dies-when-building-is-silent` judges a run dead when its
//! packet has not moved for the bound. The resource-lease sweep renews a
//! run's lease from the same movement. Until 2026-12-14 they were two
//! clocks: the lease was fixed at claim + 2 x duration and nothing renewed
//! it, so a run still working past 4 h lost its units while it lived, and a
//! lease renewed on a record the died rule ignored would keep units on a
//! run the rule was about to kill. With one predicate the lease lapses
//! exactly when the run is judged silent. The died rule's handler
//! (`jobs.age_out_step`) and the sweep (`resource_leases_pg::sweep`, the
//! in-memory adapter's twin) both read THIS module, and
//! [`AGENT_RUN_PROGRESS`] is pinned equal to the rule row's
//! `unless_linked_job_proves_progress` arg.
//!
//! WHAT MOVES A RUN (moved here from `jobs_age_out_step.rs`, where every
//! reason below was measured):
//! - a step of the run completed (`completed_at` is the server's stamp),
//!   falling back to `metadata.opened_at` on a packet with none;
//! - a gate BORN linked to the run (its `jobs.job.created` payload carried
//!   the link, backlog aaf5cafa): its launch is movement at its own
//!   server stamp (d4c0cd2d), and an open launch whose verdict is still
//!   live, a green awaiting settlement (d4a3e74f) or a place waiting in
//!   line (18ad59b9) is work in flight NOW.
//!
//! A run's own metadata write is not movement: a holder that could renew
//! its own hold by a PATCH would hold for ever (aaf5cafa).
use chrono::{DateTime, Timelike, Utc};
use serde_json::Value;
use std::collections::BTreeMap;

/// The packet kind whose `building` the died rule ages out, and whose
/// resource leases the sweep renews from its progress. Pinned equal to the
/// rule row's `kind` arg (`platform_bundle_agent_run.rs` holds its bound).
pub const RUN_KIND: &str = "agent-run";

/// The linked work that proves an agent-run in flight: the died rule's
/// `unless_linked_job_proves_progress`, held here so the lease sweep reads
/// the same declaration (design 4b7a304d D1). The rule row still carries
/// it, because the handler is generic over kinds; a pin holds the two equal.
pub const AGENT_RUN_PROGRESS: &str = r#"{"kind":"gate-run","link":"agent_run","started_step":"launched","live_step":"record-verdict","success_step":"green","metadata_formats":{"branch":"nonblank","sha":"git-sha","launched_at":"timestamp"},"queued_formats":{"branch":"nonblank","sha":"git-sha","queued_at":"timestamp"}}"#;

/// A step the linked packet still has to answer: its verdict is live.
const OPEN_STATUSES: [&str; 2] = ["ready", "active"];

/// Registry data chooses the linked obligation and the records proving
/// progress (d4a3e74f). No kind, step or outcome is hardcoded here.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkedProgress {
    pub kind: String,
    pub link: String,
    started_step: String,
    live_step: String,
    success_step: String,
    metadata_formats: BTreeMap<String, ProgressFormat>,
    /// The typed metadata of a linked packet WAITING for its launch — a
    /// place in line (18ad59b9). Read in place of `metadata_formats` and
    /// only while the packet and its `live_step` are open; see `linked_at`.
    /// Absent, a packet without launch metadata proves nothing, as before.
    #[serde(default)]
    queued_formats: Option<BTreeMap<String, ProgressFormat>>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ProgressFormat {
    Nonblank,
    GitSha,
    Timestamp,
}

fn parse_at(v: &Value) -> Option<DateTime<Utc>> {
    v.as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

fn step_by_slug<'a>(job: &'a Value, slug: &str) -> Option<&'a Value> {
    job.get("steps")?
        .as_array()?
        .iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))
}

fn is_open(step: &Value) -> bool {
    step.get("status")
        .and_then(Value::as_str)
        .is_some_and(|st| OPEN_STATUSES.contains(&st))
}

fn hours(now: DateTime<Utc>, since: DateTime<Utc>) -> f64 {
    (now - since).num_seconds() as f64 / 3600.0
}

/// The last instant this packet provably moved: the newest
/// `completed_at` on any completed step — and, when the caller names a
/// `since_key`, the newest of those and `metadata.<since_key>` (a
/// heartbeat) — else `metadata.opened_at`. `None` when none is readable.
pub fn last_moved(job: &Value, since_key: Option<&str>) -> Option<DateTime<Utc>> {
    let metadata = |k: &str| {
        job.get("metadata")
            .and_then(|m| m.get(k))
            .and_then(parse_at)
    };
    let newest_completion = job
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| s.get("status").and_then(Value::as_str) == Some("completed"))
        .filter_map(|s| s.get("completed_at").and_then(parse_at))
        .max();
    let heartbeat = since_key.and_then(metadata);
    newest_completion
        .max(heartbeat)
        .or_else(|| metadata("opened_at"))
}

impl LinkedProgress {
    /// The declaration, judged as the rule loader would: every name
    /// present and query-safe, every format map non-empty.
    pub fn parse(text: &str) -> Result<Self, String> {
        let guard: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if [
            &guard.kind,
            &guard.link,
            &guard.started_step,
            &guard.live_step,
            &guard.success_step,
        ]
        .iter()
        .any(|s| s.trim().is_empty() || s.contains(['&', '?', '=']))
            || [Some(&guard.metadata_formats), guard.queued_formats.as_ref()]
                .into_iter()
                .flatten()
                .any(|formats| formats.is_empty() || formats.keys().any(|s| s.trim().is_empty()))
        {
            return Err(
                "linked progress requires named kind, link, steps and metadata formats".into(),
            );
        }
        Ok(guard)
    }

    /// [`AGENT_RUN_PROGRESS`], parsed. A constant that does not parse is a
    /// build defect the pin `agent_run_progress_parses` catches first.
    pub fn agent_run() -> Self {
        Self::parse(AGENT_RUN_PROGRESS).expect("AGENT_RUN_PROGRESS parses")
    }

    fn started_at(&self, linked: &Value) -> Option<DateTime<Utc>> {
        let started = step_by_slug(linked, &self.started_step)?;
        if started.get("status")?.as_str()? != "completed" {
            return None;
        }
        parse_at(started.get("completed_at")?)
    }

    /// The link a linked packet's BIRTH carried: `payload.metadata.<link>`
    /// of its `jobs.job.created` event (aaf5cafa). A link PATCHed on later
    /// still serves lineage and landing, and proves no progress.
    pub fn born_with<'a>(&self, created: &'a Value) -> Option<&'a str> {
        (created.get("kind").and_then(Value::as_str) == Some(crate::events::JOB_CREATED))
            .then(|| created.pointer("/payload/metadata"))
            .flatten()
            .and_then(|m| m.get(&self.link))
            .and_then(Value::as_str)
    }

    /// The newest native launch linked to `source`, or a refusal when the
    /// ordering is unknown: a future server stamp, a tie, or a success
    /// stamped after the judging instant.
    pub fn latest<'a>(
        &self,
        source: &Value,
        linked: &'a [Value],
        now: DateTime<Utc>,
    ) -> Result<Option<(&'a Value, DateTime<Utc>)>, String> {
        let Some(id) = source
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        // Include terminal packets: an older open launch must not hide
        // a newer failed launch. A completed success is progress while
        // its linked completion settles, not evidence of a dead actor.
        let launches: Vec<_> = linked
            .iter()
            .filter(|j| j.get("kind").and_then(Value::as_str) == Some(self.kind.as_str()))
            .filter(|j| {
                j.get("metadata")
                    .and_then(|m| m.get(&self.link))
                    .and_then(Value::as_str)
                    == Some(id)
            })
            .map(|j| {
                if step_by_slug(j, &self.started_step)
                    .and_then(|s| s.get("status"))
                    .and_then(Value::as_str)
                    == Some("completed")
                    && self.started_at(j).is_none()
                {
                    return Err(format!(
                        "linked packet {} for source {id} has an unreadable completed launch stamp — refusing unknown launch ordering",
                        j["id"]
                    ));
                }
                Ok(self.started_at(j).map(|at| (j, at)))
            })
            .collect::<Result<Vec<_>, String>>()?
            .into_iter()
            .flatten()
            .collect();
        let Some(at) = launches.iter().map(|(_, at)| *at).max() else {
            return Ok(None);
        };
        let latest: Vec<_> = launches.into_iter().filter(|(_, t)| *t == at).collect();
        if at > now || latest.len() != 1 {
            return Err(format!(
                "linked progress for source {id} has {} launches at {at}, firing {now} — refusing an ambiguous or stale silence judgment: {}",
                latest.len(),
                Value::Array(latest.iter().map(|(j, _)| j["id"].clone()).collect())
            ));
        }
        if let Some((job, _)) = latest.first()
            && let Some(success) = step_by_slug(job, &self.success_step)
            && success.get("status").and_then(Value::as_str) == Some("completed")
            && success
                .get("completed_at")
                .and_then(parse_at)
                .is_some_and(|stamp| stamp > now)
        {
            return Err(format!(
                "linked packet {} succeeded after firing {now} for source {id} — refusing a stale silence judgment",
                job["id"]
            ));
        }
        Ok(latest.into_iter().next())
    }

    /// The instant the linked work last moved `source`: its newest launch's
    /// server stamp, or `now` while that work is in flight (an open launch
    /// whose verdict is live, a green awaiting settlement, a place in
    /// line). `None` when no born-linked work speaks for it.
    fn linked_at(
        &self,
        source: &Value,
        linked: &[Value],
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let (j, at) = self.latest(source, linked, now).ok().flatten()?;
        if last_moved(source, None).is_none_or(|since| at < since) {
            return None;
        }
        let holds = |formats: &BTreeMap<String, ProgressFormat>| {
            formats.iter().all(|(key, format)| {
                let Some(text) = j
                    .get("metadata")
                    .and_then(|m| m.get(key))
                    .and_then(Value::as_str)
                else {
                    return false;
                };
                match format {
                    ProgressFormat::Nonblank => !text.trim().is_empty(),
                    ProgressFormat::GitSha => {
                        text.len() == 40 && text.bytes().all(|c| c.is_ascii_hexdigit())
                    }
                    ProgressFormat::Timestamp => {
                        // CLI seconds and the server microsecond stamp can
                        // arrive in either order. Ordering uses the server
                        // stamp alone; this field proves only its format.
                        DateTime::parse_from_rfc3339(text).is_ok_and(|t| t <= now)
                    }
                }
            })
        };
        let live = || {
            j.get("status").and_then(Value::as_str) == Some("open")
                && step_by_slug(j, &self.live_step).is_some_and(is_open)
        };
        if !holds(&self.metadata_formats) {
            // A PLACE IN LINE IS WORK IN FLIGHT (18ad59b9, 2026-10-21).
            // The resident queue admits a gate (its `started_step`
            // completes on admission) and launches it later, so a
            // waiting place carries its queue stamp and no launch
            // metadata. Read as no launch, the hourly tick closed runs
            // 9dfd3c78, c59144bd, 856da6b9, 6ac9e5df, 28d555c7 and
            // efb5c230 as `died` while their places sat open, and each
            // place was then unlaunchable. The place keeps its run alive
            // exactly as long as it is open and unjudged, and no longer:
            // a closed place speaks only through the launch arm.
            return (self.queued_formats.as_ref().is_some_and(holds) && live()).then_some(now);
        }
        // A LAUNCH IS MOVEMENT AT ITS OWN STAMP (d4c0cd2d, 2026-10-18),
        // whatever its verdict: `at` is the server's stamp on the linked
        // `started_step`, so the bound runs from it as from a completed
        // step. Past that, only the verdict speaks: an open launch whose
        // verdict is live, or a green awaiting settlement, is in flight.
        let in_flight = match j.get("status").and_then(Value::as_str) {
            Some("open") => live(),
            Some("closed") => step_by_slug(j, &self.success_step).is_some_and(|s| {
                s.get("status").and_then(Value::as_str) == Some("completed")
                    && s.get("completed_at")
                        .and_then(parse_at)
                        .is_some_and(|t| t >= at && t <= now)
            }),
            _ => false,
        };
        Some(if in_flight { now } else { at })
    }

    /// Does the linked work keep `source` alive at `now` under `bound`
    /// hours? The died rule's question, asked once its own completions
    /// have gone quiet past the bound.
    pub fn protects(
        &self,
        source: &Value,
        linked: &[Value],
        now: DateTime<Utc>,
        bound: f64,
    ) -> bool {
        self.linked_at(source, linked, now)
            .is_some_and(|at| hours(now, at) < bound)
    }

    /// The newest instant `source` provably moved — its own completions
    /// or the born-linked work above — judged at `now`. The died rule
    /// judges silence as `now - progress >= bound`; the lease sweep renews
    /// to `progress + 2 x duration`, the same bound, so the two agree.
    /// A refusal is unknown ordering: neither a death nor a renewal.
    pub fn progress_at(
        &self,
        source: &Value,
        linked: &[Value],
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, String> {
        self.latest(source, linked, now)?;
        Ok(last_moved(source, None).max(self.linked_at(source, linked, now)))
    }
}

/// A packet as the jobs API serves it to the died rule (`full=true`):
/// the fields this predicate reads, so the sweep's stored read and the
/// rule's HTTP read judge one shape.
pub fn packet_json(job: &boss_core::job::Job, steps: &[boss_core::job::Step]) -> Value {
    serde_json::json!({
        "id": job.id,
        "kind": job.kind,
        "status": job.status,
        "metadata": job.metadata,
        "steps": steps,
    })
}

/// What the lease sweep does with a lapsed lease (design 4b7a304d D1).
#[derive(Debug, Clone, PartialEq)]
pub enum Renewal {
    /// The run moved since: its lease holds to `progress + 2 x duration`.
    Renew {
        progress_at: DateTime<Utc>,
        lease_until: DateTime<Utc>,
    },
    /// Silent past the died rule's bound, or not an agent-run's lease, or
    /// no readable movement at all: the frozen lease stands and lapses.
    Lapse,
    /// Unknown ordering (the died rule refuses the same read): neither a
    /// renewal nor an expiry on this tick.
    Unknown(String),
}

/// Judge one lapsed claim: `run` is its packet and `linked` the packets
/// born linked to it, both in [`packet_json`]'s shape.
pub fn judge_renewal(
    claim: &crate::flow_resources::Claim,
    run: &Value,
    linked: &[Value],
    now: DateTime<Utc>,
) -> Renewal {
    let Some(duration) = claim.resolved_duration_ms else {
        return Renewal::Lapse;
    };
    if claim.workflow_kind != RUN_KIND {
        return Renewal::Lapse;
    }
    match LinkedProgress::agent_run().progress_at(run, linked, now) {
        Err(why) => Renewal::Unknown(why),
        Ok(None) => Renewal::Lapse,
        // A completion stamped after the sweep's own clock is no renewal
        // the record could re-judge: validate_renewal refuses it at replay
        // and in the console. The next tick reads it in the past (review
        // 7d105f3f F4).
        Ok(Some(progress_at)) if progress_at > now => Renewal::Unknown(format!(
            "progress at {progress_at} is after the sweep's clock {now}"
        )),
        // Whole microseconds, the store's precision: the renewed deadline
        // the column keeps is then the one the fact records, so a replay
        // judges the next expiry by the same instant the sweep did.
        Ok(Some(progress_at)) => match progress_at
            .with_nanosecond(progress_at.nanosecond() / 1_000 * 1_000)
            .ok_or_else(|| "progress instant out of range".to_string())
            .and_then(|at| {
                crate::flow_resources::lease_until(at, duration)
                    .map(|until| (at, until))
                    .map_err(|e| e.to_string())
            }) {
            Ok((progress_at, lease_until)) if lease_until > now => Renewal::Renew {
                progress_at,
                lease_until,
            },
            _ => Renewal::Lapse,
        },
    }
}

/// Is `source` silent past `bound` hours at `now`? The died rule's verdict,
/// spelled as the handler decides it (its own completions past the bound,
/// and no linked work protecting it); `None` when its age is unreadable.
pub fn silent(
    guard: &LinkedProgress,
    source: &Value,
    linked: &[Value],
    now: DateTime<Utc>,
    bound: f64,
) -> Option<bool> {
    let since = last_moved(source, None)?;
    Some(hours(now, since) >= bound && !guard.protects(source, linked, now, bound))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const RUN: &str = "11111111-1111-1111-1111-111111111111";

    fn at(s: &str) -> DateTime<Utc> {
        parse_at(&json!(s)).unwrap()
    }

    fn run(briefed_at: &str) -> Value {
        json!({"id": RUN, "kind": RUN_KIND, "status": "open", "metadata": {},
            "steps": [{"spec_slug": "briefed", "status": "completed", "completed_at": briefed_at},
                      {"spec_slug": "building", "status": "active"}]})
    }

    fn gate(id: &str, launched: &str, status: &str, verdict: &str) -> Value {
        json!({"id": id, "kind": "gate-run", "status": status,
            "metadata": {"agent_run": RUN, "branch": "fix/x", "sha": "a".repeat(40), "launched_at": launched},
            "steps": [{"spec_slug": "launched", "status": "completed", "completed_at": launched},
                      {"spec_slug": "record-verdict", "status": verdict}]})
    }

    #[test]
    fn agent_run_progress_parses() {
        let guard = LinkedProgress::agent_run();
        assert_eq!(guard.kind, "gate-run");
        assert_eq!(guard.link, "agent_run");
    }

    /// ONE JUDGEMENT (design 4b7a304d D1): at every instant, the lease the
    /// sweep would renew to (`progress + 2 x duration`) has lapsed exactly
    /// when the died rule judges the run silent at `bound = 2 x duration`.
    #[test]
    fn the_lease_lapses_exactly_when_the_died_rule_judges_silence() {
        let guard = LinkedProgress::agent_run();
        let duration_ms: i64 = 2 * 3_600_000;
        let bound = (2 * duration_ms) as f64 / 3_600_000.0;
        let source = run("2026-12-14T00:00:00Z");
        let cases: Vec<(&str, Vec<Value>)> = vec![
            ("no linked work", vec![]),
            (
                "a red launch",
                vec![gate("g", "2026-12-14T03:00:00Z", "closed", "skipped")],
            ),
            (
                "an open launch",
                vec![gate("g", "2026-12-14T03:00:00Z", "open", "ready")],
            ),
            (
                "an open launch judged",
                vec![gate("g", "2026-12-14T03:00:00Z", "open", "completed")],
            ),
        ];
        for (what, linked) in cases {
            for minutes in (3 * 60..=12 * 60).step_by(5) {
                let now = at("2026-12-14T00:00:00Z") + chrono::Duration::minutes(minutes);
                let died = silent(&guard, &source, &linked, now, bound).unwrap();
                let progress = guard.progress_at(&source, &linked, now).unwrap().unwrap();
                let until = crate::flow_resources::lease_until(progress, duration_ms).unwrap();
                assert_eq!(until <= now, died, "{what} at +{minutes}m");
            }
        }
    }

    #[test]
    fn a_link_patched_on_later_is_not_a_birth() {
        let guard = LinkedProgress::agent_run();
        let born = json!({"kind": crate::events::JOB_CREATED, "payload": {"metadata": {"agent_run": RUN}}});
        assert_eq!(guard.born_with(&born), Some(RUN));
        let updated =
            json!({"kind": "jobs.job.updated", "payload": {"metadata": {"agent_run": RUN}}});
        assert_eq!(guard.born_with(&updated), None);
        let unlinked = json!({"kind": crate::events::JOB_CREATED, "payload": {"metadata": {}}});
        assert_eq!(guard.born_with(&unlinked), None);
    }

    /// A PROGRESS AFTER THE SWEEP'S OWN CLOCK IS NO RENEWAL (review
    /// 7d105f3f F4). `validate_renewal` refuses a renewal whose progress
    /// postdates the fact's `observed_at`, at replay and in the console,
    /// so the sweep must not write one: a completion stamped after the
    /// sweep's stamp answers Unknown, and the next tick judges it.
    #[test]
    fn a_progress_after_the_sweeps_clock_is_unknown_not_a_renewal() {
        let claim: crate::flow_resources::Claim = serde_json::from_value(json!({
            "version": 3, "id": "22222222-2222-2222-2222-222222222222",
            "step_id": "33333333-3333-3333-3333-333333333333", "job_id": RUN,
            "generation": 1, "holder": "agent-x", "workflow_kind": RUN_KIND,
            "workflow_version": 1, "bill": {}, "allocations": [], "observed": [],
            "claimed_at": "2026-12-14T00:00:00Z", "resolved_duration_ms": 7_200_000,
            "lease_until": "2026-12-14T04:00:00Z"}))
        .unwrap();
        let now = at("2026-12-14T04:00:00Z");
        let past = judge_renewal(&claim, &run("2026-12-14T03:00:00Z"), &[], now);
        assert!(
            matches!(past, Renewal::Renew { .. }),
            "control: past progress renews: {past:?}"
        );
        let future = judge_renewal(&claim, &run("2026-12-14T04:00:01Z"), &[], now);
        assert!(
            matches!(future, Renewal::Unknown(_)),
            "a progress after the sweep's clock: {future:?}"
        );
    }

    #[test]
    fn a_tie_is_unknown_ordering_not_progress() {
        let guard = LinkedProgress::agent_run();
        let source = run("2026-12-14T00:00:00Z");
        let linked = [
            gate("a", "2026-12-14T03:00:00Z", "open", "ready"),
            gate("b", "2026-12-14T03:00:00Z", "closed", "skipped"),
        ];
        assert!(
            guard
                .progress_at(&source, &linked, at("2026-12-14T05:00:00Z"))
                .is_err()
        );
    }
}
