//! In-memory `AgentRunLog` — the port-level test double.
//!
//! Mirrors the Postgres semantics that matter: the insert collapses on
//! a duplicate `run_id` and returns the run already held, pricing runs
//! off the same [`price_and_capture`] the Pg adapter calls, resolving the model
//! through the same [`resolve_model`] (with the `agents` table's two
//! relevant column groups, `default_model` and the caps, mirrored as a
//! map), admitting through the same [`admit`] over the same
//! [`measure_load`], and listing newest finish first. Events are
//! collected rather than delivered, so a test can assert that recording
//! a run put a fact on the log.

use std::collections::HashMap;

use async_trait::async_trait;
use boss_core::actor::ActorId;
use boss_core::agent::AgentCaps;
use boss_core::event::Event;
use tokio::sync::RwLock;
use uuid::Uuid;

use chrono::{DateTime, Utc};

use super::port::{
    AgentRunError, AgentRunLog, RecordedRun, RegisteredAgent, admit, replacement, replaces,
    resolve_model, validate, validate_profile, validate_window,
};
use super::profile::{RunProfile, WorkProfile};
use super::types::{
    AgentRun, NewAgentRun, RateCardRow, RunFilter, measure_load, price_and_capture,
};

pub struct InMemoryAgentRuns {
    card: Vec<RateCardRow>,
    /// registered agent id -> the columns of its `agents` row this log
    /// reads.
    agents: HashMap<String, RegisteredAgent>,
    runs: RwLock<HashMap<String, AgentRun>>,
    events: RwLock<Vec<Event>>,
    /// run id -> its work profile; the `agent_run_profiles` table.
    profiles: RwLock<HashMap<String, RunProfile>>,
    /// packet id -> `jobs.kind`, the one column of the jobs table the
    /// per-protocol reading reads (backlog 05bf580b).
    job_kinds: HashMap<Uuid, String>,
    /// When set, the jobs read fails as a dark table would — so a test
    /// can ask what a failed read answers.
    jobs_unreadable: bool,
}

impl InMemoryAgentRuns {
    pub fn new(card: Vec<RateCardRow>) -> Self {
        Self {
            card,
            agents: HashMap::new(),
            runs: RwLock::new(HashMap::new()),
            events: RwLock::new(Vec::new()),
            profiles: RwLock::new(HashMap::new()),
            job_kinds: HashMap::new(),
            jobs_unreadable: false,
        }
    }

    /// Hold packet `job_id` as a packet of workflow `kind` — a `jobs`
    /// row, as far as this log reads one.
    pub fn with_job_kind(mut self, job_id: Uuid, kind: &str) -> Self {
        self.job_kinds.insert(job_id, kind.to_string());
        self
    }

    /// Make the jobs read fail, as a storage error.
    pub fn with_unreadable_jobs(mut self) -> Self {
        self.jobs_unreadable = true;
        self
    }

    /// Register `agent_id` with the model its runs take when a report
    /// does not say — `agents.default_model`, as the Pg adapter reads
    /// it — and NO caps, which is the registry's one live row today
    /// (20260915212644 seeds `agent-claude` with both caps NULL).
    pub fn with_registered_agent(self, agent_id: &str, default_model: &str) -> Self {
        self.with_budgeted_agent(agent_id, default_model, AgentCaps::default())
    }

    /// Register `agent_id` with its default model and the cap its row
    /// declares (`agents.hourly_budget_usd_micros`).
    pub fn with_budgeted_agent(
        mut self,
        agent_id: &str,
        default_model: &str,
        caps: AgentCaps,
    ) -> Self {
        self.agents.insert(
            agent_id.to_string(),
            RegisteredAgent {
                default_model: default_model.to_string(),
                caps,
            },
        );
        self
    }

    /// Every event this log recorded, in order.
    pub async fn recorded_events(&self) -> Vec<Event> {
        self.events.read().await.clone()
    }
}

#[async_trait]
impl AgentRunLog for InMemoryAgentRuns {
    async fn record_run(
        &self,
        run: &NewAgentRun,
        recorded_by: &ActorId,
    ) -> Result<RecordedRun, AgentRunError> {
        validate(run)?;
        let mut guard = self.runs.write().await;
        // A held row collapses the report onto itself — unless it holds
        // no count and this one does, in which case this record takes
        // its place and says so (`replaces`, backlog b5a3a174).
        let held = guard.get(&run.run_id).cloned();
        let run = &match &held {
            Some(held) if !replaces(held, run) => {
                return Ok(RecordedRun {
                    recorded: false,
                    replaced: false,
                    run: held.clone(),
                });
            }
            Some(held) => replacement(held, run),
            None => run.clone(),
        };
        // Resolve the model ONCE and record the run with it set, so the
        // row, the event and the price all read the same word.
        let agent = match &run.actor_id {
            ActorId::RegisteredAgent(id) => self.agents.get(id),
            _ => None,
        };
        let mut run = NewAgentRun {
            model: Some(resolve_model(run, agent.map(|a| a.default_model.as_str()))?),
            ..run.clone()
        };
        let priced = price_and_capture(&self.card, &mut run);

        // Judge the budget and RECORD the judgement — a reading, never a
        // refusal (backlog e6b2066f): the run has already happened.
        let prior: Vec<AgentRun> = guard.values().cloned().collect();
        let budget = admit(agent, measure_load(&prior, &run));

        let event = super::events::run_recorded_event(recorded_by, &run, &priced, &budget);
        let recorded = AgentRun {
            run: run.clone(),
            usd_micros: priced.as_ref().map(|(m, _)| *m),
            priced_by: priced.map(|(_, m)| m),
            budget: Some(budget),
            // The row and the record share ONE instant: the event's.
            recorded_at: event.timestamp,
        };
        guard.insert(run.run_id.clone(), recorded.clone());
        self.events.write().await.push(event);
        Ok(RecordedRun {
            recorded: true,
            replaced: held.is_some(),
            run: recorded,
        })
    }
    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<AgentRun>, AgentRunError> {
        let guard = self.runs.read().await;
        let mut out: Vec<AgentRun> = guard
            .values()
            .filter(|r| filter.job_id.is_none_or(|id| r.run.job_id == Some(id)))
            .filter(|r| {
                filter
                    .branch
                    .as_deref()
                    .is_none_or(|b| r.run.branch.as_deref() == Some(b))
            })
            .filter(|r| {
                filter
                    .actor_id
                    .as_deref()
                    .is_none_or(|a| r.run.actor_id.to_string() == a)
            })
            .filter(|r| filter.since.is_none_or(|t| r.run.finished_at >= t))
            .cloned()
            .collect();
        // Newest finish first, `run_id` breaking ties so the order is
        // total — an arbitrary tiebreak is what made a LIMIT cut a busy
        // window at an unpredictable point (#262).
        out.sort_by(|a, b| {
            b.run
                .finished_at
                .cmp(&a.run.finished_at)
                .then_with(|| a.run.run_id.cmp(&b.run.run_id))
        });
        if let Some(limit) = filter.limit {
            out.truncate(usize::try_from(limit.max(0)).unwrap_or(usize::MAX));
        }
        Ok(out)
    }

    async fn count_runs(&self, filter: &RunFilter) -> Result<u64, AgentRunError> {
        let every = RunFilter {
            limit: None,
            ..filter.clone()
        };
        Ok(self.list_runs(&every).await?.len() as u64)
    }

    async fn job_kinds(&self, job_ids: &[Uuid]) -> Result<HashMap<Uuid, String>, AgentRunError> {
        if self.jobs_unreadable {
            return Err(AgentRunError::Storage(
                "the jobs table could not be read (in-memory fault)".into(),
            ));
        }
        Ok(job_ids
            .iter()
            .filter_map(|id| self.job_kinds.get(id).map(|k| (*id, k.clone())))
            .collect())
    }

    async fn rate_card(&self) -> Result<Vec<RateCardRow>, AgentRunError> {
        let mut out = self.card.clone();
        out.sort_by(|a, b| a.model.cmp(&b.model));
        Ok(out)
    }

    async fn record_profile(
        &self,
        run_id: &str,
        profile: &WorkProfile,
        at: DateTime<Utc>,
    ) -> Result<RunProfile, AgentRunError> {
        validate_profile(run_id)?;
        let held = RunProfile {
            run_id: run_id.to_string(),
            recorded_at: at,
            profile: profile.clone(),
        };
        self.profiles
            .write()
            .await
            .insert(run_id.to_string(), held.clone());
        Ok(held)
    }

    async fn list_profiles(
        &self,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> Result<Vec<RunProfile>, AgentRunError> {
        validate_window(since, until)?;
        let mut out: Vec<RunProfile> = self
            .profiles
            .read()
            .await
            .values()
            .filter(|p| p.recorded_at >= since && p.recorded_at < until)
            .cloned()
            .collect();
        // The Pg adapter's ORDER BY, stated once there and once here.
        out.sort_by(|a, b| {
            a.recorded_at
                .cmp(&b.recorded_at)
                .then_with(|| a.run_id.cmp(&b.run_id))
        });
        Ok(out)
    }
}
