//! Pinned reads of factory seat revisions (design 1bd241ef).

use std::num::NonZeroU64;

use sqlx::PgPool;
use thiserror::Error;

use super::{FactorySeatRevision, SeatRevisionError};
use crate::agents::{AgentsError, AgentsRegistry};

#[derive(Debug, Error)]
pub enum RevisionReadError {
    #[error("factory seat revision storage could not be read")]
    Storage(#[source] sqlx::Error),
    #[error("registered executors could not be read for the factory seat revision")]
    Registry(#[from] AgentsError),
    #[error("stored factory seat revision is invalid: {0}")]
    Invalid(#[from] SeatRevisionError),
}

pub struct PgFactorySeatRevisions {
    pool: PgPool,
}

impl PgFactorySeatRevisions {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Read one complete revision and validate it against the registered executors.
    /// An absent revision gives no selection. An invalid revision or unavailable registry
    /// refuses the read, so readers cannot fall back to another revision.
    pub async fn read(
        &self,
        revision: NonZeroU64,
        agents: &dyn AgentsRegistry,
    ) -> Result<Option<FactorySeatRevision>, RevisionReadError> {
        let document: Option<String> = sqlx::query_scalar(
            "SELECT document::text FROM factory_seat_revisions WHERE revision = $1::text::numeric",
        )
        .bind(revision.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(RevisionReadError::Storage)?;
        let Some(document) = document else {
            return Ok(None);
        };
        let registered = agents.list().await?;
        Ok(Some(FactorySeatRevision::read(&document, &registered)?))
    }
}
