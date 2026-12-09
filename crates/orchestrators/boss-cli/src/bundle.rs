//! `boss bundle` — record a bundle the coordinator approved: one parent
//! item, its members, and each member waiting on the parent (backlog
//! 5dd77f43, David 2026-11-26).
//!
//! WHY. The credentials pilot of 2026-11-26 had its clusters approved in
//! one key on the item that asked for bundling (`pilot_verdicts`) and
//! nowhere else: no member said it was bundled and every member stayed
//! ready work, so the next pull could build any of them alone. This verb
//! is the approval's write. It puts the `bundle` record on the parent,
//! blocks each member on the parent through the block door
//! (`crate::block::block_item`, every guarantee it makes), and stamps
//! `bundled_into` on each member, which outlives the close. The keys are
//! `boss_jobs::item_bundle`'s; nothing here spells them.
//!
//! WHAT IT REFUSES, before any write: a why that is empty or too long;
//! no member, too many, one named twice, or the parent among them; a
//! parent that is not an open backlog item, is itself bundled, waits on
//! a member, or records a different bundle; and a member that is not an
//! open backlog item, is a parent, is bundled elsewhere, waits on
//! something else, or would close a cycle by waiting on the parent (the
//! block door's own judgement, `crate::block::blocker_refusal`, run for
//! each member before the parent's record is written). Every member
//! refusal is named at once, so one run says all that is wrong with a
//! cluster.
//!
//! A RECORD ITS CAR CANNOT BE GATED FOR IS NOT WRITTEN, because no verb
//! resizes or splits one (review 68204a1f finding 1). Two judgements of
//! `boss gate` are made here first, on the gate's own definitions: the
//! car's item cap, less the parent (`item_bundle::MAX_MEMBERS`), and the
//! trust areas of the parent and members
//! (`crate::trust_boundary::bundle_area_refusal`, backlog c6e4d75e). The
//! gate still judges both on the car: a mark can change after approval.
//!
//! RUN IT AGAIN TO FINISH. Each write lands only where its key is absent
//! and each one already made is a no-op on a rerun, so a run stopped part
//! way — a write refused, a door unreachable — says what landed, and the
//! same command takes the rest.
//!
//! WHAT IT DOES NOT DO. It files no parent: file one with `boss job file`,
//! or name the lead member.

use anyhow::{Context, Result, anyhow, bail};
use boss_core::job::Job;
use boss_jobs::item_bundle;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::block::{Wrote, read, write_guarded};
use crate::steps::Wire;

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Record a bundle the coordinator approved: the parent records its members, and each member waits on the parent until the car that answers them all closes it.
    ///
    /// The parent is an open backlog item: one filed for the theme, or
    /// the lead member. Its car names the members on `--park-also-answers`
    /// and the arrival rule closes every one on merge. Run it again to
    /// finish a run that stopped part way: what already landed is kept.
    ///
    /// SINGLE-quote `--why`, or use `--why-file`: inside double quotes a
    /// backticked word is run by the shell (backlog 2376b89e).
    Bundle {
        /// The parent item: the full uuid, or 8+ characters of it.
        parent: String,
        /// A member item, once per member (full uuid or 8+ characters).
        #[arg(long = "member", required = true)]
        members: Vec<String>,
        /// Why the members are one change: same crate, same door, same invariant.
        #[arg(long, conflicts_with = "why_file")]
        why: Option<String>,
        /// Why, from this file. Exclusive with --why.
        #[arg(long)]
        why_file: Option<std::path::PathBuf>,
    },
    /// Suggest bundles from an analyst's evidence and the current ready build steps.
    ///
    /// Each JSON array entry names a full packet UUID in `id`, the
    /// `crate_name`, `door` and `invariant` it shares, and an
    /// `estimated_lines` count. The command prints advisory JSON.
    BundleSuggest {
        /// JSON file with at most 64 candidates and 64 KiB of evidence.
        #[arg(long)]
        evidence_file: std::path::PathBuf,
    },
}

pub async fn dispatch(cmd: Cmd, now: chrono::DateTime<chrono::Utc>) -> Result<()> {
    let wire = Wire::live()?;
    match cmd {
        Cmd::Bundle {
            parent,
            members,
            why,
            why_file,
        } => {
            let why = crate::prose::text_or_file("--why", "--why-file", why, why_file.as_deref())?;
            let out = bundle_items(&wire, &parent, &members, &why, &now.to_rfc3339()).await?;
            println!("{out}");
        }
        Cmd::BundleSuggest { evidence_file } => {
            use tokio::io::AsyncReadExt;

            let file_type = tokio::fs::metadata(&evidence_file).await?.file_type();
            if !file_type.is_file() {
                bail!("bundle evidence must be a regular file");
            }
            let file = tokio::fs::File::open(&evidence_file).await?;
            let mut evidence = Vec::new();
            file.take(MAX_EVIDENCE_BYTES as u64 + 1)
                .read_to_end(&mut evidence)
                .await?;
            let out = suggest_from_evidence(&wire, &evidence).await?;
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
    }
    Ok(())
}

const MAX_EVIDENCE_BYTES: usize = 64 * 1024;
const MAX_CANDIDATES: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalystEvidence {
    id: uuid::Uuid,
    crate_name: String,
    door: String,
    invariant: String,
    estimated_lines: u32,
}

async fn suggest_from_evidence(wire: &Wire, input: &[u8]) -> Result<Value> {
    if input.len() > MAX_EVIDENCE_BYTES {
        bail!("bundle evidence exceeds {MAX_EVIDENCE_BYTES} bytes");
    }
    let evidence: Vec<AnalystEvidence> = serde_json::from_slice(input)
        .context("expected a JSON array of bundle candidate evidence")?;
    if evidence.len() > MAX_CANDIDATES || evidence.iter().any(|entry| entry.id.is_nil()) {
        bail!("bundle evidence must name at most {MAX_CANDIDATES} candidates with non-nil UUIDs");
    }

    let mut items = Vec::with_capacity(evidence.len());
    for entry in &evidence {
        let id = entry.id.to_string();
        let row = read(wire, &id).await?;
        let mut build_steps = row
            .get("steps")
            .and_then(Value::as_array)
            .with_context(|| format!("packet {id} did not provide its steps"))?
            .iter()
            .filter(|step| text(step, "spec_slug") == "build");
        if build_steps
            .next()
            .is_none_or(|step| text(step, "status") != "ready")
            || build_steps.next().is_some()
        {
            bail!("packet {id} must have one ready build step");
        }
        let item: Job = serde_json::from_value(row)
            .with_context(|| format!("packet {id} is unreadable as a job"))?;
        if item.id != boss_core::job::JobId::from_uuid(entry.id) {
            bail!("packet {id} read back as {}", item.id);
        }
        items.push(item);
    }

    let candidates: Vec<_> = items
        .iter()
        .zip(&evidence)
        .map(|(item, entry)| item_bundle::BundleCandidate {
            item,
            affinity: item_bundle::BundleAffinity {
                crate_name: &entry.crate_name,
                door: &entry.door,
                invariant: &entry.invariant,
            },
            estimated_lines: entry.estimated_lines,
        })
        .collect();
    let suggestions = item_bundle::suggest_bundles(&candidates).map_err(|why| anyhow!(why))?;
    Ok(Value::Array(
        suggestions
            .into_iter()
            .map(|suggestion| {
                json!({
                    "members": suggestion.item_ids,
                    "area": suggestion.area,
                    "trust_area": suggestion.trust_area,
                    "affinity": {
                        "crate_name": suggestion.affinity.crate_name,
                        "door": suggestion.affinity.door,
                        "invariant": suggestion.affinity.invariant
                    },
                    "estimated_lines": suggestion.estimated_lines
                })
            })
            .collect(),
    ))
}

/// Record the bundle, refusing what must not be recorded, and read every
/// write back.
pub(crate) async fn bundle_items(
    wire: &Wire,
    parent: &str,
    members: &[String],
    why: &str,
    at: &str,
) -> Result<String> {
    let why = item_bundle::checked_why(why).map_err(|e| anyhow!("boss bundle: refused — {e}"))?;
    let by = wire
        .caller_id()
        .context("nothing names the actor running this verb: set BOSS_ACTOR (a bundle records who approved it)")?
        .to_string();
    // Bounded before any read: a list past the bound is refused without
    // reading a row of it.
    if let Some(why) = item_bundle::size_refusal(members.len()) {
        bail!("boss bundle: refused — {why}");
    }

    let parent_row = read(wire, parent).await?;
    let parent_id = id_of(&parent_row)?;
    let mut rows = Vec::with_capacity(members.len());
    for m in members {
        let row = read(wire, m).await?;
        rows.push((id_of(&row)?, row));
    }
    let member_ids: Vec<String> = rows.iter().map(|(id, _)| id.clone()).collect();
    item_bundle::checked_members(&parent_id, &member_ids)
        .map_err(|e| anyhow!("boss bundle: refused — {e}"))?;
    if let Some(refusal) = parent_refusal(&parent_row, &member_ids) {
        bail!("boss bundle: refused — {refusal}");
    }
    // Each member is judged twice before any write: by the bundle's own
    // rules, then by the block door's judgement of a wait on the parent
    // (done, or a cycle through any packet the parent waits on). Judged
    // only inside `block_item`, a cycle through another packet surfaced
    // after the parent's record had landed, and the rerun stopped on the
    // same cycle for ever (review f9f99f13 B2).
    let target = short(&parent_id);
    let mut refused: Vec<String> = Vec::new();
    for (id, row) in &rows {
        let why = match item_bundle::member_refusal(
            &parent_id,
            text(row, "status"),
            text(row, "kind"),
            &metadata(row),
        ) {
            Some(why) => Some(why),
            None => crate::block::blocker_refusal(wire, id, &parent_row, None, &target)
                .await?
                .map(|why| format!("cannot wait on {target}: {why}")),
        };
        if let Some(why) = why {
            refused.push(format!("{} {why}", short(id)));
        }
    }
    if !refused.is_empty() {
        bail!(
            "boss bundle: refused — nothing written; {} of {} member(s) cannot join {}:\n  {}",
            refused.len(),
            rows.len(),
            short(&parent_id),
            refused.join("\n  ")
        );
    }

    // The car this bundle hands off, judged by the gate's own rule.
    let items: Vec<(&'static str, &str)> = std::iter::once(("--park-backlog-item", &parent_id))
        .chain(member_ids.iter().map(|m| ("--park-also-answers", m)))
        .map(|(flag, id)| (flag, id.as_str()))
        .collect();
    let marks: Vec<_> = items
        .iter()
        .zip(std::iter::once(&parent_row).chain(rows.iter().map(|(_, row)| row)))
        .filter_map(|((flag, _), row)| crate::gate::trust_mark(flag, row))
        .collect();
    if let Some(why) = crate::trust_boundary::bundle_area_refusal(&items, &marks) {
        bail!(
            "boss bundle: refused — nothing written by this run; the gate would not take this bundle's \
             car:\n  {why}"
        );
    }

    // Every write from here is named in `landed`, so a failure part way
    // says what it left and the same command takes the rest.
    let mut landed: Vec<String> = Vec::new();
    let mut wrote = 0usize;
    let stopped = |landed: &[String], what: String| {
        anyhow!(
            "boss bundle: stopped part way — {what}\n  landed before it: {}\n  run the same \
             command again: what landed is kept, and it takes the rest",
            if landed.is_empty() {
                "nothing".to_string()
            } else {
                landed.join("; ")
            }
        )
    };

    if metadata(&parent_row).get(item_bundle::BUNDLE).is_none() {
        let record = item_bundle::record(&member_ids, why, &by, at);
        let command = item_bundle::first_write(item_bundle::BUNDLE, record, uuid::Uuid::new_v4());
        let (now, ours) = match write_guarded(wire, &parent_id, &command).await? {
            Wrote::Landed(row) => (row, true),
            // Another writer recorded a bundle first: it stands only if
            // it is this one.
            Wrote::Moved(_) => (read(wire, &parent_id).await?, false),
        };
        if let Some(refusal) = parent_refusal(&now, &member_ids) {
            bail!("boss bundle: refused — {refusal}; nothing written");
        }
        if item_bundle::members(&metadata(&now)).is_none() {
            bail!(
                "boss bundle: the conditional door answered, but {} reads back with no bundle \
                 record — nothing else written; read the packet before retrying",
                short(&parent_id)
            );
        }
        if ours {
            wrote += 1;
            landed.push(format!("the bundle record on {}", short(&parent_id)));
        }
    }

    let block_why = item_bundle::block_why(&parent_id, why);
    for (id, row) in &rows {
        let md = metadata(row);
        // A member that waits at all waits on this parent as a whole
        // packet: `member_refusal` refused every other wait above.
        if boss_jobs::block::waits_on(&md).is_none() {
            crate::block::block_item(wire, id, &parent_id, &block_why, at)
                .await
                .map_err(|e| stopped(&landed, format!("blocking {}: {e:#}", short(id))))?;
            wrote += 1;
            landed.push(format!("{} waits on {}", short(id), short(&parent_id)));
        }
        if item_bundle::bundled_into(&md).is_none() {
            let command = item_bundle::first_write(
                item_bundle::BUNDLED_INTO,
                Value::String(parent_id.clone()),
                uuid::Uuid::new_v4(),
            );
            let now = match write_guarded(wire, id, &command)
                .await
                .map_err(|e| stopped(&landed, format!("stamping {}: {e:#}", short(id))))?
            {
                Wrote::Landed(row) => row,
                Wrote::Moved(_) => read(wire, id)
                    .await
                    .map_err(|e| stopped(&landed, format!("reading {} back: {e:#}", short(id))))?,
            };
            let into = item_bundle::bundled_into(&metadata(&now)).map(str::to_string);
            if into.as_deref() != Some(parent_id.as_str()) {
                return Err(stopped(
                    &landed,
                    format!(
                        "{} reads back bundled into {:?}, not {}",
                        short(id),
                        into,
                        short(&parent_id)
                    ),
                ));
            }
            wrote += 1;
            landed.push(format!("{} bundled into {}", short(id), short(&parent_id)));
        }
    }

    let also: Vec<String> = member_ids
        .iter()
        .map(|m| format!("--park-also-answers {m}"))
        .collect();
    Ok(format!(
        "boss bundle: {} \"{}\" carries {} member(s) — approved by {by}; {}\n  \
         every member waits on {} until it closes; urgent-first and the station pull pass over \
         it\n  \
         its car: boss gate <branch> --park-backlog-item {parent_id} {}",
        short(&parent_id),
        crate::envelope::job_title(&parent_row).unwrap_or("?"),
        member_ids.len(),
        if wrote == 0 {
            "nothing new written".to_string()
        } else {
            format!("{wrote} write(s): {}", landed.join("; "))
        },
        short(&parent_id),
        also.join(" ")
    ))
}

/// The parent's refusal, judged on the row as read.
fn parent_refusal(row: &Value, members: &[String]) -> Option<String> {
    item_bundle::parent_refusal(
        text(row, "status"),
        text(row, "kind"),
        &metadata(row),
        members,
    )
}

fn id_of(row: &Value) -> Result<String> {
    crate::envelope::job_id(row)
        .map(str::to_string)
        .context("a packet read back with no id")
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn metadata(v: &Value) -> Value {
    v.get("metadata")
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()))
}

fn short(id: &str) -> String {
    crate::train::id8(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
    use boss_jobs::JobsRepository;
    use boss_jobs::block;
    use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};

    const PARENT: &str = "9be5e1b3-00bd-47eb-88c9-d255dfa21064";
    const A: &str = "ee7ef18b-92a5-40de-b0f9-75b75937992a";
    const B: &str = "f82a6534-de44-4394-9ef8-0ba80fd59e7d";
    const OTHER: &str = "37ac46f4-0760-4011-9379-0737b4000beb";
    const AT: &str = "2026-11-28T07:30:00+00:00";

    fn id(s: &str) -> JobId {
        JobId::from_uuid(uuid::Uuid::parse_str(s).unwrap())
    }

    fn job(s: &str, metadata: Value) -> Job {
        Job {
            id: id(s),
            kind: "backlog-item".into(),
            workflow_version: 1,
            subject: Subject::new("custom", "/it/backlog"),
            title: format!("item {}", &s[..8]),
            owner_id: "emp-1".into(),
            status: JobStatus::Open,
            priority: Priority::Urgent,
            opened_on: chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap(),
            opened_at: None,
            due_on: None,
            closed_on: None,
            metadata,
            tags: vec![],
            partition: boss_core::partition::Partition::Real,
        }
    }

    /// PARENT, A, B and OTHER, open backlog items, served by the real
    /// jobs router on an in-memory store; `b_md` is B's metadata.
    async fn serve(b_md: Value) -> (Wire, Arc<boss_jobs::InMemoryJobs>) {
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        for (s, md) in [
            (PARENT, json!({})),
            (A, json!({})),
            (B, b_md),
            (OTHER, json!({})),
        ] {
            jobs.create_job(&job(s, md)).await.unwrap();
        }
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let publisher = boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs");
        let policy: Arc<dyn PolicyClient> = Arc::new(
            FakePolicyClient::builder()
                .allow(
                    "platform-admin",
                    Action::Update,
                    Resource::job(),
                    Scope::All,
                )
                .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
                .build(),
        );
        let app = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus,
            publisher,
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let caller = Some(crate::identity::Caller {
            id: "claude-b@algedonic.dev".into(),
            source: crate::identity::Source::Env,
        });
        (Wire::at(format!("http://{addr}"), caller).unwrap(), jobs)
    }

    async fn md(jobs: &boss_jobs::InMemoryJobs, s: &str) -> Value {
        jobs.get_job(&id(s)).await.unwrap().unwrap().metadata
    }

    fn evidence(ids: &[&str]) -> Vec<u8> {
        serde_json::to_vec(
            &ids.iter()
                .map(|id| {
                    json!({
                        "id": id,
                        "crate_name": "boss-jobs",
                        "door": "job read",
                        "invariant": "bounded browse",
                        "estimated_lines": 12
                    })
                })
                .collect::<Vec<_>>(),
        )
        .unwrap()
    }

    async fn ready(jobs: &boss_jobs::InMemoryJobs, packet: &str) {
        use boss_core::job::{Step, StepStatus};
        let mut job = jobs.get_job(&id(packet)).await.unwrap().unwrap();
        job.metadata["area"] = json!("jobs");
        jobs.update_job(&job).await.unwrap();
        let mut step = Step::new(job.id, "task", "Build the change", 0);
        step.spec_slug = Some("build".into());
        step.status = StepStatus::Ready;
        jobs.add_step(&step).await.unwrap();
    }

    #[tokio::test]
    async fn bundle_suggest_reads_ready_packets_in_evidence_order_without_writes() {
        let (wire, jobs) = serve(json!({})).await;
        ready(&jobs, A).await;
        ready(&jobs, B).await;
        let suggestions = suggest_from_evidence(&wire, &evidence(&[B, A]))
            .await
            .unwrap();
        assert_eq!(
            suggestions,
            json!([{
                "members": [B, A],
                "area": "jobs",
                "trust_area": null,
                "affinity": {
                    "crate_name": "boss-jobs",
                    "door": "job read",
                    "invariant": "bounded browse"
                },
                "estimated_lines": 24
            }])
        );
        assert_eq!(md(&jobs, A).await, json!({"area": "jobs"}));
        assert_eq!(md(&jobs, B).await, json!({"area": "jobs"}));
    }

    #[tokio::test]
    async fn bundle_suggest_refuses_stale_or_duplicate_candidates() {
        let (wire, jobs) = serve(json!({})).await;
        ready(&jobs, A).await;
        let stale = suggest_from_evidence(&wire, &evidence(&[A, B]))
            .await
            .unwrap_err();
        assert!(stale.to_string().contains("ready build step"), "{stale}");
        let duplicate = suggest_from_evidence(&wire, &evidence(&[A, A]))
            .await
            .unwrap_err();
        assert!(duplicate.to_string().contains("named twice"), "{duplicate}");
    }

    /// The item the station pull would hand out of `ids`, each read off
    /// the store with one ready step at the station.
    async fn pulled(jobs: &boss_jobs::InMemoryJobs, ids: &[&str]) -> Option<String> {
        use boss_core::job::{Step, StepStatus};
        let now = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
        let mut station = boss_jobs::StationSpec::draft(
            "build",
            "Build",
            boss_jobs::StationKind::Group,
            boss_jobs::station_queue::StationPredicate {
                tags_any: vec!["station:build".into()],
                ..Default::default()
            },
            now,
        );
        station.status = boss_jobs::registry::WorkflowStatus::Active;
        station.version = 1;
        station.id = Some(OTHER.to_string());
        let mut packets = Vec::new();
        for s in ids {
            let job = jobs.get_job(&id(s)).await.unwrap().unwrap();
            let mut step = Step::new(job.id, "task", "Build the change", 0);
            step.spec_slug = Some("build".into());
            step.status = StepStatus::Ready;
            step.metadata[boss_jobs::station_tree::AT_KEY] = json!(station.id);
            packets.push((job, vec![step]));
        }
        boss_jobs::station_claim::head(
            &station,
            &boss_jobs::port::JobScope::All,
            &Default::default(),
            &packets,
            now,
        )
        .expect("a bundled member is not an unreadable queue")
        .map(|(job, _)| job.id.to_string())
    }

    /// The park intent of the car the verb's handoff line names.
    fn handed_off(out: &str) -> crate::gate::ParkIntent {
        let words: Vec<&str> = out.split_whitespace().collect();
        let after = |flag: &str| {
            words
                .windows(2)
                .filter(|w| w[0] == flag)
                .map(|w| w[1].to_string())
                .collect::<Vec<_>>()
        };
        crate::gate::ParkIntent {
            backlog_item: after("--park-backlog-item").pop(),
            also_answers: after("--park-also-answers"),
            ..Default::default()
        }
    }

    /// EVERY BUNDLE THIS DOOR RECORDS CAN BE GATED (review 68204a1f
    /// finding 1): the gate's own judgement of the handoff passes at the
    /// largest bundle, and one member more is refused before the parent
    /// is written, because no verb resizes a record.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_largest_bundle_is_one_car_the_gate_accepts() {
        let (wire, jobs) = serve(json!({})).await;
        let six: Vec<String> = (1..=boss_jobs::car::BUNDLE_MAX_ITEMS)
            .map(|i| format!("{i:08x}-0000-4000-8000-000000000000"))
            .collect();
        for s in &six {
            jobs.create_job(&job(s, json!({}))).await.unwrap();
        }
        let err = bundle_items(&wire, PARENT, &six, "w", AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("6 members"), "{err}");
        assert_eq!(md(&jobs, PARENT).await, json!({}), "nothing written");
        assert_eq!(md(&jobs, &six[0]).await, json!({}));

        let five = &six[..six.len() - 1];
        let out = bundle_items(&wire, PARENT, five, "w", AT).await.unwrap();
        let park = handed_off(&out);
        assert_eq!(park.backlog_item.as_deref(), Some(PARENT), "{out}");
        assert_eq!(park.also_answers, five, "{out}");
        park.require_item_answer()
            .expect("the gate takes the car this bundle hands off");
    }

    /// NOR IS A BUNDLE RECORDED WHOSE CAR MIXES TRUST AREAS: the gate's
    /// own judgement (backlog c6e4d75e), run before the first write. One
    /// area shared by the parent and every member is admitted.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bundle_that_mixes_trust_areas_is_refused_before_any_write() {
        let mark = |area: &str| json!({ "trust_boundary": { "area": area, "reason": "r" } });
        let (wire, jobs) = serve(mark("credentials")).await;
        let err = bundle_items(&wire, PARENT, &members(&[A, B]), "w", AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("nothing written"), "{err}");
        assert!(err.contains("not in one trust area"), "{err}");
        assert_eq!(md(&jobs, PARENT).await, json!({}));
        assert_eq!(md(&jobs, A).await, json!({}));
        assert_eq!(md(&jobs, B).await, mark("credentials"));

        let (wire, jobs) = serve(mark("credentials")).await;
        let mut parent = job(PARENT, json!({}));
        parent.metadata = mark("credentials");
        jobs.update_job(&parent).await.unwrap();
        bundle_items(&wire, PARENT, &members(&[B]), "w", AT)
            .await
            .expect("one area throughout is one car");
    }

    fn members(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// The coordinator's rules name this door, and name it in the
    /// spelling the parser takes: the seat that approves reads the verb
    /// there, so a rename here must move that line too (CLAUDE.md 9a).
    #[test]
    fn the_coordinator_rules_name_this_verb_as_it_parses() {
        use clap::Parser;
        let doc = std::fs::read_to_string(
            boss_testing::repo_root().join("infra/platform/documents/coordinator-rules.md"),
        )
        .unwrap();
        let flat = doc.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("`boss bundle <parent> --member <id> ... --why-file <file>`"),
            "the coordinator's rules must name the approval's door"
        );
        // The bound the seat plans by is the verb's own.
        assert!(
            flat.contains(&format!("at most {} members", item_bundle::MAX_MEMBERS)),
            "the coordinator's rules must state the verb's member bound"
        );
        let argv = [
            "boss",
            "bundle",
            "9be5e1b3",
            "--member",
            "ee7ef18b",
            "--member",
            "f82a6534",
            "--why-file",
            "why.txt",
        ];
        assert!(crate::Cli::try_parse_from(argv).is_ok());
        let no_member = ["boss", "bundle", "9be5e1b3", "--why", "w"];
        assert!(
            crate::Cli::try_parse_from(no_member).is_err(),
            "a bundle names at least one member"
        );
    }

    /// THE FINISH LINE'S RECORD (backlog 5dd77f43): the approval puts the
    /// bundle on the parent, blocks every member on the parent as a whole
    /// packet, so no pull hands it out alone until the parent's car
    /// closes it, and stamps `bundled_into`, all by prefix and read back.
    /// A second run writes nothing and says so.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bundle_records_its_members_and_blocks_each_on_the_parent() {
        let (wire, jobs) = serve(json!({})).await;
        for m in [A, B] {
            assert_eq!(
                pulled(&jobs, &[m]).await.as_deref(),
                Some(m),
                "the control: an unbundled item is handed out"
            );
        }
        let out = bundle_items(
            &wire,
            "9be5e1b3",
            &members(&["ee7ef18b", B]),
            "one handler, one invariant",
            AT,
        )
        .await
        .unwrap();
        assert!(out.contains("2 member(s)"), "{out}");
        assert!(out.contains("--park-also-answers"), "{out}");
        // What the verb says of the pull is what the pull does, judged on
        // the rows as this run left them by the selector behind `boss
        // dispatch --next` (reviews f9f99f13 B1 and 68204a1f finding 2).
        assert!(
            out.contains("urgent-first and the station pull pass over it"),
            "{out}"
        );
        for m in [A, B] {
            assert_eq!(pulled(&jobs, &[m]).await, None, "{m} is not handed out");
        }
        assert_eq!(
            pulled(&jobs, &[A, B, OTHER]).await.as_deref(),
            Some(OTHER),
            "the pull takes the item that is not in the bundle"
        );

        let parent = md(&jobs, PARENT).await;
        assert_eq!(item_bundle::members(&parent), Some(vec![A, B]));
        assert_eq!(parent["bundle"]["why"], "one handler, one invariant");
        assert_eq!(parent["bundle"]["approved_by"], "claude-b@algedonic.dev");
        assert_eq!(parent["bundle"]["at"], AT);
        for m in [A, B] {
            let md = md(&jobs, m).await;
            assert_eq!(item_bundle::bundled_into(&md), Some(PARENT), "{m}");
            assert_eq!(block::waits_on(&md), Some(PARENT), "{m}");
            assert_eq!(block::waits_on_step(&md), None, "{m}: a whole-packet wait");
            let why = md[block::WAITING_ON_WHY].as_str().unwrap();
            assert!(why.starts_with("bundled into 9be5e1b3"), "{why}");
        }
        assert_eq!(
            md(&jobs, OTHER).await,
            json!({}),
            "a non-member is untouched"
        );

        let before = [
            md(&jobs, PARENT).await,
            md(&jobs, A).await,
            md(&jobs, B).await,
        ];
        let again = bundle_items(&wire, PARENT, &members(&[A, B]), "another why", AT)
            .await
            .unwrap();
        assert!(again.contains("nothing new written"), "{again}");
        let after = [
            md(&jobs, PARENT).await,
            md(&jobs, A).await,
            md(&jobs, B).await,
        ];
        assert_eq!(before, after, "a rerun writes nothing");
    }

    /// A run that stopped part way is finished by the same command: a
    /// member blocked on the parent but never stamped gets its stamp, and
    /// the record already on the parent stays as it was.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rerun_finishes_what_an_earlier_run_left() {
        let half = block::block_patch(PARENT, None, "bundled into 9be5e1b3", "x", AT);
        let (wire, jobs) = serve(half).await;
        let out = bundle_items(&wire, PARENT, &members(&[A, B]), "w", AT)
            .await
            .unwrap();
        assert!(out.contains("2 member(s)"), "{out}");
        let b = md(&jobs, B).await;
        assert_eq!(item_bundle::bundled_into(&b), Some(PARENT));
        assert_eq!(block::waits_on(&b), Some(PARENT));
    }

    /// EVERY REFUSAL BEFORE ANY WRITE: a member waiting on something else
    /// and a member bundled elsewhere are both named in one refusal, and
    /// neither the parent nor the admissible member is touched.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_member_is_named_and_nothing_is_written() {
        let b_md = block::block_patch(OTHER, Some("merged"), "after the car", "x", AT);
        let (wire, jobs) = serve(b_md.clone()).await;
        let mut other = job(OTHER, json!({}));
        other.metadata = json!({ item_bundle::BUNDLED_INTO: A });
        jobs.update_job(&other).await.unwrap();
        let err = bundle_items(&wire, PARENT, &members(&[A, B, OTHER]), "w", AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("f82a6534 already waits on 37ac46f4:merged"),
            "{err}"
        );
        assert!(
            err.contains("37ac46f4 is already bundled into ee7ef18b"),
            "{err}"
        );
        assert_eq!(md(&jobs, PARENT).await, json!({}));
        assert_eq!(md(&jobs, A).await, json!({}));
        assert_eq!(md(&jobs, B).await, b_md);
    }

    /// A MEMBER THE PILOT STAMPED BY HAND IS REFUSED BEFORE ANY WRITE. The
    /// credentials pilot of 2026-11-26 wrote `bundled_into` as an object
    /// naming its bundle by title (copied from item 737b72f8 on
    /// 2026-12-04). Read as no bundle at all, it let this verb write the
    /// parent's record and block the member, then its own first write of
    /// `bundled_into` refused against the stamp, and every rerun stopped
    /// at the same place: a parent naming a member that never named it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hand_stamped_member_is_refused_before_any_write() {
        let stamp = json!({
            item_bundle::BUNDLED_INTO: {
                "builder": "agent-codex",
                "bundle": "boss-gcp root-door deposits: audit and receivers",
                "by": "agent-claude-b",
                "position": 1,
                "why": "David 2026-11-26 bundling pilot (5dd77f43 pilot_verdicts)"
            }
        });
        let (wire, jobs) = serve(stamp.clone()).await;
        let err = bundle_items(&wire, PARENT, &members(&[A, B]), "w", AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("nothing written"), "{err}");
        assert!(
            err.contains("f82a6534 already records a bundle, \"boss-gcp root-door deposits"),
            "{err}"
        );
        assert!(!err.contains("stopped part way"), "{err}");
        assert_eq!(md(&jobs, PARENT).await, json!({}), "no parent record");
        assert_eq!(
            md(&jobs, A).await,
            json!({}),
            "the free member is untouched"
        );
        assert_eq!(md(&jobs, B).await, stamp, "the stamped member is untouched");
    }

    /// A CYCLE THROUGH ANOTHER PACKET IS JUDGED BEFORE ANY WRITE (review
    /// f9f99f13 B2): the parent waits on OTHER and OTHER waits on member
    /// A, so A waiting on the parent closes a loop nothing wakes. Judged
    /// only inside the block door, after the parent's record had landed,
    /// it left a bundle the rerun could never finish; the block door's
    /// own judgement now runs for every member first, and nothing is
    /// written.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cycle_through_another_packet_is_refused_before_any_write() {
        let (wire, jobs) = serve(json!({})).await;
        let p_md = block::block_patch(OTHER, None, "after OTHER", "x", AT);
        let mut parent = job(PARENT, json!({}));
        parent.metadata = p_md.clone();
        jobs.update_job(&parent).await.unwrap();
        let mut other = job(OTHER, json!({}));
        other.metadata = block::block_patch(A, None, "after A", "x", AT);
        jobs.update_job(&other).await.unwrap();

        let err = bundle_items(&wire, PARENT, &members(&[A]), "w", AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("a cycle: ee7ef18b → 9be5e1b3 → 37ac46f4 → ee7ef18b"),
            "{err}"
        );
        assert!(err.contains("nothing written"), "{err}");
        assert!(!err.contains("stopped part way"), "{err}");
        assert_eq!(
            md(&jobs, PARENT).await,
            p_md,
            "the parent records no bundle"
        );
        assert_eq!(md(&jobs, A).await, json!({}), "the member is untouched");
    }

    /// A parent that records ANOTHER bundle is refused, and so is a
    /// parent named among its own members.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_parent_holding_another_bundle_or_among_its_members_is_refused() {
        let (wire, jobs) = serve(json!({})).await;
        let mut parent = job(PARENT, json!({}));
        parent.metadata = json!({
            item_bundle::BUNDLE: item_bundle::record(&members(&[OTHER]), "w", "x", AT)
        });
        jobs.update_job(&parent).await.unwrap();
        let err = bundle_items(&wire, PARENT, &members(&[A, B]), "w", AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("already records a bundle of 1"), "{err}");
        assert_eq!(md(&jobs, A).await, json!({}));

        let own = bundle_items(&wire, A, &members(&["9be5e1b3", A]), "w", AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(own.contains("not its own member"), "{own}");
    }
}
