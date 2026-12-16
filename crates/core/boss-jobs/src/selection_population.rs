//! The open packets a station pull judges, read once and checked again
//! under the claim's locks by row version (backlog 312c9917).
//!
//! A pull judges the same population twice: in preparation, to choose the
//! head, and again under `LOCK TABLE`, where the choice binds. Both reads
//! loaded every open packet whole, so the second one cost as much as the
//! first while it held every other writer of `jobs` and `steps`: 3,807 ms
//! of one pull's 5,000 at about 1,600 open packets on 2026-12-14, and the
//! pull claimed nothing.
//!
//! The second read now asks PostgreSQL for each row's VERSION (`xmin`, the
//! fact [`crate::port::StepVersion`] already stands on: every write moves
//! it, no read does) and loads whole only the rows whose version is not the
//! one preparation read. The judgement itself is unchanged: the same
//! functions, over the same complete population, as of the same instant
//! under the same locks. A row is taken from preparation only when the
//! database says, under the lock, that it is the very row preparation read.
//!
//! THE FIRST READ CARRIES WHOLE ONLY WHAT A PULL CAN HAND OUT. A pull hands
//! out a READY step and nothing else, so a step in any other status is read
//! for its place, its version and, completed, the one fact the selector asks
//! of it: the `disposition` that routed its packet
//! (`station_claim::recovery_waits`). Its other metadata and its fields stay
//! in the database. Sampled 2026-12-15 over 60 of 1,747 open packets: 10.8
//! steps a packet with about one READY, and 18 KB of the 32 KB a packet
//! weighed was what the others held; the read took 0.9 to 3.6 s of a pull's
//! 5, in an hour when the same API was busy with other reads. The receipt still keeps the head's packet whole, so its steps are
//! loaded under the locks.
//!
//! What preparation read belongs to one request and dies with it. Nothing
//! is kept between pulls.
#![cfg_attr(
    not(feature = "postgres"),
    expect(
        dead_code,
        reason = "only the PostgreSQL adapter reads row versions, so only it prepares a population"
    )
)]
use boss_core::job::{Job, Step, StepStatus};
use std::collections::HashMap;
use uuid::Uuid;

use crate::port::JobScope;

/// One open packet with its steps in order, as the selector reads it. Read
/// by preparation, only its READY steps are whole.
pub type Packet = (Job, Vec<Step>);

/// Where preparation kept an open packet's row.
#[derive(Clone, Copy, Debug)]
struct Kept {
    version: i64,
    /// Its place in `packets`, or `None` when the scope did not admit it:
    /// the row is still known, so an unchanged one is not loaded again only
    /// to be refused again.
    at: Option<usize>,
}

/// Every open packet one pull's preparation read, with the version of every
/// row it was read at.
#[derive(Clone, Debug)]
pub struct PreparedPopulation {
    scope: JobScope,
    packets: Vec<Packet>,
    jobs: HashMap<Uuid, Kept>,
    /// A step's version, its packet's place, and its own place there.
    steps: HashMap<Uuid, (i64, usize, usize)>,
}

impl PreparedPopulation {
    /// The population `scope` admits of `jobs`, every open packet's row and
    /// its version, in the order given. Their steps follow in
    /// [`Self::attach_steps`], read for [`Self::admitted`] alone.
    pub(crate) fn admit(scope: &JobScope, jobs: Vec<(Job, i64)>) -> Self {
        let mut packets = Vec::with_capacity(jobs.len());
        let mut rows = HashMap::with_capacity(jobs.len());
        for (job, version) in jobs {
            let id = *job.id.inner().as_uuid();
            let at = scope.admits(&job).then(|| {
                packets.push((job, Vec::new()));
                packets.len() - 1
            });
            rows.insert(id, Kept { version, at });
        }
        Self {
            scope: scope.clone(),
            packets,
            jobs: rows,
            steps: HashMap::new(),
        }
    }

    /// The admitted packets' ids.
    pub(crate) fn admitted(&self) -> Vec<Uuid> {
        self.packets
            .iter()
            .map(|(job, _)| *job.id.inner().as_uuid())
            .collect()
    }

    /// Each step to its packet, in the order given.
    pub(crate) fn attach_steps(&mut self, steps: Vec<(Step, i64)>) {
        for (step, version) in steps {
            let Some(at) = self
                .jobs
                .get(step.job_id.inner().as_uuid())
                .and_then(|kept| kept.at)
            else {
                continue;
            };
            let held = &mut self.packets[at].1;
            self.steps
                .insert(*step.id.inner().as_uuid(), (version, at, held.len()));
            held.push(step);
        }
    }

    /// Every admitted packet, READY steps whole and the others narrowed (the
    /// module says to what).
    pub fn packets(&self) -> &[Packet] {
        &self.packets
    }
}

#[cfg(feature = "postgres")]
pub(crate) use under_lock::LockedPopulation;

#[cfg(feature = "postgres")]
mod under_lock {
    use super::*;
    use crate::native_selection_store::SelectionDeadline;
    use crate::port::JobsError;
    use std::borrow::Cow;

    /// The population as it stands under the claim's locks, by packet id.
    pub(crate) struct LockedPopulation<'a> {
        pub(crate) packets: Vec<Cow<'a, Packet>>,
        /// How many of `packets` hold a row preparation did not read, or
        /// one that moved since. The head filled in is not counted.
        pub(crate) reread: usize,
    }

    impl<'a> LockedPopulation<'a> {
        /// The caller holds `jobs` and `steps` in a mode no writer passes,
        /// so these statements read one state of both tables.
        ///
        /// Without a prepared population, or with one read under another
        /// scope, every row is loaded: preparation is a saving here and
        /// never evidence. `head` is the packet whose steps the receipt
        /// copies, so those preparation narrowed are loaded with the rows
        /// that moved.
        pub(crate) async fn read(
            tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
            prepared: Option<&'a PreparedPopulation>,
            scope: &JobScope,
            head: &Uuid,
            deadline: &SelectionDeadline,
        ) -> Result<LockedPopulation<'a>, JobsError> {
            use crate::postgres::{
                jobs_by_id_on, open_job_versions_on, step_versions_on, steps_by_id_on,
            };
            let prepared = prepared.filter(|prepared| prepared.scope == *scope);
            deadline.constrain_sql(tx).await?;
            let open = open_job_versions_on(&mut **tx).await?;
            let unread: Vec<Uuid> = open
                .iter()
                .filter(|(id, version)| kept(prepared, id, *version).is_none())
                .map(|(id, _)| *id)
                .collect();
            let mut loaded: HashMap<Uuid, Job> = HashMap::new();
            if !unread.is_empty() {
                deadline.constrain_sql(tx).await?;
                for job in jobs_by_id_on(&mut **tx, &unread).await? {
                    loaded.insert(*job.id.inner().as_uuid(), job);
                }
            }
            // Every open packet the scope admits, by id: its place in what
            // preparation read, or the row just loaded.
            let mut members: Vec<(Uuid, Result<usize, Job>)> = Vec::with_capacity(open.len());
            for (id, version) in open {
                match kept(prepared, &id, version) {
                    Some(Some(at)) => members.push((id, Ok(at))),
                    Some(None) => {}
                    None => {
                        let job = loaded.remove(&id).ok_or_else(|| left(&id))?;
                        if scope.admits(&job) {
                            members.push((id, Err(job)));
                        }
                    }
                }
            }
            let ids: Vec<Uuid> = members.iter().map(|(id, _)| *id).collect();
            deadline.constrain_sql(tx).await?;
            let mut rows: HashMap<Uuid, Vec<(Uuid, i64)>> = HashMap::new();
            for (id, job, version) in step_versions_on(&mut **tx, &ids).await? {
                rows.entry(job).or_default().push((id, version));
            }
            let unread: Vec<Uuid> = rows
                .iter()
                .flat_map(|(job, held)| held.iter().map(move |step| (job, step)))
                .filter(|(job, (id, version))| {
                    kept_step(prepared, id, *version)
                        .is_none_or(|at| *job == head && narrowed(prepared, at))
                })
                .map(|(_, (id, _))| *id)
                .collect();
            let mut steps: HashMap<Uuid, Step> = HashMap::new();
            if !unread.is_empty() {
                deadline.constrain_sql(tx).await?;
                for step in steps_by_id_on(&mut **tx, &unread).await? {
                    steps.insert(*step.id.inner().as_uuid(), step);
                }
            }
            let mut packets = Vec::with_capacity(members.len());
            let mut reread = 0;
            for (id, member) in members {
                let now = rows.remove(&id).unwrap_or_default();
                let whole = match (&member, prepared) {
                    (Ok(at), Some(prepared)) => Some((&prepared.packets[*at], *at)),
                    _ => None,
                };
                // The packet is preparation's own only when its row and each
                // of its steps are, in the same order and none missing.
                if let Some((packet, at)) = whole
                    && packet.1.len() == now.len()
                    && now.iter().enumerate().all(|(place, (id, version))| {
                        kept_step(prepared, id, *version) == Some((at, place))
                    })
                {
                    if id != *head || !now.iter().any(|(id, _)| steps.contains_key(id)) {
                        packets.push(Cow::Borrowed(packet));
                        continue;
                    }
                } else {
                    reread += 1;
                }
                let held = now
                    .into_iter()
                    .map(|(id, version)| {
                        // A row just loaded is the whole one, so it is taken
                        // before what preparation kept of the same version.
                        steps
                            .remove(&id)
                            .or_else(|| {
                                let (at, place) = kept_step(prepared, &id, version)?;
                                Some(prepared?.packets[at].1[place].clone())
                            })
                            .ok_or_else(|| left(&id))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let job = match (member, whole) {
                    (Err(job), _) => job,
                    (Ok(_), Some((packet, _))) => packet.0.clone(),
                    (Ok(_), None) => return Err(left(&id)),
                };
                packets.push(Cow::Owned((job, held)));
            }
            Ok(LockedPopulation { packets, reread })
        }
    }

    /// `Some` when the open packet's row is the one preparation read: its
    /// place, or `None` there when the scope did not admit it.
    fn kept(prepared: Option<&PreparedPopulation>, id: &Uuid, now: i64) -> Option<Option<usize>> {
        let kept = prepared?.jobs.get(id)?;
        (kept.version == now).then_some(kept.at)
    }

    fn kept_step(
        prepared: Option<&PreparedPopulation>,
        id: &Uuid,
        now: i64,
    ) -> Option<(usize, usize)> {
        let (version, at, place) = prepared?.steps.get(id)?;
        (*version == now).then_some((*at, *place))
    }

    /// Whether preparation left most of the step at `at` in the database.
    fn narrowed(prepared: Option<&PreparedPopulation>, (at, place): (usize, usize)) -> bool {
        prepared.is_some_and(|prepared| prepared.packets[at].1[place].status != StepStatus::Ready)
    }

    /// No writer passes the caller's locks, so a row named by one statement
    /// and absent from the next is a broken read, never an empty one.
    fn left(id: &Uuid) -> JobsError {
        JobsError::Storage(format!("row {id} left the population read under its locks"))
    }
}

#[cfg(test)]
#[cfg(feature = "postgres")]
mod tests {
    use super::*;
    use crate::native_selection_store::{NativeSelectionStore, SelectionDeadline};
    use crate::port::{JobFilter, JobsRepository};
    use crate::registry::WorkflowSpec;
    use crate::station_claim::{PullExecutor, TreePullInputs, head, head_in_tree};
    use crate::stations::StationSpec;
    use boss_core::job::{JobId, JobStatus, Priority, StepId, StepStatus};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    /// A fixed sequence, so a failure is the same failure twice.
    struct Draw(u64);
    impl Draw {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            usize::try_from((self.0 >> 33) % n as u64).unwrap()
        }
        fn of<T: Clone>(&mut self, from: &[T]) -> T {
            from[self.below(from.len())].clone()
        }
    }

    fn at() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-12-14T15:00:00Z")
            .unwrap()
            .into()
    }

    /// Everything the selector reads of a packet, in every state that
    /// changes its answer: the block, the recovery window, the car and the
    /// item it carries, beside prose no choice reads.
    fn job_metadata(draw: &mut Draw, others: &[Uuid]) -> Value {
        let mut metadata = json!({"description": "prose ".repeat(40 * (1 + draw.below(20)))});
        match draw.below(8) {
            0 => metadata["waiting_on"] = json!(Uuid::from_u128(7)),
            1 => {
                metadata[crate::recovery_hold::RECOVERED_AT] = json!("2026-12-12T00:00:00Z");
                metadata[crate::recovery_hold::HELD_DAYS] = json!(7);
            }
            2 => metadata[crate::recovery_hold::RECOVERED_AT] = json!("not an instant"),
            3 if !others.is_empty() => {
                metadata[crate::car::BACKLOG_ITEM] = json!(draw.of(others));
            }
            4 => metadata[crate::car::BUILT_BY] = json!("agent-test"),
            _ => {}
        }
        metadata
    }

    fn step_metadata(draw: &mut Draw, offered: &Value) -> Value {
        let mut metadata = match draw.below(6) {
            0 => json!({}),
            _ => offered.clone(),
        };
        metadata["procedure"] = json!("procedure ".repeat(20 * (1 + draw.below(10))));
        match draw.below(9) {
            0 => {
                metadata[crate::step_release::KEY] =
                    json!({crate::step_release::PULL_REFUSED: true, "at": "2026-12-14T14:59:00Z"});
            }
            1 => metadata["agent_model"] = json!("another-model"),
            2 => metadata["disposition"] = json!("build"),
            3 => metadata[crate::agent_spec::PROFILE_KEY] = json!(crate::eligibility::REVIEWER),
            4 => metadata["authority_role"] = json!("platform-admin"),
            5 => {
                metadata["waiting_on"] =
                    json!({"resource": "vcpu", "reason": "capacity-exhausted", "since": at()})
            }
            _ => {}
        }
        metadata
    }

    struct World {
        draw: Draw,
        template: (Job, Step),
        inputs: TreePullInputs,
        stations: Vec<StationSpec>,
        robot: PullExecutor,
        jobs: Vec<Uuid>,
        steps: Vec<Uuid>,
    }

    impl World {
        fn new(seed: u64) -> Self {
            let (root, child, (job, step), _, inputs, robot) =
                crate::station_claim::tree_pull_tests::urgent_fixture();
            // A clause that names no status and a mark no READY step needs
            // to lack: what the steps that cannot be handed out say about
            // themselves must not decide it.
            let mut unmarked = root.clone();
            unmarked.name = "unmarked".into();
            unmarked.id = None;
            unmarked.predicate = crate::station_queue::StationPredicate {
                step: Some(crate::station_queue::StepMatch {
                    slug: Some("work".into()),
                    metadata_unmarked: vec!["authority_role".into()],
                    ..Default::default()
                }),
                ..Default::default()
            };
            let mut flat = root.clone();
            flat.name = "flat".into();
            flat.id = None;
            flat.predicate = crate::station_queue::StationPredicate {
                step: Some(crate::station_queue::StepMatch {
                    slug: Some("work".into()),
                    status_in: vec![StepStatus::Ready],
                    ..Default::default()
                }),
                ..Default::default()
            };
            Self {
                draw: Draw(seed),
                template: (job, step),
                inputs,
                stations: vec![root, child, flat, unmarked],
                robot,
                jobs: Vec::new(),
                steps: Vec::new(),
            }
        }

        async fn admit(&mut self, repo: &crate::PgJobs) {
            let draw = &mut self.draw;
            let mut job = self.template.0.clone();
            job.id = JobId::new();
            job.title = format!("Packet {}", self.jobs.len());
            // The last has no protocol in the inputs: its pin is
            // unavailable, which a pull counts rather than judges.
            job.kind = draw.of(&[
                "fixture".to_string(),
                "fixture".into(),
                "urgent-fixture".into(),
                crate::regions::CAR_KIND.into(),
            ]);
            job.priority = draw.of(&[
                Priority::Standard,
                Priority::Standard,
                Priority::Scheduled,
                Priority::Urgent,
            ]);
            job.owner_id = draw.of(&["owner-a".to_string(), "owner-b".into()]);
            job.opened_at = Some(at() - chrono::Duration::minutes(draw.below(40) as i64));
            job.metadata = job_metadata(draw, &self.jobs);
            repo.create_job(&job).await.unwrap();
            let mut one_work = true;
            for order in 0..draw.below(5) {
                let mut step = self.template.1.clone();
                step.id = StepId::new();
                step.job_id = job.id;
                step.sort_order = i32::try_from(order / 2).unwrap();
                step.status = draw.of(&[
                    StepStatus::Ready,
                    StepStatus::Ready,
                    StepStatus::Pending,
                    StepStatus::Active,
                    StepStatus::Completed,
                    StepStatus::Skipped,
                ]);
                // A flat station refuses a packet with two claimable steps.
                if !(one_work && step.status == StepStatus::Ready) {
                    step.spec_slug = Some("elsewhere".into());
                } else {
                    one_work = false;
                }
                step.assignee_id = draw.of(&[
                    None,
                    None,
                    None,
                    Some("agent-test".to_string()),
                    Some("agent-other".into()),
                ]);
                step.metadata = step_metadata(draw, &self.template.1.metadata);
                repo.add_step(&step).await.unwrap();
                self.steps.push(*step.id.inner().as_uuid());
            }
            self.jobs.push(*job.id.inner().as_uuid());
        }

        /// One write of every kind that can land between the two reads.
        async fn disturb(&mut self, pool: &sqlx::PgPool, repo: &crate::PgJobs) {
            for kind in 0..10 {
                let job = self.draw.of(&self.jobs);
                let step = self.draw.of(&self.steps);
                let sql = match kind {
                    0 => {
                        let metadata = job_metadata(&mut self.draw, &self.jobs);
                        sqlx::query("UPDATE jobs SET metadata = $2 WHERE id = $1")
                            .bind(job)
                            .bind(metadata)
                            .execute(pool)
                            .await
                            .unwrap();
                        continue;
                    }
                    1 => {
                        let metadata =
                            step_metadata(&mut self.draw, &self.template.1.metadata.clone());
                        sqlx::query("UPDATE steps SET metadata = $2 WHERE id = $1")
                            .bind(step)
                            .bind(metadata)
                            .execute(pool)
                            .await
                            .unwrap();
                        continue;
                    }
                    2 => {
                        self.admit(repo).await;
                        continue;
                    }
                    3 => "UPDATE jobs SET priority = 'urgent', priority_number = 800 WHERE id = $1",
                    4 => "UPDATE jobs SET status = 'closed', closed_on = opened_on WHERE id = $1",
                    5 => {
                        "UPDATE jobs SET owner_id = CASE owner_id WHEN 'owner-a' THEN 'owner-b' ELSE 'owner-a' END WHERE id = $1"
                    }
                    6 => {
                        "UPDATE steps SET status = CASE status WHEN 'ready' THEN 'active' ELSE 'ready' END, spec_slug = 'elsewhere' WHERE id = $1"
                    }
                    7 => "UPDATE steps SET sort_order = sort_order + 3 WHERE id = $1",
                    8 => "DELETE FROM steps WHERE id = $1",
                    // A write that changes nothing still moves the version.
                    _ => "UPDATE jobs SET title = title WHERE id = $1",
                };
                let target = if sql.contains("steps") { step } else { job };
                sqlx::query(sql).bind(target).execute(pool).await.unwrap();
            }
        }

        /// Every answer the selector gives over `packets`: each station,
        /// asked for a robot and for a person, refusals in their own words.
        fn answers<P: std::borrow::Borrow<Packet>>(
            &self,
            scope: &JobScope,
            packets: &[P],
        ) -> Vec<String> {
            let active: BTreeMap<String, WorkflowSpec> = BTreeMap::new();
            let person = PullExecutor {
                model: None,
                model_class: None,
                ..self.robot.clone()
            };
            let mut declining = self.inputs.clone();
            declining.declined.extend(
                self.jobs
                    .iter()
                    .copied()
                    .take(crate::station_claim::MAX_DECLINED),
            );
            let mut answers = Vec::new();
            for station in &self.stations {
                if station.id.is_none() {
                    answers.push(format!(
                        "{:?}",
                        head(station, scope, &active, packets, at())
                    ));
                    continue;
                }
                for inputs in [&self.inputs, &declining] {
                    for executor in [&self.robot, &person] {
                        answers.push(format!(
                            "{:?}",
                            head_in_tree(station, scope, &active, packets, inputs, executor, at())
                        ));
                    }
                }
            }
            answers
        }
    }

    fn together(jobs: Vec<Job>, steps: &[Step]) -> Vec<Packet> {
        jobs.into_iter()
            .map(|job| {
                let held = steps
                    .iter()
                    .filter(|step| step.job_id == job.id)
                    .cloned()
                    .collect();
                (job, held)
            })
            .collect()
    }

    /// What the first read carries of a step that is not READY, said a
    /// second time in Rust so the statement is judged against a rule and
    /// not against itself.
    fn narrowed(step: &Step) -> Step {
        let mut step = step.clone();
        if step.status != StepStatus::Ready {
            step.metadata = match step.status {
                StepStatus::Completed => json!({"disposition": step.metadata.get("disposition")}),
                _ => json!({}),
            };
            step.fields = Vec::new();
        }
        step
    }

    fn narrowed_all(packets: &[Packet]) -> Vec<Packet> {
        packets
            .iter()
            .map(|(job, steps)| (job.clone(), steps.iter().map(narrowed).collect()))
            .collect()
    }

    /// A PULL'S FIRST READ DOES NOT GROW WITH WORK ALREADY DONE (backlog
    /// 312c9917). Sampled 2026-12-15, an open packet held 10.8 steps, about
    /// one of them READY, and half of everything the read carried was the
    /// receipts, procedures and evidence of the rest. Those may grow without
    /// bound here and the read stays the same size.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_first_read_carries_none_of_what_a_step_not_ready_holds() {
        let db = boss_testing::TestDb::new().await;
        let repo = crate::PgJobs::new(db.pool.clone());
        let mut world = World::new(7);
        for _ in 0..8 {
            world.admit(&repo).await;
        }
        let carried = async || {
            let read = repo.prepared_population(&JobScope::All).await.unwrap();
            serde_json::to_string(read.unwrap().packets()).unwrap()
        };
        let before = carried().await;
        let held = sqlx::query(
            "UPDATE steps SET metadata = metadata || jsonb_build_object('receipt', repeat('evidence ', 20000)),
                 fields = '[{\"name\":\"receipt\",\"field_type\":\"string\",\"required\":true}]'
             WHERE status <> 'ready'",
        )
        .execute(&db.pool)
        .await
        .unwrap()
        .rows_affected();
        assert!(held > 5, "{held} steps are not ready");
        assert_eq!(carried().await, before);
        sqlx::query(
            "UPDATE steps SET metadata = metadata || '{\"receipt\": \"kept\"}' WHERE status = 'ready'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let ready = carried().await;
        assert!(
            ready.contains("\"receipt\":\"kept\""),
            "a READY step is read whole"
        );
    }

    /// WHO GETS WHICH WORK IS UNCHANGED (backlog 312c9917). Both reads of a
    /// pull are held to the reads they replaced, over packets in every
    /// state the selector tells apart and under writes of every kind landing
    /// between the two: the same packets with the same steps in the same
    /// order, READY ones and the head's packet whole, so the same answer from
    /// every station for a robot and a person. `reread` is what says the second read is cheaper.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_population_checked_by_version_is_the_population_read_whole() {
        let db = boss_testing::TestDb::new().await;
        let repo = crate::PgJobs::new(db.pool.clone());
        let store = NativeSelectionStore::new(db.pool.clone());
        let deadline = SelectionDeadline::within(std::time::Duration::from_secs(1002));
        let mut world = World::new(312);
        for _ in 0..60 {
            world.admit(&repo).await;
        }
        let (mut moved, mut kept, mut chosen, mut refused) = (0, 0, 0, 0);
        let mut filled = 0;
        for round in 0..24 {
            let scope = match round % 3 {
                0 => JobScope::OwnerIs("owner-a".into()),
                _ => JobScope::All,
            };
            // Preparation, against the list it replaced.
            let prepared = repo.prepared_population(&scope).await.unwrap().unwrap();
            let filter = JobFilter {
                status: Some(JobStatus::Open),
                scope: scope.clone(),
                ..Default::default()
            };
            let open = crate::list_every::list_every(&repo, &filter, 1000)
                .await
                .unwrap();
            let ids: Vec<JobId> = open.iter().map(|job| job.id).collect();
            let steps = repo.list_steps_for_jobs(&ids).await.unwrap();
            let listed = together(open, &steps);
            assert_eq!(
                prepared.packets(),
                narrowed_all(&listed),
                "round {round}: preparation"
            );
            assert_eq!(
                world.answers(&scope, prepared.packets()),
                world.answers(&scope, &listed),
                "round {round}: the choice over what preparation kept is the choice over it all"
            );

            if round > 0 {
                world.disturb(&db.pool, &repo).await;
            }
            let mut tx = store
                .begin_all_input_fence_for(&store.clone())
                .await
                .unwrap();
            let open: Vec<Job> = crate::postgres::open_population_in(&mut tx)
                .await
                .unwrap()
                .into_iter()
                .filter(|job| scope.admits(job))
                .collect();
            let ids: Vec<JobId> = open.iter().map(|job| job.id).collect();
            let steps = crate::postgres::steps_for_jobs_on(&mut *tx, &ids)
                .await
                .unwrap();
            let whole = together(open, &steps);
            let head = *world.draw.of(&whole).0.id.inner().as_uuid();
            let locked = under_lock::LockedPopulation::read(
                &mut tx,
                Some(&prepared),
                &scope,
                &head,
                &deadline,
            )
            .await
            .unwrap();
            let now: Vec<Packet> = locked
                .packets
                .iter()
                .map(|packet| packet.clone().into_owned())
                .collect();
            assert_eq!(narrowed_all(&now), narrowed_all(&whole), "round {round}");
            let of = |packets: &[Packet]| {
                packets
                    .iter()
                    .find(|(job, _)| *job.id.inner().as_uuid() == head)
                    .cloned()
            };
            assert_eq!(of(&now), of(&whole), "round {round}: the head is whole");
            let was = prepared
                .packets()
                .iter()
                .find(|(job, _)| *job.id.inner().as_uuid() == head);
            filled += usize::from(was.cloned() != of(&whole));
            let borrowed = locked
                .packets
                .iter()
                .filter(|packet| matches!(packet, std::borrow::Cow::Borrowed(_)))
                .count();
            // The head may be copied to be made whole without having moved.
            assert!(
                [0, 1].contains(&(whole.len() - borrowed - locked.reread)),
                "round {round}: {borrowed} borrowed, {} reread of {}",
                locked.reread,
                whole.len()
            );
            if round == 0 {
                assert_eq!(locked.reread, 0, "nothing moved, so nothing is loaded");
            }
            assert!(
                locked.reread <= 10,
                "round {round}: ten writes cannot move {} packets",
                locked.reread
            );
            let answers = world.answers(&scope, &locked.packets);
            assert_eq!(answers, world.answers(&scope, &whole), "round {round}");
            // The choice preparation made is judged against this one, so a
            // round whose answer moved is a round the lock had to see.
            moved += usize::from(answers != world.answers(&scope, prepared.packets()));
            kept += borrowed;
            chosen += answers.iter().filter(|a| a.starts_with("Ok(Some")).count();
            refused += answers.iter().filter(|a| a.starts_with("Err")).count();

            // A population read under another scope vouches for nothing.
            let foreign = under_lock::LockedPopulation::read(
                &mut tx,
                Some(&prepared),
                &JobScope::OwnerIs("owner-b".into()),
                &head,
                &deadline,
            )
            .await
            .unwrap();
            assert_eq!(foreign.reread, foreign.packets.len());
            assert!(
                foreign
                    .packets
                    .iter()
                    .all(|packet| packet.0.owner_id == "owner-b")
            );
            tx.rollback().await.unwrap();
        }
        eprintln!(
            "24 rounds: answer moved in {moved}, packets kept {kept}, heads {chosen}, refusals {refused}"
        );
        assert!(
            moved > 5,
            "the writes must change who gets which work: {moved}"
        );
        assert!(
            kept > 500 && chosen > 20 && refused > 0 && filled > 5,
            "{kept} {chosen} {refused} {filled}"
        );
    }
}
