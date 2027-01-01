//! A REQUIRED OBSERVATION HAS ITS OWN READY TIME (design 236e5c94,
//! backlog c1203e84).
//!
//! THE CASE. A change is live and its item is not done: the finish line
//! asks for a reading over a day, or a week. On 2026-12-29 item aad6c5db
//! stood at a ready `build` for that whole time. Three pulls handed it to
//! a builder, each closed with nothing to build, and because the item is
//! urgent it also refused every ordinary build a seat asked for by name.
//!
//! WHAT DAVID DECIDED (Q1): "Use the observation protocol and its recorded
//! start receipt to withhold the observation until it can be made, at
//! every priority. Preserve priority on its original item and keep
//! optional deferrals under the existing urgency rule."
//!
//! THE SHAPE. A `build` that ends `observe` records what started the
//! window ([`RECEIPT`]), when ([`STARTED`]) and how long it is
//! ([`SECONDS`]). The item's `observe` step stays pending, so no pull and
//! no claim can take it. `jobs.open_due_observations` writes the window on
//! the packet ([`KEY`]) and, once the clock has passed its end, [`OPEN`];
//! `observe` reads that and stands ready at the item's own priority.
//!
//! ONE JUDGEMENT. [`window`] is the only reader of the three fields: the
//! build's contract, the clock handler and `observe`'s contract all ask
//! it, so the end of the window is derived once and always the same.

use crate::completion_contract::{CompletionContract, Unread};
use crate::item_awaits_its_car::ItemAwaitsItsCar;
use crate::port::JobsRepository;
use anyhow::{Context, Result};
use async_trait::async_trait;
use boss_core::job::{Job, JobId, Step, StepStatus};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::sync::Arc;

/// The contracts' names, as the rows of `backlog-item` declare them.
pub const OBSERVE: &str = "required-observation-v1";
pub const REPAIR: &str = "observation-repair-v1";

/// `build`'s disposition for work that is live and owes a reading.
pub const DISPOSITION: &str = "observe";
/// The packet whose record started the window: a full id.
pub const RECEIPT: &str = "observation_receipt";
/// When the window started, RFC 3339.
pub const STARTED: &str = "observation_started_at";
/// The window's length in whole seconds.
pub const SECONDS: &str = "observation_seconds";

/// The slugs of the steps, and the item's keys the clock handler writes.
pub const BUILD_SLUG: &str = "build";
pub const OBSERVE_SLUG: &str = "observe";
pub const KEY: &str = "observation";
pub const OPEN: &str = "observation_open";

/// The longest window: a year. A length past it is a slip of the units.
const LONGEST: i64 = 366 * 24 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub receipt: JobId,
    pub started_at: DateTime<Utc>,
    pub due_at: DateTime<Utc>,
}

/// The window the `build` step's metadata records, or what is wrong with it.
pub fn window(build: &Value) -> Result<Window, String> {
    let text = |key: &str| {
        build
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("`{key}` is missing"))
    };
    let receipt = text(RECEIPT)?
        .parse::<uuid::Uuid>()
        .map(JobId::from_uuid)
        .map_err(|_| format!("`{RECEIPT}` is not a full packet id"))?;
    let started_at = DateTime::parse_from_rfc3339(text(STARTED)?)
        .map_err(|_| format!("`{STARTED}` is not a time like 2026-12-29T06:35:00Z"))?
        .with_timezone(&Utc);
    // A form sends a number and `--field` sends text; both are the length.
    let seconds = match build.get(SECONDS) {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|s| (1..=LONGEST).contains(s))
    .ok_or_else(|| format!("`{SECONDS}` is not a whole number of seconds from 1 to {LONGEST}"))?;
    let due_at = started_at
        .checked_add_signed(Duration::seconds(seconds))
        .ok_or_else(|| format!("`{STARTED}` is out of range"))?;
    Ok(Window {
        receipt,
        started_at,
        due_at,
    })
}

/// What the clock handler writes on the item: `None` when the packet
/// already says it. `build` is the completed build's metadata.
///
/// The window is written on the first pass, so the item shows what it
/// waits for and until when; `observation_open` only once `now` has
/// reached the end. It is never taken back: a later pass that reads an
/// earlier clock changes nothing.
pub fn writes(item: &Value, build: &Value, now: DateTime<Utc>) -> Result<Option<Value>, String> {
    let w = window(build)?;
    let shown = json!({
        "receipt": w.receipt.to_string(),
        "started_at": w.started_at.to_rfc3339(),
        "due_at": w.due_at.to_rfc3339(),
        "step": OBSERVE_SLUG,
    });
    let mut patch = serde_json::Map::new();
    if item.get(KEY) != Some(&shown) {
        patch.insert(KEY.into(), shown);
    }
    if now >= w.due_at && item.get(OPEN) != Some(&Value::Bool(true)) {
        patch.insert(OPEN.into(), Value::Bool(true));
    }
    Ok((!patch.is_empty()).then_some(Value::Object(patch)))
}

/// A `build` ending `observe`: its window reads, it has started, and the
/// packet it names is on the record and not younger than the window.
pub async fn admit<R: JobsRepository>(jobs: &R, build: &Step, now: DateTime<Utc>) -> Result<()> {
    let w = window(&build.metadata)
        .map_err(|why| anyhow::anyhow!("a build that ends `observe` records its window: {why}"))?;
    anyhow::ensure!(
        w.started_at <= now,
        "`{STARTED}` is {}, which has not come yet: a window starts with something that happened",
        w.started_at.to_rfc3339()
    );
    jobs.get_job(&w.receipt)
        .await
        .map_err(|why| Unread::Linked(why.to_string()))?
        .with_context(|| format!("`{RECEIPT}` names {}, and no such packet reads", w.receipt))?;
    Ok(())
}

async fn steps_of<R: JobsRepository>(jobs: &R, job: &Job) -> Result<Vec<Step>> {
    Ok(jobs
        .list_steps_for_jobs(&[job.id])
        .await
        .map_err(|why| Unread::Steps(why.to_string()))?
        .into_iter()
        .filter(|s| s.job_id == job.id)
        .collect())
}

fn by_slug<'a>(steps: &'a [Step], slug: &str) -> Option<&'a Step> {
    steps.iter().find(|s| s.spec_slug.as_deref() == Some(slug))
}

/// `observe` is answered only after its window has ended, whatever the
/// packet's metadata says: anyone who may write an item may write
/// `observation_open`, and a reading of half a day is not one of a day.
pub struct Observe<R: JobsRepository> {
    pub jobs: Arc<R>,
    pub clock: Arc<dyn boss_clock_client::ClockClient>,
}

#[async_trait]
impl<R: JobsRepository + 'static> CompletionContract for Observe<R> {
    async fn validate(
        &self,
        job: &Job,
        _step: &Step,
        _actor: &boss_policy_client::User,
    ) -> Result<()> {
        let steps = steps_of(self.jobs.as_ref(), job).await?;
        let build = by_slug(&steps, BUILD_SLUG).context("the item has no `build` step")?;
        let w = window(&build.metadata).map_err(|why| anyhow::anyhow!("{why}"))?;
        anyhow::ensure!(
            self.clock.now().await.now >= w.due_at,
            "the window runs until {}; a reading before then does not cover it",
            w.due_at.to_rfc3339()
        );
        Ok(())
    }
}

/// `rebuild`: the reading was adverse, so the change that answered the item
/// before it does not answer it now. Only a car proven AFTER the reading
/// does, or a withdrawal.
pub struct Repair<R: JobsRepository>(pub ItemAwaitsItsCar<R>);

#[async_trait]
impl<R: JobsRepository + 'static> CompletionContract for Repair<R> {
    async fn validate(
        &self,
        job: &Job,
        step: &Step,
        actor: &boss_policy_client::User,
    ) -> Result<()> {
        // A car standing in the shed holds this step as it holds `build`.
        self.0.validate(job, step, actor).await?;
        if step.metadata.get("disposition").is_some() {
            return Ok(());
        }
        let steps = steps_of(self.0.jobs.as_ref(), job).await?;
        let read_at = by_slug(&steps, OBSERVE_SLUG)
            .and_then(|s| s.completed_at)
            .context("the item's reading has no completion time")?;
        let proven = self
            .0
            .proven_answers(job)
            .await?
            .into_iter()
            .any(|at| at > read_at);
        anyhow::ensure!(
            proven,
            "the reading at {} was not met, and no car answering this item has been proven since",
            read_at.to_rfc3339()
        );
        Ok(())
    }
}

/// When the `proven` step of a car was completed.
pub(crate) fn proven_at(steps: &[Step]) -> Option<DateTime<Utc>> {
    by_slug(steps, "proven")
        .filter(|s| s.status == StepStatus::Completed)
        .and_then(|s| s.completed_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECEIPT_ID: &str = "7a1b5f0e-3a50-4d7e-9a35-0d6f6a1f2b11";

    fn build() -> Value {
        json!({ "disposition": "observe", RECEIPT: RECEIPT_ID,
                STARTED: "2026-12-29T06:35:00Z", SECONDS: 86_400 })
    }

    fn at(t: &str) -> DateTime<Utc> {
        t.parse().unwrap()
    }

    #[test]
    fn the_window_ends_its_length_after_its_start() {
        let w = window(&build()).unwrap();
        assert_eq!(w.due_at, at("2026-12-30T06:35:00Z"));
        let mut typed = build();
        typed[SECONDS] = json!(" 86400 ");
        assert_eq!(window(&typed).unwrap(), w, "text and number are one length");
    }

    #[test]
    fn a_window_that_does_not_read_says_which_field() {
        for (key, bad) in [
            (RECEIPT, json!("7a1b5f0e")),
            (RECEIPT, json!("")),
            (STARTED, json!("yesterday")),
            (STARTED, Value::Null),
            (SECONDS, json!(0)),
            (SECONDS, json!(-5)),
            (SECONDS, json!(1.5)),
            (SECONDS, json!("a day")),
            (SECONDS, json!(LONGEST + 1)),
        ] {
            let mut b = build();
            b[key] = bad.clone();
            let why = window(&b).unwrap_err();
            assert!(why.contains(key), "{key} = {bad}: {why}");
            assert!(writes(&json!({}), &b, at("2027-12-30T00:00:00Z")).is_err());
        }
    }

    #[test]
    fn the_packet_shows_its_window_first_and_opens_at_its_end() {
        let first = writes(&json!({}), &build(), at("2026-12-30T06:34:59Z"))
            .unwrap()
            .unwrap();
        assert_eq!(first[KEY]["due_at"], "2026-12-30T06:35:00+00:00");
        assert_eq!(first[KEY]["receipt"], RECEIPT_ID);
        assert!(first.get(OPEN).is_none(), "a second early: {first}");
        // The same minute again writes nothing.
        assert_eq!(
            writes(&first, &build(), at("2026-12-30T06:34:59Z")).unwrap(),
            None
        );
        let due = writes(&first, &build(), at("2026-12-30T06:35:00Z"))
            .unwrap()
            .unwrap();
        assert_eq!(due, json!({ OPEN: true }), "at the end, and only that");
        // Opened once: a restart, or an earlier clock, changes nothing.
        let mut opened = first;
        opened[OPEN] = json!(true);
        for t in ["2026-12-30T06:35:00Z", "2026-12-29T07:00:00Z"] {
            assert_eq!(writes(&opened, &build(), at(t)).unwrap(), None, "{t}");
        }
    }
}
