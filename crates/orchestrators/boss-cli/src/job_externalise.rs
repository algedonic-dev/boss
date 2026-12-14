//! `boss job externalise <packet>` — give a packet past its budget back
//! the bytes its large values take, keeping every original (backlog
//! 4f8783fb, design 6ab85352 point 5).
//!
//! WHY. Every write to a packet stages one event carrying its whole row,
//! so a packet that reached the 983,040-byte event bound takes no further
//! write: on 2026-10-15 packet 6cd6c935 refused a short note at 983,662
//! bytes. This is the writer's half of the repair. Each value is stored
//! in the file store, attached to the packet, and READ BACK AND HASHED
//! before anything else; only then does one POST name the references, and
//! the jobs API judges each against the value on the row it has locked.
//! A value that does not read back equal stops the run with the packet
//! untouched. Once the swap has landed and been read back, every
//! reference on the packet is read, verified and pinned, so a run cut
//! short between the two is finished by running it again.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use boss_core::evidence::{EvidenceError, EvidenceRef, externalise_json, sha256_hex};
use boss_jobs::externalise::{Movable, Survey};
use serde_json::Value;

use crate::evidence_store::FileStore;
use crate::identity::Signature;
use crate::machine_http::MachineClient;

/// What the state event spends on one moved key in its move list: the
/// key, its quotes and a comma.
fn listed(key: &str) -> usize {
    key.len() + 3
}

pub async fn run(job_ref: &str, keys: &[String], dry_run: bool) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let id = crate::job::fetch_and_resolve(&http, job_ref).await?;
    let jobs_base = crate::sor_client::resolve_jobs_base(None)?;
    let content = crate::tenant_publish::service_on_door(&jobs_base, "content")?;
    let method = if dry_run {
        reqwest::Method::GET
    } else {
        reqwest::Method::POST
    };
    let signature = crate::identity::signature_for(&method, &path(&id), crate::identity::caller());
    let door = Door {
        http: &http,
        jobs_base: &jobs_base,
        content_base: &content,
        signature,
        id: &id,
    };
    print!("{}", door.externalise(keys, dry_run).await?);
    Ok(())
}

fn path(id: &str) -> String {
    format!("/api/jobs/{id}/externalise")
}

/// The seam the wire tests drive: explicit bases, the caller's signature.
struct Door<'a> {
    http: &'a MachineClient,
    jobs_base: &'a str,
    content_base: &'a str,
    signature: Signature,
    id: &'a str,
}

/// What the run stored, in the order it stored it.
#[derive(Default)]
struct Stored {
    references: Vec<(String, EvidenceRef)>,
    /// Keys whose bytes the store already holds for another target, with
    /// its words: they cannot also be attached here, so they stay inline.
    elsewhere: Vec<(String, String)>,
    saves: usize,
}

impl Stored {
    /// What an error after an upload owes its reader.
    fn attached(&self) -> String {
        if self.references.is_empty() {
            return "no original was stored".into();
        }
        let named: Vec<String> = self
            .references
            .iter()
            .map(|(key, r)| format!("{key:?} as file {}", r.file_id))
            .collect();
        format!(
            "these originals were already stored and stay attached: {}; a re-run reuses them",
            named.join(", ")
        )
    }
}

impl Door<'_> {
    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        crate::sor_client::api_at_signed(
            self.http,
            self.jobs_base,
            method.clone(),
            path,
            body,
            self.signature.clone(),
        )
        .await?
        .with_context(|| format!("{method} {path} answered no body"))
    }

    async fn metadata(&self) -> Result<serde_json::Map<String, Value>> {
        let job = self
            .call(
                reqwest::Method::GET,
                &format!("/api/jobs/{}", self.id),
                None,
            )
            .await?;
        job.get("metadata")
            .and_then(Value::as_object)
            .cloned()
            .context("the packet read carries no metadata object")
    }

    async fn survey(&self) -> Result<Survey> {
        let answer = self
            .call(reqwest::Method::GET, &path(self.id), None)
            .await?;
        serde_json::from_value(answer).context("the externalise survey is not one")
    }

    async fn externalise(&self, keys: &[String], dry_run: bool) -> Result<String> {
        let survey = self.survey().await?;
        let row = self.metadata().await?;
        let wanted = wanted(&survey, &row, keys)?;
        let mut report = format!(
            "packet {}: its state event encodes to {} bytes (half the bound {}, budget {}, bound \
             {})\n",
            self.id, survey.event_bytes, survey.warn_at, survey.budget, survey.bound
        );
        for held in &survey.held {
            report.push_str(&format!("  stays inline: {}\n", held.why));
        }
        if !keys.is_empty() && !wanted.is_empty() && survey.event_bytes < survey.warn_at {
            bail!(
                "{report}the door repairs a packet at or past half the bound, and this one is \
                 under it; nothing was stored or written"
            );
        }
        // What a run nobody named keys for leaves alone, and the packet
        // it would leave: said before anything is stored, so a run that
        // cannot reach the line does not read as one that did.
        let named: Vec<&Movable> = survey
            .movable
            .iter()
            .filter(|m| keys.is_empty() && !wanted.contains(m))
            .collect();
        let reaches = survey.event_bytes - wanted.iter().map(|m| m.saves).sum::<usize>();
        if reaches >= survey.warn_at && !named.is_empty() {
            report.push_str(&format!(
                "  moving every value whose name carries a date or an id leaves about {reaches} \
                 bytes. These have fixed names, which something may read in place, so each moves \
                 only when named with --key: {}\n",
                named
                    .iter()
                    .take(20)
                    .map(|m| format!("{} ({} bytes)", m.key, m.bytes))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            if wanted.is_empty() {
                bail!("{report}nothing was stored or written; the packet is as it was");
            }
        }
        // Judged before any upload: a swap that still cannot be staged
        // would store originals for nothing.
        let least = survey.event_bytes - wanted.iter().map(|m| m.saves).sum::<usize>()
            + wanted.iter().map(|m| listed(&m.key)).sum::<usize>();
        if !wanted.is_empty() && least > survey.bound {
            bail!(
                "{report}moving every value asked for would still leave about {least} bytes, over \
                 the {}-byte event bound, so the swap could not be recorded; nothing was stored \
                 or written",
                survey.bound
            );
        }
        // Named keys all move; otherwise the largest one-off value, until
        // the packet is back under half the bound.
        let stop = keys.is_empty();
        if !stop || survey.event_bytes >= survey.warn_at {
            surveyed(&wanted, &row).with_context(|| {
                format!(
                    "packet {}: nothing was stored or written. Run it again",
                    self.id
                )
            })?;
        }
        if dry_run {
            let mut saves = 0;
            for m in &wanted {
                if stop && survey.event_bytes - saves < survey.warn_at {
                    break;
                }
                saves += m.saves;
                report.push_str(&format!(
                    "  would move {} ({} bytes, sha256 {})\n",
                    m.key, m.bytes, m.sha256
                ));
            }
            report.push_str(&format!(
                "dry run: nothing was stored or written; the packet would encode to about {} \
                 bytes\n",
                survey.event_bytes - saves
            ));
            return Ok(report);
        }
        let stored = self.store(&survey, &row, &wanted, stop).await?;
        for (key, why) in &stored.elsewhere {
            report.push_str(&format!(
                "  {key:?} stays inline: the file store already holds these exact bytes under \
                 another attachment ({why})\n"
            ));
        }
        if stored.references.is_empty() {
            if !wanted.is_empty() && survey.event_bytes >= survey.warn_at {
                bail!("{report}nothing could be moved; the packet is as it was");
            }
            report.push_str("  nothing to move\n");
        } else {
            report.push_str(&self.swap(&stored).await?);
        }
        self.settle(report).await
    }

    /// Store each wanted original, read back and hashed, until enough
    /// is. Nothing is written to the packet here.
    async fn store(
        &self,
        survey: &Survey,
        row: &serde_json::Map<String, Value>,
        wanted: &[Movable],
        stop: bool,
    ) -> Result<Stored> {
        let store = FileStore::new(
            self.http,
            self.content_base,
            self.signature.clone(),
            self.id,
        );
        let mut out = Stored::default();
        for m in wanted {
            if stop && survey.event_bytes - out.saves < survey.warn_at {
                break;
            }
            // [`surveyed`] has held every wanted value to the survey's
            // hash, so a key is here; one that moves from now on is the
            // jobs API's to refuse, under the row's lock.
            let Some(value) = row.get(&m.key) else {
                bail!(
                    "metadata key {:?} left packet {} between two reads; the packet was not \
                     written, {}. Run it again",
                    m.key,
                    self.id,
                    out.attached()
                );
            };
            match externalise_json(&store, value).await {
                Ok(reference) => {
                    out.saves += m.saves;
                    out.references.push((m.key.clone(), reference));
                }
                Err(EvidenceError::HeldElsewhere(why)) => out.elsewhere.push((m.key.clone(), why)),
                Err(e) => {
                    return Err(anyhow::Error::new(e).context(format!(
                        "metadata key {:?}: its original did not store and read back, so the \
                         packet was not written; {}",
                        m.key,
                        out.attached()
                    )));
                }
            }
        }
        Ok(out)
    }

    /// The one write, and its read-back.
    async fn swap(&self, stored: &Stored) -> Result<String> {
        let references: BTreeMap<&str, Value> = stored
            .references
            .iter()
            .map(|(key, r)| (key.as_str(), r.to_value()))
            .collect();
        let answer = self
            .call(
                reqwest::Method::POST,
                &path(self.id),
                Some(serde_json::json!({ "references": references })),
            )
            .await
            .with_context(|| {
                format!(
                    "the swap on packet {} was not confirmed; {}. Read the packet: a refusal \
                     wrote nothing, and if the swap did land, a re-run verifies and pins it",
                    self.id,
                    stored.attached()
                )
            })?;
        let row = self.metadata().await.with_context(|| {
            format!(
                "the swap on packet {} was answered {answer}, and reading it back failed; its \
                 originals are stored and not yet pinned. A re-run verifies and pins them",
                self.id
            )
        })?;
        let mut report = String::new();
        let mut gone = Vec::new();
        for (key, r) in &stored.references {
            if row.get(key) == references.get(key.as_str()) {
                report.push_str(&format!(
                    "  {key}: moved, held whole as file {} ({} bytes, sha256 {})\n",
                    r.file_id, r.size_bytes, r.sha256
                ));
            } else {
                gone.push(key.as_str());
            }
        }
        if !gone.is_empty() {
            bail!(
                "{report}the swap was answered {answer}, but the packet does not hold the \
                 reference under {}: another writer has moved it since. {}",
                gone.join(", "),
                stored.attached()
            );
        }
        report.push_str(&format!(
            "  its state event now encodes to {} bytes\n",
            answer["event_bytes"]
        ));
        Ok(report)
    }

    /// Read, verify and pin every reference the packet carries — this
    /// run's, and any an interrupted run left unpinned.
    async fn settle(&self, report: String) -> Result<String> {
        let store = FileStore::new(
            self.http,
            self.content_base,
            self.signature.clone(),
            self.id,
        );
        let mut verified = Vec::new();
        let mut broken = Vec::new();
        for (key, value) in self.metadata().await? {
            let Some(reference) = EvidenceRef::from_value(&value) else {
                continue;
            };
            let read = match reference {
                Ok(r) => r.read(&store).await.map(|_| r),
                Err(e) => Err(e),
            };
            match read {
                Ok(r) => verified.push((key, r)),
                Err(e) => broken.push(format!("key {key:?}: {e}")),
            }
        }
        let (mut report, unpinned) = crate::job::pin_each(
            self.http,
            self.content_base,
            self.signature.clone(),
            self.id,
            &verified,
            report,
        )
        .await;
        broken.extend(unpinned);
        if !broken.is_empty() {
            bail!(
                "{report}packet {}: what is reported above stands, but {}. Run it again once the \
                 file store answers: it moves nothing twice",
                self.id,
                broken.join("; ")
            );
        }
        report.push_str(&format!(
            "boss job: {} — every reference it carries was read back equal and is pinned ({})\n",
            self.id,
            verified.len()
        ));
        Ok(report)
    }
}

/// The survey and the packet read are two reads, and the store uploads
/// the second while the plan is the first's. A value that moved between
/// them refuses the run before anything is planned or stored: a dry run
/// would name a hash the packet no longer holds, and a real one would
/// store a value no survey judged, for the jobs API to judge alone. The
/// hash is the one the reference would name ([`EvidenceRef`]'s json-v1
/// bytes), so the check is the one every later reader makes. A move
/// after this read is the jobs API's to refuse, under the row's lock.
fn surveyed(wanted: &[Movable], row: &serde_json::Map<String, Value>) -> Result<()> {
    for m in wanted {
        let now = row
            .get(&m.key)
            .map(serde_json::to_vec)
            .transpose()?
            .map(|bytes| sha256_hex(&bytes));
        if now.as_deref() != Some(m.sha256.as_str()) {
            bail!(
                "metadata key {:?} changed on the packet since the survey, so the survey no \
                 longer describes it",
                m.key
            );
        }
    }
    Ok(())
}

/// The values this run was asked to move: the named ones, each of which
/// the door must be able to move or already hold by reference, or every
/// movable one whose name is a one-off's, largest first. A fixed name is
/// one something may read in place, and the door's inventory of those is
/// a list, not a proof, so it moves only when an operator names it
/// ([`boss_jobs::read_in_place`], review 384cd606).
fn wanted(
    survey: &Survey,
    row: &serde_json::Map<String, Value>,
    keys: &[String],
) -> Result<Vec<Movable>> {
    if keys.is_empty() {
        return Ok(survey
            .movable
            .iter()
            .filter(|m| boss_jobs::read_in_place::is_one_off(&m.key))
            .cloned()
            .collect());
    }
    let mut out: Vec<Movable> = Vec::new();
    for key in keys {
        if row
            .get(key)
            .is_some_and(|v| EvidenceRef::from_value(v).is_some())
            || out.iter().any(|m| &m.key == key)
        {
            continue;
        }
        match survey.movable.iter().find(|m| &m.key == key) {
            Some(m) => out.push(m.clone()),
            None => {
                let why = survey.held.iter().find(|h| &h.key == key).map_or(
                    "the packet holds no value there large enough to move",
                    |h| h.why.as_str(),
                );
                bail!("metadata key {key:?} cannot be moved: {why}; nothing was stored or written");
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::response::IntoResponse;
    use boss_core::job::{Job, JobStatus, Priority, Subject};
    use boss_jobs::packet_budget::{BOUND, WARN_AT};
    use boss_jobs::registry::{StepSpec, WorkflowSpec};
    use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository, WorkflowRegistry};
    use serde_json::json;

    use super::*;

    const LOGIN: &str = "agent-claude-b";

    async fn listen(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        base
    }

    /// Which request a concurrent writer races, changing the stored row
    /// once, just before the jobs API answers it.
    #[derive(Clone, Copy, PartialEq)]
    enum Race {
        /// The externalise POST: after every original was stored.
        Swap,
        /// The first packet read: after the survey has answered.
        PacketRead,
    }

    /// The real jobs router over a packet, with `change` run once on the
    /// store as the request `race` names arrives.
    async fn jobs_api(
        metadata: Value,
        race: Race,
        change: impl Fn(&mut Job) + Send + Sync + Clone + 'static,
    ) -> (String, Arc<InMemoryJobs>, String) {
        let kinds = Arc::new(InMemoryWorkflows::for_fixture());
        kinds
            .seed(WorkflowSpec::platform_seed(
                "evidence-heavy",
                "Evidence heavy",
                "platform",
                vec!["custom".into()],
                vec![StepSpec {
                    title: "work".into(),
                    kind: "task".into(),
                    ready_when: "job.metadata.questions.0.anchor = \"Q1\"".into(),
                    ..Default::default()
                }],
            ))
            .unwrap();
        let kinds: Arc<dyn WorkflowRegistry> = kinds;
        let jobs = Arc::new(InMemoryJobs::new().with_workflows(kinds.clone()));
        let mut job = Job::new(
            "evidence-heavy",
            Subject::new("custom", "fixture"),
            "Evidence-heavy",
            LOGIN,
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
        );
        job.status = JobStatus::Open;
        job.metadata = metadata;
        jobs.create_job(&job).await.unwrap();
        let bus = boss_testing::RecordingEventBus::new();
        let publisher = boss_core::publisher::DomainPublisher::new(
            bus.clone() as Arc<dyn boss_core::port::EventBus>,
            "jobs",
        );
        let router = boss_jobs::http::router(boss_jobs::http::JobsApiState {
            kind_registry: Some(kinds),
            ..boss_jobs::http::JobsApiState::minimal(
                jobs.clone(),
                bus,
                publisher,
                Arc::new(boss_policy_client::PermissivePolicyClient),
                Arc::new(boss_clock_client::WallClockClient),
            )
        });
        let (store, id) = (jobs.clone(), job.id);
        let raced = Arc::new(AtomicBool::new(false));
        let router = router.layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let (store, change, raced) = (store.clone(), change.clone(), raced.clone());
                let this = match race {
                    Race::Swap => req.method() == axum::http::Method::POST,
                    Race::PacketRead => {
                        req.method() == axum::http::Method::GET
                            && req.uri().path() == format!("/api/jobs/{id}")
                    }
                };
                async move {
                    if this && !raced.swap(true, Ordering::SeqCst) {
                        let mut job = store.get_job(&id).await.unwrap().unwrap();
                        change(&mut job);
                        store
                            .update_job_at(&job, JobStatus::Open, chrono::Utc::now(), &[])
                            .await
                            .unwrap();
                    }
                    next.run(req).await
                }
            },
        ));
        (listen(router).await, jobs, job.id.to_string())
    }

    /// The real files router; while `corrupt` is set, every stored
    /// object is served with its last byte changed, and while `pins` is
    /// set its pin door answers 503.
    async fn files(corrupt: Arc<AtomicBool>, pins: Arc<AtomicBool>) -> String {
        let real = boss_content::files::http::router(boss_content::files::http::FilesApiState {
            repo: Arc::new(boss_content::files::InMemoryFileRepository::new()),
            storage: Arc::new(boss_content::files::InMemoryFileStorage::new()),
            publisher: None,
            policy: Arc::new(boss_policy_client::PermissivePolicyClient),
            bucket: "test".into(),
            pool: None,
            clock: Arc::new(boss_clock_client::WallClockClient),
        });
        listen(real.layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let (corrupt, pins) = (corrupt.clone(), pins.clone());
                async move {
                    let path = req.uri().path().to_string();
                    if pins.load(Ordering::SeqCst) && path.ends_with("/pin") {
                        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "dark")
                            .into_response();
                    }
                    let read =
                        req.method() == axum::http::Method::GET && path.starts_with("/api/files/");
                    let answer = next.run(req).await;
                    if !(read && corrupt.load(Ordering::SeqCst)) {
                        return answer;
                    }
                    let mut bytes = axum::body::to_bytes(answer.into_body(), usize::MAX)
                        .await
                        .unwrap()
                        .to_vec();
                    if let Some(last) = bytes.last_mut() {
                        *last ^= 1;
                    }
                    bytes.into_response()
                }
            },
        )))
        .await
    }

    struct World {
        http: MachineClient,
        jobs_base: String,
        content: String,
        jobs: Arc<InMemoryJobs>,
        id: String,
        corrupt: Arc<AtomicBool>,
        pins: Arc<AtomicBool>,
    }

    impl World {
        async fn new(metadata: Value) -> Self {
            Self::racing(metadata, Race::Swap, |_| {}).await
        }

        async fn racing(
            metadata: Value,
            race: Race,
            change: impl Fn(&mut Job) + Send + Sync + Clone + 'static,
        ) -> Self {
            let (jobs_base, jobs, id) = jobs_api(metadata, race, change).await;
            let corrupt = Arc::new(AtomicBool::new(false));
            let pins = Arc::new(AtomicBool::new(false));
            Self {
                http: crate::sor_client::machine_client().unwrap(),
                content: files(corrupt.clone(), pins.clone()).await,
                jobs_base,
                jobs,
                id,
                corrupt,
                pins,
            }
        }

        async fn run(&self, keys: &[&str], dry_run: bool) -> Result<String> {
            let keys: Vec<String> = keys.iter().map(|k| (*k).to_string()).collect();
            Door {
                http: &self.http,
                jobs_base: &self.jobs_base,
                content_base: &self.content,
                signature: Signature::As(LOGIN.into()),
                id: &self.id,
            }
            .externalise(&keys, dry_run)
            .await
        }

        async fn metadata(&self) -> Value {
            let id = boss_core::job::JobId::from_uuid(self.id.parse().unwrap());
            self.jobs.get_job(&id).await.unwrap().unwrap().metadata
        }

        async fn events(&self) -> usize {
            let id = boss_core::job::JobId::from_uuid(self.id.parse().unwrap());
            self.jobs.events_for_job(&id, 100).await.unwrap().len()
        }

        async fn files(&self) -> Vec<Value> {
            self.http
                .get(format!(
                    "{}/api/files?target_kind=job&target_id={}",
                    self.content, self.id
                ))
                .header("x-boss-user", crate::identity::header(LOGIN))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap()
        }

        async fn pinned(&self) -> usize {
            let rows = self.files().await;
            rows.iter().filter(|r| !r["pin"].is_null()).count()
        }
    }

    /// Over the bound itself, and each value under the store's part limit.
    fn heavy() -> Value {
        json!({
            "big_20261005": "\u{e9}\r\n".repeat(BOUND / 13),
            "bigger_20261005": "b".repeat(BOUND / 2 + 60_000),
            "later_20261005": "l".repeat(60_000),
            "questions": [{"anchor": "Q1", "proposal": "q".repeat(4_000)}],
            "kept": true,
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_largest_values_move_until_the_packet_is_under_half_its_bound() {
        let world = World::new(heavy()).await;
        let report = world.run(&[], false).await.expect("moved");
        let left = world.metadata().await;
        let store = FileStore::new(
            &world.http,
            &world.content,
            Signature::As(LOGIN.into()),
            &world.id,
        );
        // The largest alone leaves it at or past half; the next is enough.
        for key in ["bigger_20261005", "big_20261005"] {
            assert!(
                EvidenceRef::from_value(&left[key]).is_some(),
                "{key}: {report}"
            );
            assert_eq!(
                boss_core::evidence::resolve(&store, &left[key])
                    .await
                    .unwrap(),
                heavy()[key],
                "the original, read back from the store"
            );
        }
        assert_eq!(
            left["later_20261005"],
            heavy()["later_20261005"],
            "it stopped there"
        );
        assert_eq!(left["questions"], heavy()["questions"]);
        assert_eq!((world.files().await.len(), world.pinned().await), (2, 2));
        assert_eq!(world.events().await, 1);
        let survey: Value = world
            .http
            .get(format!("{}{}", world.jobs_base, path(&world.id)))
            .header("x-boss-user", crate::identity::header(LOGIN))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let bytes = survey["event_bytes"].as_u64().unwrap() as usize;
        assert!(bytes < WARN_AT, "{survey}");
        assert!(
            report.contains(&format!("now encodes to {bytes} bytes")),
            "{report}"
        );

        // Run again: nothing moves, nothing is stored twice.
        let again = world.run(&[], false).await.expect("nothing to do");
        assert!(again.contains("nothing to move"), "{again}");
        assert_eq!(world.metadata().await, left);
        assert_eq!((world.files().await.len(), world.events().await), (2, 1));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_dry_run_names_the_moves_and_touches_nothing() {
        let world = World::new(heavy()).await;
        let report = world.run(&[], true).await.expect("planned");
        assert!(report.contains("would move bigger_20261005"), "{report}");
        assert!(report.contains("would move big_20261005 ("), "{report}");
        assert!(!report.contains("would move later_20261005"), "{report}");
        assert!(
            report.contains("\"questions\""),
            "names what it holds: {report}"
        );
        assert_eq!(world.metadata().await, heavy());
        assert_eq!((world.files().await.len(), world.events().await), (0, 0));
    }

    /// THE STOP THE DOOR IS FOR: an original that does not read back equal
    /// leaves the packet exactly as it was.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_original_that_does_not_read_back_equal_sends_nothing() {
        let world = World::new(heavy()).await;
        world.corrupt.store(true, Ordering::SeqCst);
        let err = world.run(&[], false).await.expect_err("refused");
        let said = format!("{err:#}");
        assert!(said.contains("\"bigger_20261005\""), "{said}");
        assert!(said.contains("not written"), "{said}");
        assert_eq!(world.metadata().await, heavy());
        assert_eq!((world.events().await, world.pinned().await), (0, 0));
    }

    /// The value moves after it was stored and before the swap: the jobs
    /// API's hash against the locked row refuses, and the refusal names
    /// the stored originals.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_value_that_moved_before_the_swap_is_kept_and_the_stored_files_are_named() {
        let world = World::racing(heavy(), Race::Swap, |job| {
            job.metadata["big_20261005"] = json!("a concurrent writer's value".repeat(100));
        })
        .await;
        let err = world.run(&[], false).await.expect_err("refused");
        let said = format!("{err:#}");
        assert!(said.contains("409"), "{said}");
        let files = world.files().await;
        assert_eq!(files.len(), 2, "both were stored first");
        for row in &files {
            assert!(said.contains(row["id"].as_str().unwrap()), "{said}");
            assert!(row["pin"].is_null(), "a pin is permanent: {row}");
        }
        let left = world.metadata().await;
        assert_eq!(left["bigger_20261005"], heavy()["bigger_20261005"]);
        assert_eq!(world.events().await, 0);
    }

    /// The value moves after the survey and before the packet read the
    /// run stores from. The survey judged bytes the packet no longer
    /// holds, so neither the plan nor the store may run on it: a dry run
    /// would name a hash that is not on the packet, and a real one would
    /// store a value no survey judged. The same length, so the size alone
    /// cannot vouch for it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_value_that_moved_after_the_survey_stores_and_plans_nothing() {
        let mut changed = heavy();
        changed["big_20261005"] = json!("\u{f1}\r\n".repeat(BOUND / 13));
        assert_eq!(
            serde_json::to_vec(&changed["big_20261005"]).unwrap().len(),
            serde_json::to_vec(&heavy()["big_20261005"]).unwrap().len(),
        );
        for dry_run in [true, false] {
            let next = changed.clone();
            let world = World::racing(heavy(), Race::PacketRead, move |job| {
                job.metadata = next.clone();
            })
            .await;
            let err = world
                .run(&[], dry_run)
                .await
                .expect_err("the survey is stale");
            let said = format!("{err:#}");
            assert!(
                said.contains("\"big_20261005\"") && said.contains("since the survey"),
                "{said}"
            );
            assert!(said.contains("nothing was stored or written"), "{said}");
            assert_eq!(world.metadata().await, changed, "the other writer's");
            assert_eq!((world.files().await.len(), world.events().await), (0, 0));
        }
    }

    /// The pin door is dark after the swap committed: the error says what
    /// stands, and the same command run again finishes the pins.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unpinned_swap_is_named_and_a_re_run_pins_it() {
        let world = World::new(heavy()).await;
        world.pins.store(true, Ordering::SeqCst);
        let err = world.run(&[], false).await.expect_err("the pins are owed");
        let said = format!("{err:#}");
        assert!(said.contains("NOT pinned"), "{said}");
        assert!(said.contains("moved, held whole as file"), "{said}");
        let left = world.metadata().await;
        assert_eq!((world.events().await, world.pinned().await), (1, 0));
        world.pins.store(false, Ordering::SeqCst);
        world.run(&[], false).await.expect("the pins are finished");
        assert_eq!(world.pinned().await, 2);
        assert_eq!(world.metadata().await, left);
        assert_eq!((world.files().await.len(), world.events().await), (2, 1));
    }

    /// A reference already on the packet whose bytes no longer read back
    /// is named, and is not pinned as if they did.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reference_whose_bytes_do_not_read_back_is_named() {
        let lost = EvidenceRef {
            file_id: uuid::Uuid::new_v4(),
            sha256: "0".repeat(64),
            size_bytes: 9,
            mime: boss_core::evidence::JSON_MIME.into(),
            encoding: boss_core::evidence::Encoding::JsonV1,
        };
        let world = World::new(json!({"lost": lost.to_value()})).await;
        let err = world.run(&[], false).await.expect_err("named");
        let said = format!("{err:#}");
        // The store's 404 says the file is absent, not merely unread
        // (backlog 065b9d3c).
        assert!(
            said.contains("\"lost\"") && said.contains("is absent from the file store"),
            "{said}"
        );
        assert!(said.contains(&lost.file_id.to_string()), "{said}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_named_key_moves_alone_and_one_the_door_holds_is_refused_by_name() {
        let world = World::new(heavy()).await;
        for (key, why) in [("questions", "pinned workflow"), ("absent", "no value")] {
            let err = world
                .run(&["bigger_20261005", key], false)
                .await
                .expect_err(key);
            let said = format!("{err:#}");
            assert!(said.contains(key) && said.contains(why), "{said}");
        }
        assert_eq!((world.files().await.len(), world.events().await), (0, 0));
        world.run(&["big_20261005"], false).await.expect("moved");
        let left = world.metadata().await;
        assert!(EvidenceRef::from_value(&left["big_20261005"]).is_some());
        assert_eq!(left["bigger_20261005"], heavy()["bigger_20261005"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_packet_under_half_its_bound_stores_nothing() {
        let light = json!({"receipt": "r".repeat(80_000)});
        let world = World::new(light.clone()).await;
        let report = world.run(&[], false).await.expect("nothing to do");
        assert!(report.contains("nothing to move"), "{report}");
        let err = world.run(&["receipt"], false).await.expect_err("refused");
        assert!(format!("{err:#}").contains("under it"), "{err:#}");
        assert_eq!(world.metadata().await, light);
        assert_eq!((world.files().await.len(), world.events().await), (0, 0));
    }

    /// A packet whose named move still leaves it over the bound is refused
    /// before anything is uploaded.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_move_that_cannot_be_recorded_stores_nothing() {
        let mut vast = heavy();
        vast["bigger_20261005"] = json!("b".repeat(BOUND));
        let world = World::new(vast.clone()).await;
        let err = world
            .run(&["later_20261005"], false)
            .await
            .expect_err("refused");
        assert!(format!("{err:#}").contains("nothing was stored"), "{err:#}");
        assert_eq!(world.metadata().await, vast);
        assert_eq!(world.files().await.len(), 0);
    }

    /// Work-session 05b08868 as read on 2026-12-01, in the names and
    /// sizes the choice turns on: `handoff` is the largest value, its
    /// dated forms and the orders are read in place, and the rest are the
    /// frozen journal this repair exists for, some under fixed names.
    fn session() -> Value {
        let mut md = json!({
            "handoff": {"at": "2026-12-01T08:55:00Z", "by": LOGIN, "text": "h".repeat(63_700)},
            "handoff_20261123T1405Z": {"text": "d".repeat(4_300)},
            "david_order_20261124T171058Z": {"text": "o".repeat(3_000)},
            "delegated_decision_20261123T200219Z": {"text": "j".repeat(11_700)},
            "coordinator_canonical_20261123T2316": {"text": "j".repeat(9_500)},
            "coordinator_estate_refresh": {"text": "e".repeat(8_100)},
            "coordinator_cycle": {"text": "c".repeat(7_700)},
        });
        for i in 0..350 {
            md[format!("cycle_native_20261123T{i:04}Z")] = json!({"text": "n".repeat(1_190)});
        }
        md
    }

    /// Review 384cd606, B1: with no key named, the run moved `handoff`
    /// and nothing else. It moves the dated journal, largest first, and
    /// what `boss orient` reads of the handoff is what it read before.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_frozen_journal_moves_and_the_handoff_a_reader_parses_does_not() {
        let world = World::new(session()).await;
        let before = world.metadata().await;
        let report = world.run(&[], false).await.expect("moved");
        let left = world.metadata().await;
        for key in [
            "handoff",
            "handoff_20261123T1405Z",
            "david_order_20261124T171058Z",
            "coordinator_estate_refresh",
            "coordinator_cycle",
        ] {
            assert_eq!(left[key], before[key], "{key}: {report}");
        }
        let moved = |md: &Value, key: &str| EvidenceRef::from_value(&md[key]).is_some();
        for key in [
            "delegated_decision_20261123T200219Z",
            "coordinator_canonical_20261123T2316",
        ] {
            assert!(moved(&left, key), "{key}: {report}");
        }
        assert_eq!(
            crate::handoff::current_handoff(&left),
            crate::handoff::current_handoff(&before)
        );
        // Under the line, so a second run moves nothing and stores nothing.
        let again = world.run(&[], false).await.expect("nothing to do");
        assert!(again.contains("nothing to move"), "{again}");
        assert_eq!(world.metadata().await, left);

        // A journal key under a fixed name stays movable: by its name.
        let world = World::new(session()).await;
        world
            .run(&["coordinator_cycle"], false)
            .await
            .expect("moved");
        let left = world.metadata().await;
        assert!(moved(&left, "coordinator_cycle"));
        for key in [
            "handoff",
            "handoff_20261123T1405Z",
            "david_order_20261124T171058Z",
        ] {
            let err = world.run(&[key], false).await.expect_err(key);
            assert!(format!("{err:#}").contains("read in place"), "{err:#}");
        }
        assert_eq!(world.metadata().await, left);
    }

    /// Over the line with nothing but fixed names: the run says which, and
    /// is not a success that moved nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_packet_of_fixed_names_is_told_to_name_them() {
        let fixed = json!({"archive": "a".repeat(WARN_AT), "other": "o".repeat(9_000)});
        for dry_run in [true, false] {
            let world = World::new(fixed.clone()).await;
            let err = world.run(&[], dry_run).await.expect_err("refused");
            let said = format!("{err:#}");
            assert!(
                said.contains("--key: archive (") && said.contains("other ("),
                "{said}"
            );
            assert_eq!(world.metadata().await, fixed);
            assert_eq!((world.files().await.len(), world.events().await), (0, 0));
        }
    }

    /// The door and `boss orient` agree on the family, key by key: what
    /// the reader takes off a packet, the door holds, and nothing else in
    /// the family (CLAUDE.md 9a, across the two crates).
    #[test]
    fn the_door_holds_exactly_the_handoff_keys_orient_reads() {
        for key in [
            "handoff",
            "handoff_20261118",
            "handoff_20261116_1338Z",
            "handoff_20261123T1405Z",
            "handoff_20261122T160647Z",
            "handoff_90b6_FULL_accepted_20261030T2300Z",
            "handoff_notes",
            "handoff_2026",
            "handoffs_20261118",
            "morning_handoff_20261005",
            "coordinator_cycle",
        ] {
            let md = json!({ key: {"text": "owed"} });
            assert_eq!(
                boss_jobs::read_in_place::is_read(key),
                crate::handoff::current_handoff(&md).is_some(),
                "{key}"
            );
        }
        assert_eq!(crate::handoff::KEY, "handoff");
    }
}
