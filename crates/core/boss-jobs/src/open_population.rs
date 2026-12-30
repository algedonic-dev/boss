//! Every open packet, kept between reads and checked against the database
//! on each one (backlog 527fd56d).
//!
//! A station's queue, the station load and the yard map each judge the whole
//! open population, because a tree station also holds the work addressed to
//! it. Each loaded all of it again: 20,452 step rows and 1,900 packets on
//! 2026-12-27, 1.2 to 5.4 s of a queue read that asked for one row.
//!
//! Hardly any of those rows had moved. So a read now asks the database for
//! each row's VERSION (`xmin`, which every write moves and no read does, the
//! fact [`crate::selection_population`] stands on) and loads the packets
//! where one is new, moved or gone. The answer is the population AT THIS
//! READ, never an older one: a packet comes from memory only when the
//! database has just said it and every one of its steps are the rows memory
//! holds. Nothing here expires, because nothing here is served unchecked.
//!
//! The yard map's flow counts read a second population the same way: the
//! packets a step of which became ready or completed in the last days,
//! 47,306 step rows and 8,446 packets for each of the map's builds, several a
//! minute (backlog aad6c5db). Those are closed for the most part, and a closed
//! packet hardly moves.
//!
//! One check runs at a time, and a reader that arrived before it began takes
//! its answer, so ten readers together cost one check or two.

use boss_core::job::{Job, JobId, Step};
use chrono::{DateTime, DurationRound, Utc};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

use crate::port::{JobScope, JobsError};
use crate::selection_population::Packet;
use crate::station_window::{StampedStep, WindowPacket};

/// A packet as it was loaded, with the versions of the rows it was loaded
/// from: its own, and each step's in order.
struct Kept<P> {
    version: i64,
    steps: Vec<(Uuid, i64)>,
    packet: Arc<P>,
}

impl<P> Clone for Kept<P> {
    fn clone(&self) -> Self {
        Self {
            version: self.version,
            steps: self.steps.clone(),
            packet: self.packet.clone(),
        }
    }
}

/// A step's id, its version and its recorded ready flip.
type StepRow = (Uuid, i64, Option<DateTime<Utc>>);

type Snapshot = sqlx::Transaction<'static, sqlx::Postgres>;

fn storage(error: sqlx::Error) -> JobsError {
    JobsError::Storage(error.to_string())
}

/// One snapshot for the versions and the rows loaded by them, so a packet
/// is never one instant's row with another instant's steps.
async fn snapshot(pool: &PgPool) -> Result<Snapshot, JobsError> {
    pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(storage)
}

#[derive(Default)]
struct Last {
    /// When the check behind `packets` began: every write committed before
    /// that instant is in them.
    began: Option<Instant>,
    /// In the packet list's own order.
    packets: Arc<Vec<Arc<Packet>>>,
    kept: HashMap<Uuid, Kept<Packet>>,
    /// Packets the last check loaded, and how many checks there have been.
    loaded: usize,
    checks: usize,
}

/// The open packets one [`crate::PgJobs`] holds.
#[derive(Default)]
pub(crate) struct OpenPopulation(tokio::sync::Mutex<Last>);

impl OpenPopulation {
    /// Every open packet `scope` admits, as the database holds them now.
    pub(crate) async fn read(
        &self,
        pool: &PgPool,
        scope: &JobScope,
    ) -> Result<Vec<Arc<Packet>>, JobsError> {
        if matches!(scope, JobScope::None) {
            return Ok(Vec::new());
        }
        let asked = Instant::now();
        let mut last = self.0.lock().await;
        if last.began.is_none_or(|began| began <= asked) {
            // Assigned only once whole: a check that fails or is dropped
            // half way leaves the previous one, which the next read checks.
            *last = check(pool, &last).await?;
            tracing::debug!(
                open_packets = last.packets.len(),
                loaded = last.loaded,
                "checked the kept open packets"
            );
        }
        let packets = last.packets.clone();
        drop(last);
        Ok(packets
            .iter()
            .filter(|packet| scope.admits(&packet.0))
            .cloned()
            .collect())
    }

    /// How many checks there have been, and how many packets the last loaded.
    #[cfg(feature = "test-support")]
    pub(crate) async fn checked(&self) -> (usize, usize) {
        let last = self.0.lock().await;
        (last.checks, last.loaded)
    }
}

async fn check(pool: &PgPool, last: &Last) -> Result<Last, JobsError> {
    let began = Instant::now();
    let mut tx = snapshot(pool).await?;
    let open = crate::postgres::listed_job_versions_on(&mut *tx).await?;
    let ids: Vec<Uuid> = open.iter().map(|(id, _)| *id).collect();
    let (kept, loaded) = current(&mut tx, &last.kept, open, |job, steps| {
        (job, steps.into_iter().map(|(step, _)| step).collect())
    })
    .await?;
    tx.commit().await.map_err(storage)?;
    let packets = ids
        .iter()
        .filter_map(|id| kept.get(id).map(|held| held.packet.clone()))
        .collect();
    Ok(Last {
        began: Some(began),
        packets: Arc::new(packets),
        kept,
        loaded,
        checks: last.checks + 1,
    })
}

/// The packets `named` by id and version, as `tx` holds them: from `kept`
/// where the row and every step are the ones kept, loaded otherwise. And how
/// many were loaded.
async fn current<P>(
    tx: &mut Snapshot,
    kept: &HashMap<Uuid, Kept<P>>,
    named: Vec<(Uuid, i64)>,
    make: impl Fn(Job, Vec<(Step, Option<DateTime<Utc>>)>) -> P,
) -> Result<(HashMap<Uuid, Kept<P>>, usize), JobsError> {
    use crate::postgres::{jobs_by_id_on, step_stamps_on, steps_for_jobs_on};
    let ids: Vec<Uuid> = named.iter().map(|(id, _)| *id).collect();
    let mut rows: HashMap<Uuid, Vec<StepRow>> = HashMap::with_capacity(named.len());
    if !ids.is_empty() {
        for (step, job, version, ready) in step_stamps_on(&mut **tx, &ids).await? {
            rows.entry(job).or_default().push((step, version, ready));
        }
    }
    let mut now: HashMap<Uuid, Kept<P>> = HashMap::with_capacity(named.len());
    let mut moved: Vec<(Uuid, i64, Vec<StepRow>)> = Vec::new();
    for (id, version) in named {
        let steps = rows.remove(&id).unwrap_or_default();
        let versions = steps.iter().map(|(step, version, _)| (*step, *version));
        match kept.get(&id) {
            Some(held) if held.version == version && versions.eq(held.steps.iter().copied()) => {
                now.insert(id, held.clone());
            }
            _ => moved.push((id, version, steps)),
        }
    }
    let loaded = moved.len();
    if loaded == 0 {
        return Ok((now, 0));
    }
    let unread: Vec<Uuid> = moved.iter().map(|(id, ..)| *id).collect();
    let mut jobs: HashMap<Uuid, Job> = jobs_by_id_on(&mut **tx, &unread)
        .await?
        .into_iter()
        .map(|job| (*job.id.inner().as_uuid(), job))
        .collect();
    let of: Vec<JobId> = unread.iter().copied().map(JobId::from_uuid).collect();
    let mut steps: HashMap<Uuid, Vec<Step>> = HashMap::new();
    for step in steps_for_jobs_on(&mut **tx, &of).await? {
        steps
            .entry(*step.job_id.inner().as_uuid())
            .or_default()
            .push(step);
    }
    for (id, version, held) in moved {
        let job = jobs.remove(&id).ok_or_else(|| {
            JobsError::Storage(format!("packet {id} left the snapshot that named it"))
        })?;
        let ready: HashMap<Uuid, _> = held.iter().map(|(step, _, at)| (*step, *at)).collect();
        let whole = steps
            .remove(&id)
            .unwrap_or_default()
            .into_iter()
            .map(|step| {
                let at = ready.get(step.id.inner().as_uuid()).copied().flatten();
                (step, at)
            })
            .collect();
        now.insert(
            id,
            Kept {
                version,
                steps: held.into_iter().map(|(step, at, _)| (step, at)).collect(),
                packet: Arc::new(make(job, whole)),
            },
        );
    }
    Ok((now, loaded))
}

/// A packet no read has asked for this long is let go: the map asks for two
/// windows' packets and the flow door for one, so a packet the narrower one
/// leaves out is still wanted.
const UNASKED: Duration = Duration::from_secs(600);

/// What the last window check answered, for the readers that were already
/// waiting when it began.
struct Answer {
    began: Instant,
    since: DateTime<Utc>,
    packets: Arc<Vec<Arc<WindowPacket>>>,
}

#[derive(Default)]
struct Windowed {
    last: Option<Answer>,
    kept: HashMap<Uuid, Kept<WindowPacket>>,
    asked: HashMap<Uuid, Instant>,
    /// A task is waiting to let the kept packets go.
    sweeping: bool,
    /// Packets the last check loaded, and how many checks there have been.
    loaded: usize,
    checks: usize,
}

impl Windowed {
    fn let_go(&mut self, now: Instant, unasked: Duration) {
        let wanted = |asked: Instant| now.duration_since(asked) < unasked;
        self.asked.retain(|_, asked| wanted(*asked));
        self.kept.retain(|id, _| self.asked.contains_key(id));
        self.last.take_if(|last| !wanted(last.began));
    }
}

/// Lets packets go when no read comes to do it. It ends once nothing is
/// kept, and the next check starts another.
async fn sweep(held: Weak<tokio::sync::Mutex<Windowed>>, unasked: Duration) {
    loop {
        tokio::time::sleep(unasked).await;
        let Some(held) = held.upgrade() else { return };
        let mut held = held.lock().await;
        held.let_go(Instant::now(), unasked);
        if held.kept.is_empty() && held.last.is_none() {
            held.sweeping = false;
            return;
        }
    }
}

/// The start a check reads from: `since` at its whole minute. Readers that
/// ask together each count back from their own instant, and one check covers
/// them all only from a start none of them is before.
fn covering(since: DateTime<Utc>) -> DateTime<Utc> {
    since
        .duration_trunc(chrono::Duration::minutes(1))
        .unwrap_or(since)
}

fn touched_since(packet: &WindowPacket, since: DateTime<Utc>) -> bool {
    packet
        .steps
        .iter()
        .any(|s| s.ready_at >= Some(since) || s.step.completed_at >= Some(since))
}

/// The packets the station flow windows touched, one [`crate::PgJobs`] holds.
pub(crate) struct WindowPopulation {
    held: Arc<tokio::sync::Mutex<Windowed>>,
    unasked: Duration,
}

impl Default for WindowPopulation {
    fn default() -> Self {
        Self::letting_go_after(UNASKED)
    }
}

impl WindowPopulation {
    pub(crate) fn letting_go_after(unasked: Duration) -> Self {
        Self {
            held: Default::default(),
            unasked,
        }
    }

    /// Every packet `scope` admits one of whose steps became ready or
    /// completed at or after `since`, as the database holds them now.
    pub(crate) async fn read(
        &self,
        pool: &PgPool,
        since: DateTime<Utc>,
        scope: &JobScope,
    ) -> Result<Vec<Arc<WindowPacket>>, JobsError> {
        if matches!(scope, JobScope::None) {
            return Ok(Vec::new());
        }
        let asked = Instant::now();
        let mut held = self.held.lock().await;
        let shared = held
            .last
            .as_ref()
            .filter(|last| last.began > asked && last.since <= since)
            .map(|last| last.packets.clone());
        let packets = match shared {
            Some(packets) => packets,
            None => self.check(pool, covering(since), &mut held).await?,
        };
        drop(held);
        Ok(packets
            .iter()
            .filter(|packet| touched_since(packet, since) && scope.admits(&packet.job))
            .cloned()
            .collect())
    }

    /// Nothing in `held` moves until the check is whole, so one that fails
    /// or is dropped half way leaves what the next read checks.
    async fn check(
        &self,
        pool: &PgPool,
        since: DateTime<Utc>,
        held: &mut Windowed,
    ) -> Result<Arc<Vec<Arc<WindowPacket>>>, JobsError> {
        let began = Instant::now();
        let mut tx = snapshot(pool).await?;
        let touched = crate::postgres::touched_job_versions_on(&mut *tx, since).await?;
        let (now, loaded) = current(&mut tx, &held.kept, touched, |job, steps| WindowPacket {
            job,
            steps: steps
                .into_iter()
                .map(|(step, ready_at)| StampedStep { step, ready_at })
                .collect(),
        })
        .await?;
        tx.commit().await.map_err(storage)?;
        let packets: Arc<Vec<_>> = Arc::new(now.values().map(|kept| kept.packet.clone()).collect());
        let at = Instant::now();
        held.asked.extend(now.keys().map(|id| (*id, at)));
        held.kept.extend(now);
        held.last = Some(Answer {
            began,
            since,
            packets: packets.clone(),
        });
        held.loaded = loaded;
        held.checks += 1;
        held.let_go(at, self.unasked);
        if !held.sweeping {
            held.sweeping = true;
            tokio::spawn(sweep(Arc::downgrade(&self.held), self.unasked));
        }
        tracing::debug!(
            kept = held.kept.len(),
            loaded,
            "checked the kept window packets"
        );
        Ok(packets)
    }

    /// How many checks there have been, how many packets the last loaded,
    /// and how many are kept.
    #[cfg(feature = "test-support")]
    pub(crate) async fn checked(&self) -> (usize, usize, usize) {
        let held = self.held.lock().await;
        (held.checks, held.loaded, held.kept.len())
    }
}
