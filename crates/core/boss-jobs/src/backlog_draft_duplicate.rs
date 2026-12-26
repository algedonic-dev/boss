//! Accept exactly one recorded target when a backlog draft closes as a duplicate.

use crate::completion_contract::{CompletionContract, Unread};
use crate::port::JobsRepository;
use anyhow::Result;
use async_trait::async_trait;
use boss_core::job::{Job, JobId, JobStatus, Step};
use serde_json::Value;
use std::sync::Arc;

pub const NAME: &str = "backlog-draft-duplicate-v1";

pub struct DraftDuplicate<R: JobsRepository> {
    pub jobs: Arc<R>,
}

#[async_trait]
impl<R: JobsRepository + 'static> CompletionContract for DraftDuplicate<R> {
    async fn validate(
        &self,
        job: &Job,
        step: &Step,
        _actor: &boss_policy_client::User,
    ) -> Result<()> {
        if step.metadata.get("disposition").and_then(Value::as_str) != Some("duplicate") {
            anyhow::ensure!(
                step.metadata.get("duplicate_of").is_none(),
                "duplicate_of requires disposition duplicate"
            );
            return Ok(());
        }
        let design = step.metadata.get("design_id").and_then(Value::as_str);
        let duplicate = step.metadata.get("duplicate_of");
        match (design, duplicate) {
            (Some(design), None) if !design.trim().is_empty() => Ok(()),
            (None, Some(duplicate)) => {
                let other = duplicate
                    .as_str()
                    .and_then(|value| value.parse().ok())
                    .map(JobId::from_uuid)
                    .filter(|other| *other != job.id)
                    .ok_or_else(|| {
                        anyhow::anyhow!("duplicate_of must name a different open backlog item")
                    })?;
                let original = self
                    .jobs
                    .get_job(&other)
                    .await
                    .map_err(|why| Unread::Linked(why.to_string()))?;
                anyhow::ensure!(
                    original.is_some_and(|item| {
                        item.kind == "backlog-item"
                            && item.status == JobStatus::Open
                            && item.partition == job.partition
                    }),
                    "duplicate_of must name a different open backlog item in the same partition"
                );
                Ok(())
            }
            _ => anyhow::bail!("a duplicate draft needs exactly one of design_id or duplicate_of"),
        }
    }
}
