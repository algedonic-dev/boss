//! A BACKLOG ITEM'S BUILD WAITS FOR ITS CAR'S PROOF (backlog 81dc0c39).
//!
//! An item closes when the car that answers it closes `merged`: the
//! arrival rule `complete-feedback-branch-on-car-merged` completes the
//! item's `build`, and a car's `merged` terminal waits on `proven`. So
//! between the merge and the proof the item is correctly open, and
//! nothing said why. It read as forgotten and was completed by hand —
//! items 2682c418 and bed07fe8 closed as delivered on 2026-11-06 while
//! their cars (a0c7fc14, d37e17b7) stood at `proven` READY with their
//! probes never run, and the proof link was lost from the item.
//!
//! WHICH HALF WAS MISSING, MEASURED (2026-11-10). Car 2dd4b8fd's
//! `jobs.job.closed` carried `outcome: merged` at 12:06:32, so the emit
//! site was sound and the rule fired as designed — 51 minutes after item
//! 21217d8a's build had been completed by hand. The refusal belongs on
//! the item side.
//!
//! ONE PREDICATE (CLAUDE.md §9a). "Awaits its proof" is the shed's own
//! [`crate::regions::awaiting_proof`] — an open car whose live step is
//! `proven` — and the words are the shed's own (`borders::shed_words`).
//! A car that is proven and waits only on its landed review is NOT held
//! here: its proof is on the record, so a hand completion loses
//! nothing. A closed car is never held either, which is what lets the
//! arrival rule's own completion — it runs after the close — through.
//!
//! WHY A CONTRACT AND NOT A BRANCH IN THE STEP DOOR (CLAUDE.md §9): the
//! `build` row declares `completion_contract = NAME`, so the rule is the
//! protocol's, versioned with it; in-flight items stay on the version
//! they were admitted under until `boss job convert` moves them, which
//! `protocol_conversion` admits because their `build` is not yet done.

use crate::completion_contract::{CompletionContract, Unread};
use crate::port::{JobFilter, JobsRepository};
use anyhow::Result;
use async_trait::async_trait;
use boss_core::job::{Job, JobId, JobStatus, Step};
use boss_core::partition::Partition;
use serde_json::Value;
use std::sync::Arc;

/// The contract's name, as the `build` row declares it.
pub const NAME: &str = "item-awaits-its-car-v1";
pub const BUILD_EVIDENCE: &str = "backlog-build-evidence-v1";

/// One page of the car read. The reads page until the rows held agree
/// with `total`, so this bounds a page, never the answer.
const PAGE: i64 = 200;

pub struct ItemAwaitsItsCar<R: JobsRepository> {
    pub jobs: Arc<R>,
}

impl<R: JobsRepository> ItemAwaitsItsCar<R> {
    /// The cars that answer `item` through the links the arrival rule
    /// follows, with their steps. Page only the matching cars until the
    /// number read agrees with the query total.
    async fn answering(
        &self,
        item: &JobId,
        status: Option<JobStatus>,
        partition: Option<Partition>,
    ) -> Result<Vec<(Job, Vec<Step>)>> {
        let filter = JobFilter {
            answering_item: Some(*item),
            status,
            partition,
            ..JobFilter::default()
        };
        let mut cars = Vec::new();
        loop {
            let (page, total) = self
                .jobs
                .list_jobs(&filter, PAGE, cars.len() as i64)
                .await
                .map_err(|why| Unread::Linked(why.to_string()))?;
            let empty = page.is_empty();
            cars.extend(page);
            if cars.len() as i64 >= total {
                break;
            }
            if empty {
                return Err(Unread::Linked(format!(
                    "the answering-car query read {} of {total} rows and then an empty page",
                    cars.len()
                ))
                .into());
            }
        }
        cars.sort_by_key(|car| *car.id.inner().as_uuid());
        let ids: Vec<JobId> = cars.iter().map(|car| car.id).collect();
        let steps = self
            .jobs
            .list_steps_for_jobs(&ids)
            .await
            .map_err(|why| Unread::Linked(why.to_string()))?;
        Ok(cars
            .into_iter()
            .map(|car| {
                let own = steps
                    .iter()
                    .filter(|s| s.job_id == car.id)
                    .cloned()
                    .collect();
                (car, own)
            })
            .collect())
    }

    /// When each landed car that answers `item` was proven.
    pub(crate) async fn proven_answers(
        &self,
        item: &Job,
    ) -> Result<Vec<chrono::DateTime<chrono::Utc>>> {
        let cars = self.answering(&item.id, None, Some(item.partition)).await?;
        Ok(cars
            .iter()
            .filter(|(car, _)| landed(car))
            .filter_map(|(_, steps)| crate::required_observation::proven_at(steps))
            .collect())
    }
}

fn landed(car: &Job) -> bool {
    matches!(car.status, JobStatus::Open | JobStatus::Closed)
        && crate::car::is_landed(
            &serde_json::json!({ "status": car.status, "metadata": car.metadata }),
        )
}

/// The refusal, naming the car, where it stands in the shed, and what
/// will complete the build instead.
fn refusal(car: &Job) -> String {
    let id = car.id.to_string();
    let branch = car
        .metadata
        .get("branch")
        .and_then(Value::as_str)
        .unwrap_or(car.title.as_str());
    format!(
        "car {} ({branch}) answers this item and awaits its proof — {}. Its close \
         completes this build (rule complete-feedback-branch-on-car-merged); completed \
         by hand now, the item would read delivered before its probe ran. Prove or \
         settle car {id} first.",
        &id[..8],
        crate::borders::shed_words(&car.metadata),
    )
}

#[async_trait]
impl<R: JobsRepository + 'static> CompletionContract for ItemAwaitsItsCar<R> {
    async fn validate(
        &self,
        job: &Job,
        _step: &Step,
        _actor: &boss_policy_client::User,
    ) -> Result<()> {
        let cars = self.answering(&job.id, Some(JobStatus::Open), None).await?;
        match crate::regions::awaiting_proof(&cars).first() {
            Some((car, _)) => anyhow::bail!(refusal(car)),
            None => Ok(()),
        }
    }
}

/// Backlog-item's new build contract keeps the former shed check for
/// every route and requires affirmative car evidence for a fieldless
/// completion. The arrival rule calls after the car's merged terminal,
/// so its fieldless completion reads that same proof from the record.
pub struct BuildEvidence<R: JobsRepository> {
    pub cars: ItemAwaitsItsCar<R>,
    pub clock: Arc<dyn boss_clock_client::ClockClient>,
}

#[async_trait]
impl<R: JobsRepository + 'static> CompletionContract for BuildEvidence<R> {
    async fn validate(
        &self,
        job: &Job,
        step: &Step,
        _actor: &boss_policy_client::User,
    ) -> Result<()> {
        // The authored field validator checks the explicit disposition
        // next. Its accepted values route to proof, to a reading over
        // time (`required_observation`) or to withdrawal.
        let explicit = step.metadata.get("disposition").is_some();
        let cars = self
            .cars
            .answering(
                &job.id,
                explicit.then_some(JobStatus::Open),
                Some(job.partition),
            )
            .await?;
        if let Some((car, _)) = crate::regions::awaiting_proof(&cars).first() {
            anyhow::bail!(refusal(car));
        }
        if step.metadata.get("disposition").and_then(Value::as_str)
            == Some(crate::required_observation::DISPOSITION)
        {
            return crate::required_observation::admit(
                self.cars.jobs.as_ref(),
                step,
                self.clock.now().await.now,
            )
            .await;
        }
        if explicit {
            return Ok(());
        }
        anyhow::ensure!(
            cars.iter().any(|(car, steps)| {
                landed(car)
                    && steps.iter().any(|step| {
                        step.spec_slug.as_deref() == Some("proven")
                            && step.status == boss_core::job::StepStatus::Completed
                    })
            }),
            "build needs a proven answering car or an explicit disposition leading to proof or withdrawal"
        );
        Ok(())
    }
}
