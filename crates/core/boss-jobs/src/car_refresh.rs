//! A REFRESH KEEPS THE RELEASE IT DID NOT CHANGE (backlog ee1deebf).
//!
//! WHY. A reviewer can finish before the gate does. Car 777774ad,
//! 2026-12-01: re-railed to 81caaeb1, held there for its review by the
//! conductor, RELEASE recorded at 81caaeb1 at 05:16:38Z and the hold
//! lifted. The gate of 81caaeb1 went green at 05:32:08Z and the auto-park
//! refresh wrote the gate-run's hold over the release, at the same head
//! and in the words the car was first held and released under. The
//! release rule refused to lift it (the verdict predates the hold, and
//! the write bound no new head), and the release door refuses the same
//! review a second time at one head. So the car waited for a second
//! review of bytes a reviewer had just read. Its sibling 60993cda is the
//! other order (the verdict before any hold at its head).
//!
//! THE RULE. A refresh ([`crate::car::regate`]'s doors that place a hold:
//! the auto-park handler and `boss rerail --finish`) does not place a
//! review hold its car's release already answers. [`kept_release`] says
//! which those are, and everything it cannot read or prove is an `Err`,
//! on which the door places its hold exactly as before. It widens
//! neither who may release nor what a release covers: it runs the checks
//! the release door and the conductor run ([`may_release_on_judged_verdict`],
//! [`vouches_with_executor`]) on the car AS REFRESHED, lifts nothing and
//! writes no release.
//!
//! - The release stands on the car's review step, unheld, at EXACTLY the
//!   head the green vouches for, and its review read that head. A release
//!   the dock carried over a replay read another head and is not one.
//! - The hold is one this release already answered: the same words held
//!   the car before the release did. New words (a trust mark, a path, a
//!   builder's `--hold`) are a hold nobody has judged. This is the hold
//!   class, read off the record and never parsed from prose.
//! - Nothing that brakes a car landed after the release: no hold, STOP or
//!   reservation since, the step still names the reviewer that released
//!   it, and no other review of this car answered CHANGES since. A hold
//!   that a bare release has since lifted counts: it was newer.
//! - The refresh changes no park text a reviewer judged: branch, summary,
//!   excludes, what it verifies, its proof and its item answers
//!   ([`park_text_changed`]). `test` is the gate's own evidence and every
//!   re-gate restates it.
//! - The builder the refresh stamps is not the reviewer.
//!
//! The write that records it ([`Kept`]) is judged on the keys read, so a
//! hold, a reservation or a new reviewer landing in between refuses it.

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

use crate::car::{
    ALSO_ANSWERS, BACKLOG_ITEM, GATE, HOLD_SHA, NO_ITEM_REASON, OPERATOR_STOP, PARTIAL_ITEM,
    PROOF_EVENT, PROOF_EXPECT, PROOF_PROBE, RELEASE, RELEASE_KEPT, RELEASER, REVIEW_SLUG, SCOPE,
    find_step, has_operator_stop,
};
use crate::car_release::{
    self, ExecutorRecordReader, REVIEW_KEY, dispatched_reviewer, hold_sha, holdable,
    may_release_on_judged_verdict, read_executor_eligibility, release_write_expectation,
    vouches_with_executor,
};

/// The most rows `GET /api/jobs/{id}/events` serves.
const EVENTS_LIMIT: usize = 1000;
/// The most review runs of one car this reads; more is refused, not cut.
const REVIEWS_LIMIT: usize = 200;

/// What a door reads with: `GET path` as the system of record answers it,
/// `None` for a 404 and nothing else.
#[async_trait::async_trait]
pub trait Reads: Sync {
    async fn get(&self, path: &str) -> Result<Option<Value>>;
}

/// The release rule's own reads, answered through a door's [`Reads`].
struct Records<'a, R: Reads>(&'a R);

#[async_trait::async_trait]
impl<R: Reads> ExecutorRecordReader for Records<'_, R> {
    async fn release_actor_rows(&self) -> Result<Vec<Value>> {
        car_release::agents_snapshot(self.0.get("/api/agents").await?)
    }
    async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
        self.0.get(&format!("/api/jobs/{id}")).await
    }
    async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>> {
        self.0
            .get(&format!("/api/workflows/{kind}/versions/{version}"))
            .await
    }
    async fn executor_original(
        &self,
        job: uuid::Uuid,
        step: uuid::Uuid,
        key: &str,
    ) -> Result<Option<crate::first_record::FirstRecord>> {
        let path = format!("/api/jobs/{job}/steps/{step}/records/{key}");
        let Some(body) = self.0.get(&path).await? else {
            return Ok(None);
        };
        let record: crate::first_record::FirstRecord =
            serde_json::from_value(body).context("the immutable record response is malformed")?;
        car_release::immutable_record_resource(&record, job, step, key)?;
        Ok(Some(record))
    }
}

/// What a refresh is about to write.
pub struct Refresh<'a> {
    /// The head its green vouches for.
    pub head: &'a str,
    /// The review hold it would place.
    pub hold: &'a str,
    /// Its whole job-metadata patch.
    pub patch: &'a Value,
    /// Which refresh this is, for the record: `gate-run <id>`, or the verb.
    pub by: &'a str,
}

/// The write a refresh makes in place of its hold: what it kept and why,
/// on the review step, judged on `expect`.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    pub step_id: String,
    pub body: Value,
    pub expect: Map<String, Value>,
}

fn text<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

/// PURE: the review run whose release stands on `car`, unheld and at
/// exactly `head`. `None` is every other car, and asks nothing further.
pub fn released_at<'a>(car: &'a Value, head: &str) -> Option<&'a str> {
    let md = holdable(car).ok()?.get("metadata")?;
    let release = md.get(RELEASE).filter(|r| r.is_object())?;
    let review = text(release, "/review");
    let read = text(release, "/reviewed_sha");
    let head = head.trim();
    let exact = !head.is_empty()
        && text(release, "/sha") == head
        && (read.is_empty() || read == head)
        && hold_sha(car) == Some(head);
    let unheld = md.get("hold").is_none_or(Value::is_null) && !has_operator_stop(md);
    (exact
        && unheld
        && text(release, "/verdict") == car_release::RELEASE
        && dispatched_reviewer(car) == Some(review))
    .then_some(review)
}

/// PURE: the first park text `patch` changes on `car`, when it changes
/// one. A key the patch leaves out is kept, and one it nulls is absent.
pub fn park_text_changed(car: &Value, patch: &Value) -> Option<&'static str> {
    let md = car.get("metadata").unwrap_or(&Value::Null);
    let said = |v: Option<&Value>| match v {
        Some(Value::String(s)) => json!(s.trim()),
        Some(v) => v.clone(),
        None => Value::Null,
    };
    let keys = [
        "branch",
        PROOF_PROBE,
        PROOF_EXPECT,
        PROOF_EVENT,
        BACKLOG_ITEM,
        PARTIAL_ITEM,
        ALSO_ANSWERS,
        NO_ITEM_REASON,
    ];
    let moved = keys.into_iter().find(|key| {
        patch
            .get(key)
            .is_some_and(|new| said(Some(new)) != said(md.get(key)))
    });
    // The steps keep the first park's words; a re-gate's ride the job.
    let of = |slug: &str, title: &str, field: &str| {
        find_step(car, slug, title)
            .and_then(|s| s.get("metadata"))
            .and_then(|m| m.get(field))
    };
    moved.or_else(|| {
        [
            ("regate_summary", of("scope", SCOPE, "summary")),
            ("regate_excludes", of("scope", SCOPE, "excludes")),
            ("regate_verified", of("gate", GATE, "verified")),
        ]
        .into_iter()
        .find(|(key, first)| {
            patch
                .get(key)
                .is_some_and(|new| said(Some(new)) != said(md.get(key).or(*first)))
        })
        .map(|(key, _)| key)
    })
}

/// PURE: the car's own history says this release answered `hold` and that
/// nothing braked the car since, or why not. `events` is `GET
/// /api/jobs/{car}/events`: oldest first, every write of the review step
/// carrying the whole row it left.
fn history_keeps(car: &Value, events: &Value, head: &str, hold: &str) -> Result<(), String> {
    let step = car_release::review_step(car).ok_or("the car has no review step")?;
    let now = step.get("metadata").unwrap_or(&Value::Null);
    let rows = events
        .get("data")
        .and_then(Value::as_array)
        .ok_or("the car's history answered no rows")?;
    let writes: Vec<&Value> = rows
        .iter()
        .filter(|e| text(e, "/payload/step_id") == text(step, "/id"))
        .filter_map(|e| e.pointer("/payload/metadata"))
        .collect();
    // The write of this release: the first of the last writes that carry it.
    let at = writes
        .iter()
        .rposition(|md| md.get(RELEASE) != now.get(RELEASE))
        .map(|before| before + 1)
        .filter(|at| *at < writes.len())
        .ok_or("the car's history does not carry the write of its release")?;
    let lifted = writes[at - 1];
    if crate::stranded::marked(lifted, "hold").is_none() || text(lifted, "/hold_sha") != head {
        return Err("the release lifted no review hold at this head".into());
    }
    let judged = [
        "hold",
        HOLD_SHA,
        OPERATOR_STOP,
        RELEASER,
        "agent_run",
        crate::car_fold::FOLDED_INTO,
    ];
    let as_released = writes[at];
    let moved = judged.into_iter().find(|key| {
        writes[at..]
            .iter()
            .chain([&now])
            .any(|md| md.get(key) != as_released.get(key))
    });
    if let Some(key) = moved {
        return Err(format!(
            "its review step's {key} was written after its release"
        ));
    }
    let answered = writes[..at]
        .iter()
        .any(|md| crate::stranded::marked(md, "hold").as_deref() == Some(hold.trim()));
    if !answered {
        return Err(
            "this hold's words never held the car before its release, so the review it was \
             released on never judged them"
                .into(),
        );
    }
    Ok(())
}

/// PURE: no review of this car other than `review` answered anything but
/// RELEASE at or after it, or why that cannot be said. `review` itself
/// must be among the rows: a listing without it is not this car's.
fn no_newer_changes(car_id: &str, review: &str, listing: &Value) -> Result<(), String> {
    let rows = listing
        .get("data")
        .and_then(Value::as_array)
        .ok_or("the car's review runs answered no rows")?;
    if listing.get("total").and_then(Value::as_u64) != Some(rows.len() as u64) {
        return Err("the car's review runs were not read whole".into());
    }
    let at = |run: &Value| {
        chrono::DateTime::parse_from_rfc3339(text(run, &format!("/metadata/{REVIEW_KEY}/at"))).ok()
    };
    let released = rows
        .iter()
        .find(|r| text(r, "/id") == review)
        .and_then(at)
        .ok_or("the review it was released on is not among the car's dated review runs")?;
    let newer = rows.iter().find(|r| {
        text(r, "/id") != review
            && r.pointer(&format!("/metadata/{REVIEW_KEY}")).is_some()
            && text(r, &format!("/metadata/{REVIEW_KEY}/car")) == car_id
            && text(r, &format!("/metadata/{REVIEW_KEY}/verdict")) != car_release::RELEASE
            && at(r).is_none_or(|t| t >= released)
    });
    match newer {
        Some(r) => Err(format!(
            "review run {} answered {:?} and is not older than the release",
            text(r, "/id"),
            text(r, &format!("/metadata/{REVIEW_KEY}/verdict"))
        )),
        None => Ok(()),
    }
}

/// Every agent run opened on `car_id`'s review step: `{"packet": <car>,
/// "step": "review"}`, url-encoded.
pub fn review_runs_path(car_id: &str) -> String {
    format!(
        "/api/jobs?kind=agent-run&limit={REVIEWS_LIMIT}&metadata=%7B%22packet%22%3A%22{car_id}\
         %22%2C%22step%22%3A%22{REVIEW_SLUG}%22%7D"
    )
}

/// May this refresh leave `car`, unheld and released, as its release left
/// it? `Ok` is the record it writes in place of its hold; every `Err` is
/// why the hold is placed, as it was before this rule.
pub async fn kept_release(
    reads: &impl Reads,
    car: &Value,
    refresh: &Refresh<'_>,
) -> Result<Kept, String> {
    let head = refresh.head.trim();
    let review = released_at(car, head)
        .ok_or_else(|| format!("no release stands on the car, unheld, at exactly {head}"))?;
    let step = car_release::review_step(car).ok_or("the car has no review step")?;
    let md = step.get("metadata").unwrap_or(&Value::Null);
    if let Some(key) = park_text_changed(car, refresh.patch) {
        return Err(format!(
            "the refresh changes its {key}, which the review read"
        ));
    }
    if let Some(why) = crate::car_fold::unproven_carriage_at(car, Some(head)) {
        return Err(why);
    }
    // The car as the refresh leaves it: its builder may be another run.
    let mut after = car.clone();
    if let (Some(md), Some(patch)) = (
        after.get_mut("metadata").and_then(Value::as_object_mut),
        refresh.patch.as_object(),
    ) {
        for (key, value) in patch {
            if value.is_null() {
                md.remove(key);
            } else {
                md.insert(key.clone(), value.clone());
            }
        }
    }
    let records = Records(reads);
    // This rule judges the release's own review below (it vouches for this
    // head, no newer changes, the history keeps), and every refusal holds
    // the car: a verdict-rule release over an agent's reservation survives
    // a same-head refresh only through those checks (review f1a05d87).
    may_release_on_judged_verdict(&records, &after, text(md, "/release/by")).await?;
    let car_id = text(car, "/id");
    let get = |what: &'static str, path: String| async move {
        reads
            .get(&path)
            .await
            .map_err(|e| format!("{what} could not be read: {e:#}"))?
            .ok_or_else(|| format!("{what} is not in the system of record"))
    };
    let run = get("its review run", format!("/api/jobs/{review}")).await?;
    let executor = read_executor_eligibility(&records, &run, &after, head)
        .await
        .map_err(|e| format!("pinned executor eligibility refused: {e:#}"))?;
    vouches_with_executor(&run, &after, head, &executor)?;
    let reviews = get("the car's review runs", review_runs_path(car_id)).await?;
    no_newer_changes(car_id, review, &reviews)?;
    let events = get(
        "the car's history",
        format!("/api/jobs/{car_id}/events?limit={EVENTS_LIMIT}"),
    )
    .await?;
    history_keeps(car, &events, head, refresh.hold)?;
    let mut expect = release_write_expectation(car);
    for key in [RELEASE, "agent_run"] {
        expect.insert(key.into(), md.get(key).cloned().unwrap_or(Value::Null));
    }
    Ok(Kept {
        step_id: text(step, "/id").to_string(),
        body: json!({ RELEASE_KEPT: {
            "sha": head,
            "review": review,
            "by": refresh.by,
            "why": "backlog ee1deebf: this refresh's hold was answered at this head before its \
                    green, so it was not placed again",
        }}),
        expect,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const CAR: &str = "777774ad-6300-4af7-897c-11fd602b6f6d";
    const STEP: &str = "eecde0b4-eeed-4ca0-8383-2f4627493de4";
    const REVIEW: &str = "8bdce764-73d9-4bf9-a55e-ba4cb49ff405";
    const OLD: &str = "4d7bf9fc-e88b-42ba-9399-6933d413dc11";
    const BUILDER: &str = "bec39ce7-40f6-4675-bed0-403af0579038";
    const RERAILER: &str = "a5144231-8ea3-4121-b75f-76ceb3bf28e4";
    const H0: &str = "2266f65ee4b88df0640681995a1cc8215d514d73";
    const H: &str = "81caaeb18178e3f45d4d81fb122d1d40f8fab73a";
    const GATE_HOLD: &str = "touches an ops verb (orient.rs): waits for its adversarial review";
    const REJUDGE: &str = "conductor re-judge at 81caaeb18178: waits for a review of this head";
    const AT: &str = "2026-12-01T05:16:38Z";

    /// Car 777774ad as the 05:32:08Z green found it, and everything the
    /// rule reads. Each test moves one fact.
    struct World {
        car: Value,
        patch: Value,
        hold: String,
        head: String,
        runs: HashMap<String, Value>,
        reviews: Value,
        agents: Value,
        events: Vec<Value>,
        dark: Option<&'static str>,
    }

    #[async_trait::async_trait]
    impl Reads for World {
        async fn get(&self, path: &str) -> Result<Option<Value>> {
            if self.dark.is_some_and(|dark| path.contains(dark)) {
                anyhow::bail!("GET {path} returned 503");
            }
            Ok(if path.starts_with("/api/workflows/") {
                Some(
                    json!({"kind": "ship-a-change", "version": 7, "status": "active",
                            "steps": [{"title": "review"}]}),
                )
            } else if path == "/api/agents" {
                Some(json!({"data": self.agents, "total": self.agents.as_array().unwrap().len()}))
            } else if path == format!("/api/jobs/{CAR}/events?limit=1000") {
                Some(json!({ "data": self.events }))
            } else if path == review_runs_path(CAR) {
                Some(self.reviews.clone())
            } else {
                path.strip_prefix("/api/jobs/")
                    .and_then(|id| self.runs.get(id).cloned())
            })
        }
    }

    fn release(review: &str, head: &str) -> Value {
        json!({"sha": head, "review": review, "verdict": "release",
               "by": "automation:rule:release-a-held-car-on-its-reviewer-verdict", "at": AT})
    }

    fn review_run(id: &str, head: &str, verdict: &str, at: &str) -> Value {
        json!({"id": id, "kind": "agent-run", "steps": [],
               "metadata": {"agent": "agent-claude", "packet": CAR, "step": "review",
                            "review": {"car": CAR, "reviewed_sha": head, "verdict": verdict,
                                       "at": at}}})
    }

    fn event(md: Value) -> Value {
        json!({"kind": "jobs.step.updated",
               "payload": {"step_id": STEP, "metadata": md}})
    }

    impl World {
        fn new() -> Self {
            let old = release(OLD, H0);
            let held =
                json!({"hold": REJUDGE, HOLD_SHA: H, RELEASE: old.clone(), "agent_run": REVIEW});
            let released = json!({HOLD_SHA: H, RELEASE: release(REVIEW, H), "agent_run": REVIEW});
            let reviews = [
                review_run(OLD, H0, "release", "2026-11-29T08:15:18Z"),
                review_run(REVIEW, H, "release", AT),
            ];
            let builder = |id: &str, agent: &str| {
                json!({"id": id, "kind": "agent-run",
                       "metadata": {"agent": agent, "packet": "the-item", "step": "build"}})
            };
            let runs = [
                reviews[0].clone(),
                reviews[1].clone(),
                builder(BUILDER, "agent-codex"),
                builder(RERAILER, "agent-codex"),
            ];
            Self {
                car: json!({
                    "id": CAR, "kind": "ship-a-change", "workflow_version": 7,
                    "metadata": {"branch": "feat/x", "agent_run": BUILDER, "summary": "s",
                                 "proof_probe": "p", "proof_expect": "e", "partial_item": "i"},
                    "steps": [
                        {"id": "s0", "spec_slug": "scope", "status": "completed",
                         "metadata": {"summary": "s", "excludes": "x"}},
                        {"id": "s1", "spec_slug": "gate", "status": "completed",
                         "metadata": {"verified": "v"}},
                        {"id": STEP, "spec_slug": "review", "status": "active",
                         "metadata": released},
                    ],
                }),
                patch: json!({"agent_run": RERAILER, "regate_summary": "s",
                              "regate_excludes": "x", "regate_test": "99 tests",
                              "regate_verified": "v", "proof_probe": "p", "proof_expect": "e",
                              "partial_item": "i", "skip_reason": null}),
                hold: GATE_HOLD.into(),
                head: H.into(),
                runs: runs
                    .into_iter()
                    .map(|r| (r["id"].as_str().unwrap().to_string(), r))
                    .collect(),
                reviews: json!({"data": reviews, "total": 2}),
                agents: json!([
                    {"id": "agent-codex", "aliases": ["codex@algedonic.dev"]},
                    {"id": "agent-claude", "aliases": ["claude@algedonic.dev"]},
                ]),
                events: vec![
                    event(json!({"hold": GATE_HOLD, HOLD_SHA: H0, "agent_run": OLD})),
                    event(json!({HOLD_SHA: H0, RELEASE: old.clone(), "agent_run": OLD})),
                    event(held),
                    event(released.clone()),
                ],
                dark: None,
            }
        }

        fn md(&mut self) -> &mut Value {
            &mut self.car["steps"][2]["metadata"]
        }

        /// A write of the review step: the row and its history together.
        fn write(&mut self, key: &str, value: Value) {
            if value.is_null() {
                self.md().as_object_mut().unwrap().remove(key);
            } else {
                self.md()[key] = value;
            }
            let md = self.md().clone();
            self.events.push(event(md));
        }

        fn review(&mut self, id: &str, head: &str, verdict: &str, at: &str) {
            let run = review_run(id, head, verdict, at);
            self.reviews["data"].as_array_mut().unwrap().push(run);
            self.reviews["total"] = json!(self.reviews["data"].as_array().unwrap().len());
        }

        async fn ask(&self) -> Result<Kept, String> {
            let refresh = Refresh {
                head: &self.head,
                hold: &self.hold,
                patch: &self.patch,
                by: "gate-run 89d610c5",
            };
            kept_release(self, &self.car, &refresh).await
        }

        async fn held(&self, why: &str) {
            let said = self.ask().await.expect_err(why);
            assert!(said.contains(why), "{why:?} not in {said:?}");
        }
    }

    const OTHER: &str = "00000000-0000-4000-8000-000000000009";

    /// THE INCIDENT (event bf2d490d): released at H, then the green of H
    /// refreshes the car. Kept, and recorded on the keys it judged.
    #[tokio::test]
    async fn a_refresh_at_the_released_head_keeps_the_release() {
        let w = World::new();
        assert_eq!(released_at(&w.car, H), Some(REVIEW));
        let kept = w.ask().await.expect("the release answers this hold");
        assert_eq!(kept.step_id, STEP);
        assert_eq!(kept.body[RELEASE_KEPT]["sha"], H);
        assert_eq!(kept.body[RELEASE_KEPT]["review"], REVIEW);
        assert_eq!(
            kept.body.as_object().unwrap().len(),
            1,
            "it writes no hold, no hold_sha and no release"
        );
        assert_eq!(kept.expect["hold"], Value::Null);
        assert_eq!(kept.expect[HOLD_SHA], H);
        assert_eq!(kept.expect[RELEASE]["review"], REVIEW);
        assert_eq!(kept.expect["agent_run"], REVIEW);
        for key in [OPERATOR_STOP, RELEASER, crate::car_fold::FOLDED_INTO] {
            assert_eq!(kept.expect[key], Value::Null, "{key} is judged");
        }
        // A redelivery finds its own record and answers the same.
        let mut again = World::new();
        again.write(RELEASE_KEPT, kept.body[RELEASE_KEPT].clone());
        assert_eq!(again.ask().await.unwrap().body, kept.body);
    }

    /// The exact head, each way it can be another: the green's, the
    /// release's, the one its review read, the hold's, the run's own.
    #[tokio::test]
    async fn a_moved_head_is_held() {
        let mut w = World::new();
        w.head = H0.into();
        assert_eq!(released_at(&w.car, H0), None);
        w.held("no release stands").await;
        let mut w = World::new();
        w.head = String::new();
        w.held("no release stands").await;
        for (pointer, value) in [
            ("/release/sha", json!(H0)),
            ("/release/reviewed_sha", json!(H0)),
            ("/release/verdict", json!("changes")),
            ("/hold_sha", json!(H0)),
        ] {
            let mut w = World::new();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            w.md().pointer_mut(parent).unwrap()[key] = value;
            assert_eq!(released_at(&w.car, H), None, "{pointer}");
            w.held("no release stands").await;
        }
        let mut w = World::new();
        w.runs.get_mut(REVIEW).unwrap()["metadata"]["review"]["reviewed_sha"] = json!(H0);
        w.held("is no review of this one").await;
        // A review that is finished is at no dock.
        let mut w = World::new();
        w.car["steps"][2]["status"] = json!("completed");
        assert_eq!(released_at(&w.car, H), None);
    }

    /// Held, STOPped or with no release: the refresh-then-release order
    /// and every other car, which keep the road they had.
    #[tokio::test]
    async fn a_car_that_is_held_or_unreleased_is_not_asked_about() {
        for (key, value) in [
            ("hold", json!("David reads this first")),
            ("hold", json!(true)),
            ("hold", json!({})),
            (OPERATOR_STOP, json!(true)),
            (RELEASE, Value::Null),
            ("agent_run", Value::Null),
            ("agent_run", json!(OTHER)),
        ] {
            let mut w = World::new();
            w.write(key, value.clone());
            assert_eq!(released_at(&w.car, H), None, "{key}={value}");
            w.held("no release stands").await;
        }
    }

    /// Anything that braked the car AFTER its release holds it, lifted
    /// again since or not: read off the history, not the row.
    #[tokio::test]
    async fn a_brake_newer_than_the_release_is_held() {
        for (key, value) in [
            ("hold", json!("David reads this first")),
            (OPERATOR_STOP, json!(true)),
            (RELEASER, json!("emp-david")),
            (HOLD_SHA, json!(H0)),
            ("agent_run", json!(OTHER)),
            (crate::car_fold::FOLDED_INTO, json!(OTHER)),
        ] {
            let mut w = World::new();
            let was = w.md().get(key).cloned().unwrap_or(Value::Null);
            w.write(key, value);
            w.write(key, was);
            w.held(&format!("{key} was written after its release"))
                .await;
        }
        // Standing on the row with its event not served yet.
        let mut w = World::new();
        w.md()[crate::car_fold::FOLDED_INTO] = json!(OTHER);
        w.held("fold").await;
        let mut w = World::new();
        w.md()["hold_sha"] = json!(H);
        w.events[3]["payload"]["metadata"]["hold_sha"] = json!(H0);
        w.held("hold_sha was written after").await;
    }

    /// A reservation holds the car for its own actor. One that stood when
    /// that actor released it was answered; any other holds.
    #[tokio::test]
    async fn a_reserved_car_is_kept_only_on_its_own_actors_release() {
        let reserved = |by: &str, mark: Value| {
            let mut w = World::new();
            w.md()[RELEASE]["by"] = json!(by);
            w.md()[RELEASER] = mark.clone();
            let md = w.md().clone();
            *w.events.last_mut().unwrap() = event(md);
            w.events[2]["payload"]["metadata"][RELEASER] = mark;
            w
        };
        reserved("emp-david", json!("emp-david"))
            .ask()
            .await
            .expect("David's own release answers his reservation");
        reserved("agent-codex", json!("emp-david"))
            .held("is reserved for emp-david")
            .await;
        reserved("emp-david", json!([]))
            .held("names no actor")
            .await;
        // Reserved after the release, for the very actor that gave it.
        let mut w = reserved("emp-david", Value::Null);
        w.md().as_object_mut().unwrap().remove(RELEASER);
        let md = w.md().clone();
        *w.events.last_mut().unwrap() = event(md);
        w.write(RELEASER, json!("emp-david"));
        w.held("releaser was written after its release").await;
    }

    /// A VERDICT-RULE RELEASE OVER AN AGENT'S RESERVATION SURVIVES A
    /// SAME-HEAD REFRESH (backlog 3fa58e94, review f1a05d87): the rule
    /// released it on the dispatched review's RELEASE at H, and the green
    /// of H keeps it, because this door judges that review again. A
    /// person's reservation still holds it, and so does a CHANGES newer
    /// than the release.
    #[tokio::test]
    async fn a_verdict_rule_release_over_an_agents_reservation_survives_a_same_head_refresh() {
        let reserved = |mark: Value| {
            let mut w = World::new();
            assert_eq!(
                w.md()[RELEASE]["by"],
                crate::car_release::RELEASE_VERDICT_RULE_ACTOR
            );
            w.md()[RELEASER] = mark.clone();
            let md = w.md().clone();
            *w.events.last_mut().unwrap() = event(md);
            w.events[2]["payload"]["metadata"][RELEASER] = mark;
            w
        };
        let kept = reserved(json!("agent-codex"))
            .ask()
            .await
            .expect("the rule's release over an agent's reservation is kept");
        assert_eq!(kept.body[RELEASE_KEPT]["sha"], H);
        assert_eq!(kept.expect[RELEASER], "agent-codex");
        reserved(json!("emp-david"))
            .held("is reserved for emp-david")
            .await;
        let mut w = reserved(json!("agent-codex"));
        w.review(OTHER, H, "changes", "2026-12-05T03:00:00Z");
        assert!(w.ask().await.is_err(), "a newer CHANGES holds it");
    }

    /// THE HOLD CLASS: words that never held the car before its release
    /// are a hold its review never judged, whatever the head.
    #[tokio::test]
    async fn a_hold_in_new_words_is_held() {
        for hold in [
            "trust-boundary car (area policy): waits for its adversarial review",
            "touches an ops verb (orient.rs, gate.rs): waits for its adversarial review",
            "waits for David",
        ] {
            let mut w = World::new();
            w.hold = hold.into();
            w.held("never held the car before its release").await;
        }
        // The same words seen only AFTER the release answer nothing.
        let mut w = World::new();
        w.events.remove(0);
        w.held("never held the car before its release").await;
        // The release lifted a hold that was no review's, or another head's.
        for (key, value) in [
            (HOLD_SHA, json!(H0)),
            (HOLD_SHA, Value::Null),
            ("hold", Value::Null),
        ] {
            let mut w = World::new();
            w.events[2]["payload"]["metadata"][key] = value;
            w.held("lifted no review hold at this head").await;
        }
        // The control: the hold the release itself lifted.
        let mut w = World::new();
        w.hold = REJUDGE.into();
        w.ask().await.expect("the lifted hold's own words");
    }

    /// TWO REVIEWS. An older CHANGES was answered by the newer RELEASE; a
    /// CHANGES no older than it holds the car, at any head and from a run
    /// the step does not name; a second RELEASE holds nothing.
    #[tokio::test]
    async fn a_changes_no_older_than_the_release_is_held() {
        let with = |head: &str, verdict: &str, at: &str| {
            let mut w = World::new();
            w.review(OTHER, head, verdict, at);
            w
        };
        with(H, "changes", "2026-12-01T05:00:00Z")
            .ask()
            .await
            .expect("the older CHANGES was answered");
        with(H, "release", "2026-12-01T05:20:00Z")
            .ask()
            .await
            .expect("a second RELEASE holds nothing");
        for (head, verdict, at) in [
            (H, "changes", "2026-12-01T05:20:00Z"),
            (H, "changes", AT),
            (H0, "changes", "2026-12-01T05:20:00Z"),
            (H, "changes", "yesterday"),
            (H, "", "2026-12-01T05:20:00Z"),
        ] {
            with(head, verdict, at).held("is not older").await;
        }
        // The releasing run's own verdict, rewritten.
        let mut w = World::new();
        w.runs.get_mut(REVIEW).unwrap()["metadata"]["review"]["verdict"] = json!("changes");
        w.held("verdict is").await;
        // An empty or short listing is not "no other review".
        let mut w = World::new();
        w.reviews = json!({"data": [], "total": 0});
        w.held("not among the car's dated review runs").await;
        let mut w = World::new();
        w.reviews["total"] = json!(201);
        w.held("not read whole").await;
    }

    /// The park text a reviewer read. `regate_test` is the gate's own
    /// evidence and every re-gate restates it.
    #[tokio::test]
    async fn a_refresh_that_changes_the_park_text_is_held() {
        for (key, value) in [
            ("branch", json!("feat/y")),
            (PROOF_PROBE, json!("other")),
            (PROOF_EXPECT, json!("other")),
            (PROOF_EVENT, json!("an.event")),
            (BACKLOG_ITEM, json!("i")),
            (PARTIAL_ITEM, Value::Null),
            (ALSO_ANSWERS, json!(["j"])),
            (NO_ITEM_REASON, json!("none")),
            ("regate_summary", json!("other")),
            ("regate_excludes", json!("other")),
            ("regate_verified", json!("other")),
        ] {
            let mut w = World::new();
            w.patch[key] = value;
            w.held(&format!("changes its {key}")).await;
        }
        // A re-gated car's words are the ones its last re-gate left.
        let mut w = World::new();
        w.car["metadata"]["regate_summary"] = json!("rebuilt");
        w.held("changes its regate_summary").await;
        w.patch["regate_summary"] = json!("rebuilt");
        w.ask().await.expect("unchanged since the last re-gate");
    }

    /// The reviewer is judged against the builder the refresh stamps, in
    /// every spelling the registry ties to it.
    #[tokio::test]
    async fn a_refresh_that_makes_the_reviewer_the_builder_is_held() {
        for agent in ["agent-claude", "claude@algedonic.dev"] {
            let mut w = World::new();
            w.runs.get_mut(RERAILER).unwrap()["metadata"]["agent"] = json!(agent);
            w.held("review is no review").await;
        }
        let mut w = World::new();
        w.patch["agent_run"] = json!(REVIEW);
        w.held("review is no review").await;
    }

    /// A read that fails or a missing record places the hold.
    #[tokio::test]
    async fn no_evidence_is_not_a_kept_release() {
        for dark in [
            "/api/workflows/",
            "/api/agents",
            "/events",
            "kind=agent-run",
            REVIEW,
            RERAILER,
        ] {
            let mut w = World::new();
            w.dark = Some(dark);
            w.ask().await.expect_err(dark);
        }
        for run in [REVIEW, RERAILER] {
            let mut w = World::new();
            w.runs.remove(run);
            w.ask().await.expect_err(run);
        }
        let mut w = World::new();
        w.events.clear();
        w.held("does not carry the write").await;
        // A window that starts at the release does not show what it lifted.
        let mut w = World::new();
        w.events.drain(..3);
        w.held("does not carry the write").await;
        // A carrier whose fold was proved on another head.
        let mut w = World::new();
        w.md()[crate::car_fold::CARRIES] =
            json!({OTHER: {"branch": "fix/a", "claims": ["t1"], "head": H0}});
        w.held("fold was proved at").await;
    }
}
