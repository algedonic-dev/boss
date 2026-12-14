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
//! THE BUNDLE RANKS AS ITS MOST PRESSING MEMBER, AND IS PULLED FIRST AT
//! ITS RANK (slice 1, David 2026-12-05). Its members leave every queue,
//! so after the record and before the first member is blocked, the parent
//! is raised to its most pressing member's priority through the priority
//! door (`PUT /api/jobs/{id}/priority`, guarded on the priority this run
//! read, recorded with its reason, never lowering). The station queue
//! serves a packet that carries a `bundle` record ahead of fresh work of
//! its rank (`boss_jobs::station_queue::is_bundle`). Bundles approved
//! before this slice take their raise from a rerun of this command.
//!
//! THE LANE WAITS FOR THE WHOLE APPROVAL (review a370f0ae finding 2). The
//! record lands with a `bundle_pending` marker in the same conditional
//! write, and the approval's last write clears it once the raise and every
//! member's wait and stamp have read back; until then the station queue
//! serves the parent as fresh work. A stop part way names what landed (an
//! acknowledged raise as acknowledged, apart from its read-back) and what
//! is still to do (finding 3).
//!
//! A MEMBER RAISED LATER IS THE PRIORITY DOOR'S TO CARRY (review
//! 36572ee6). Once a member waits on the parent and names it in
//! `bundled_into`, the door raises the parent in the same write as any
//! raise of that member, never lowering it (backlog 227e8b8a), for every
//! writer, during the approval and after it. This verb owes only what the
//! door cannot carry: a member more pressing before it joined. So once
//! every member has joined, the parent and members are read once more and
//! the raise judged on those rows (review dc409029 finding 2); and the
//! last write expects the parent's priority record as that judgement read
//! it, so a parent moved in between leaves the approval pending, never
//! complete at a rank it did not judge.
//!
//! RUN IT AGAIN TO FINISH. Each write lands only where its key is absent
//! and each one already made is a no-op on a rerun, so a run stopped part
//! way — a write refused, a door unreachable — says what landed, and the
//! same command takes the rest.
//!
//! THE PROTOCOL'S RULES APPROVE WHAT THEY CAN (slice 4, David
//! 2026-12-05: at most `BUNDLE_MAX_ITEMS` with the parent, one trust area,
//! one area; the coordinator sees only the clusters the rules refuse, and
//! trust-area clusters). With `--by-rule` the approval is the rules', not
//! the seat's: it is made only when the parent and every member record one
//! area and none carries a trust mark (`item_bundle::rule_judgement`),
//! judged before any write and again on every rerun, and the record names
//! the area judged (`item_bundle::BY_RULE`). Any other cluster is refused,
//! nothing written by that run, as the coordinator's.
//!
//! WHAT IT DOES NOT DO. It files no parent: file one with `boss job file`,
//! or name the lead member. Nothing runs `--by-rule` on its own yet: the
//! analyst that runs the cluster pass per area inside Admission's
//! `marshal-a-car` frame waits on a protocol routing items there.

use anyhow::{Context, Result, anyhow, bail};
use boss_core::job::{Job, Priority};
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
        /// The protocol's rules approve it, not the seat: the parent and
        /// every member record one area and none carries a trust mark.
        /// Any other cluster is refused, nothing written, as the
        /// coordinator's to approve or split.
        #[arg(long)]
        by_rule: bool,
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
            by_rule,
        } => {
            let why = crate::prose::text_or_file("--why", "--why-file", why, why_file.as_deref())?;
            let approver = if by_rule {
                Approver::Rules
            } else {
                Approver::Seat
            };
            let out = approve(&wire, &parent, &members, &why, &now.to_rfc3339(), approver).await?;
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

/// Who approves a bundle (backlog 5dd77f43 slice 4, David 2026-12-05).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Approver {
    /// The coordinator's seat: every cluster the gate could take a car for.
    Seat,
    /// The protocol's rules: only a cluster in one area, none of it marked.
    Rules,
}

/// Record the bundle `approver` approves, refusing what must not be
/// recorded, and read every write back.
pub(crate) async fn approve(
    wire: &Wire,
    parent: &str,
    members: &[String],
    why: &str,
    at: &str,
    approver: Approver,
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
    // THE PROTOCOL'S RULES (backlog 5dd77f43 slice 4, David 2026-12-05):
    // one area, none of it marked, judged on the rows as read and before
    // any write, on a rerun too, so a cluster the rules approved once and
    // that has since moved is not finished in their name. What they refuse
    // is the seat's: the same command without --by-rule.
    let by_rule = match approver {
        Approver::Seat => None,
        Approver::Rules => {
            let mds: Vec<(&str, Value)> = std::iter::once((parent_id.as_str(), &parent_row))
                .chain(rows.iter().map(|(id, row)| (id.as_str(), row)))
                .map(|(id, row)| (id, metadata(row)))
                .collect();
            let items: Vec<(&str, &Value)> = mds.iter().map(|(id, md)| (*id, md)).collect();
            match item_bundle::rule_judgement(&items) {
                Ok(area) => Some(area.to_string()),
                Err(why) => {
                    let held = metadata(&parent_row);
                    let earlier = if item_bundle::members(&held).is_none() {
                        String::new()
                    } else if held.get(item_bundle::BUNDLE_PENDING).is_some() {
                        format!(
                            "\n  {} already records this bundle, still pending: served as fresh \
                             work until an approval finishes it",
                            short(&parent_id)
                        )
                    } else {
                        format!(
                            "\n  {} already records this bundle, complete: it stands as written",
                            short(&parent_id)
                        )
                    };
                    bail!(
                        "boss bundle: refused — nothing written by this run; the protocol's rules \
                         do not approve this cluster, so it is the coordinator's to approve or \
                         split (the same command without --by-rule):\n  {}{earlier}",
                        why.join("\n  ")
                    );
                }
            }
        }
    };
    // Every priority is judged readable before any write: one that does not
    // read as one of the four is refused, never guessed. What it plans is
    // only named as still to do; each raise is judged on the rows as they
    // read when it is made (`raise_parent`).
    let planned = owed_raise(&parent_id, &parent_row, &rows)
        .map_err(|e| anyhow!("boss bundle: refused — nothing written; {e:#}"))?;

    // Every write from here is named: what LANDED and what is STILL TO DO,
    // so a stop part way says both and the same command takes the rest
    // (review a370f0ae finding 3: a stop that named neither left the
    // operator to re-derive which member writes were owed).
    let p8 = short(&parent_id);
    let mut run = Progress::default();

    // THE RECORD AND ITS PENDING MARKER LAND AS ONE WRITE (review a370f0ae
    // finding 2). The record alone used to give a ready parent the bundle
    // lane, so a run stopped after it let the parent jump fresh work while
    // its members were still ready on their own and its priority could
    // still be stale. The marker keeps it fresh work until the approval's
    // last write clears it, below.
    let mut parent_now = parent_row.clone();
    if metadata(&parent_row).get(item_bundle::BUNDLE).is_none() {
        let mut record = item_bundle::record(&member_ids, why, &by, at);
        if let Some(area) = &by_rule {
            record[item_bundle::BY_RULE] = json!({ "area": area });
        }
        let command = item_bundle::pending_record_write(
            record,
            item_bundle::pending(&by, at),
            uuid::Uuid::new_v4(),
        );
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
                "boss bundle: the conditional door answered, but {p8} reads back with no bundle \
                 record — nothing else written; read the packet before retrying"
            );
        }
        if ours {
            run.land(format!("the bundle record on {p8}, pending"));
        }
        parent_now = now;
    }
    // Who approved it, as the record says: a rerun finishes the record
    // an earlier run wrote, whoever runs it now.
    let parent_md = metadata(&parent_now);
    let record = &parent_md[item_bundle::BUNDLE];
    let approval = match record[item_bundle::BY_RULE]["area"].as_str() {
        Some(area) => format!(
            "approved by the protocol's rules in area \"{area}\", run by {}",
            text(record, "approved_by")
        ),
        None => format!("approved by {}", text(record, "approved_by")),
    };
    // The marker this approval finishes: its own, or one an earlier run
    // left. A record with none (complete, or approved before the marker
    // existed) owes no completion, and keeps the lane it has.
    let marker = metadata(&parent_now)
        .get(item_bundle::BUNDLE_PENDING)
        .cloned();

    let waits = |id: &str| format!("{} waits on {p8}", short(id));
    let stamped = |id: &str| format!("{} bundled into {p8}", short(id));
    let completes = format!("the approval of {p8} completes");
    if let Some((_, to, _)) = &planned {
        run.todo.push(raised_to(&p8, *to));
    }
    for (id, row) in &rows {
        let md = metadata(row);
        if boss_jobs::block::waits_on(&md).is_none() {
            run.todo.push(waits(id));
        }
        if item_bundle::bundled_into(&md).is_none() {
            run.todo.push(stamped(id));
        }
    }
    if marker.is_some() {
        run.todo.push(completes.clone());
    }

    // A BUNDLE RANKS AS ITS MOST PRESSING MEMBER (backlog 5dd77f43, slice
    // 1). From here each member waits on the parent, out of every queue,
    // so an urgent member behind a standard parent would lose its urgency.
    // Raised BEFORE any member waits, so a run stopped at a member never
    // leaves one waiting behind a parent less pressing than it read.
    raise_parent(wire, &parent_id, parent_now, &rows, &mut run).await?;

    let block_why = item_bundle::block_why(&parent_id, why);
    for (id, row) in &rows {
        let md = metadata(row);
        // A member that waits at all waits on this parent as a whole
        // packet: `member_refusal` refused every other wait above.
        if boss_jobs::block::waits_on(&md).is_none() {
            crate::block::block_item(wire, id, &parent_id, &block_why, at)
                .await
                .map_err(|e| run.stop(format!("blocking {}: {e:#}", short(id))))?;
            run.land(waits(id));
        }
        if item_bundle::bundled_into(&md).is_none() {
            let command = item_bundle::first_write(
                item_bundle::BUNDLED_INTO,
                Value::String(parent_id.clone()),
                uuid::Uuid::new_v4(),
            );
            let now = match write_guarded(wire, id, &command)
                .await
                .map_err(|e| run.stop(format!("stamping {}: {e:#}", short(id))))?
            {
                Wrote::Landed(row) => row,
                Wrote::Moved(_) => read(wire, id)
                    .await
                    .map_err(|e| run.stop(format!("reading {} back: {e:#}", short(id))))?,
            };
            let into = item_bundle::bundled_into(&metadata(&now)).map(str::to_string);
            if into.as_deref() != Some(parent_id.as_str()) {
                return Err(run.stop(format!(
                    "{} reads back bundled into {:?}, not {p8}",
                    short(id),
                    into
                )));
            }
            run.land(stamped(id));
        }
    }

    // JUDGED AGAIN ONCE EVERY MEMBER HAS JOINED (review dc409029 finding
    // 2). From here every member waits on the parent and names it in
    // `bundled_into`, so the priority door raises the parent in the same
    // write as any member raised from now on, never lowering it (backlog
    // 227e8b8a): that rule is the door's, for every writer, during this
    // approval and after it. What the door could not carry is a member
    // raised BEFORE it joined, so the members and the parent are read once
    // more, now, and the raise is judged on those rows.
    let mut joined = Vec::with_capacity(rows.len());
    for (id, _) in &rows {
        let row = read(wire, id).await.map_err(|e| {
            run.stop(format!(
                "reading {} once every member joined: {e:#}",
                short(id)
            ))
        })?;
        joined.push((id.clone(), row));
    }
    let parent_joined = read(wire, &parent_id)
        .await
        .map_err(|e| run.stop(format!("reading {p8} once every member joined: {e:#}")))?;
    let judged = raise_parent(wire, &parent_id, parent_joined, &joined, &mut run).await?;

    // THE APPROVAL'S LAST WRITE: every member waits and is stamped, and the
    // parent ranks as its most pressing member, so the marker goes and the
    // bundle lane serves the parent from here on.
    if let Some(marker) = marker {
        // ON THE PARENT'S PRIORITY AS JUDGED (review 36572ee6, the parent's
        // half). The write expects the parent's `priority_changes` record
        // as `judged` read it, beside the marker, and every move through
        // the priority door appends to that record — the parent's own, and
        // the raise the door makes with a member. So a parent moved between
        // the judgement and this write fails it, and the approval stays
        // pending rather than completing at a rank it did not judge; a
        // rerun judges the raise on the parent as it reads then.
        let judged_record = metadata(&judged)
            .get(boss_jobs::priority::PRIORITY_CHANGES_KEY)
            .cloned();
        let command =
            item_bundle::complete_write(marker, judged_record.clone(), uuid::Uuid::new_v4());
        let (now, ours) = match write_guarded(wire, &parent_id, &command)
            .await
            .map_err(|e| run.stop(format!("completing the approval of {p8}: {e:#}")))?
        {
            Wrote::Landed(row) => (row, true),
            // The marker or the priority record moved: another run of this
            // approval completed it, or the parent's priority moved. Judged
            // on the row as it reads now.
            Wrote::Moved(_) => (
                read(wire, &parent_id).await.map_err(|e| {
                    run.stop(format!(
                        "reading {p8} back after completing its approval: {e:#}"
                    ))
                })?,
                false,
            ),
        };
        let now_md = metadata(&now);
        if !item_bundle::approval_complete(&now_md) {
            let what = if now_md
                .get(boss_jobs::priority::PRIORITY_CHANGES_KEY)
                .cloned()
                != judged_record
            {
                format!(
                    "{p8}'s priority moved after this approval judged it (it reads {} now), so \
                     the approval stays pending",
                    // Word or number, as served (design 67f17da0 D3).
                    boss_core::priority::spelt(&now["priority"]).unwrap_or_default()
                )
            } else {
                format!("{p8} reads back with its approval still pending")
            };
            return Err(run.stop(what));
        }
        if ours {
            run.land(format!(
                "the approval of {p8} completed: the bundle lane serves it"
            ));
        }
        run.done(&completes);
    }

    let also: Vec<String> = member_ids
        .iter()
        .map(|m| format!("--park-also-answers {m}"))
        .collect();
    Ok(format!(
        "boss bundle: {} \"{}\" carries {} member(s) — {approval}; {}\n  \
         every member waits on {} until it closes; urgent-first and the station pull pass over \
         it\n  \
         the bundle ranks as its most pressing member, and the station pull serves it before \
         fresh work of its rank\n  \
         its car: boss gate <branch> --park-backlog-item {parent_id} {}",
        short(&parent_id),
        crate::envelope::job_title(&parent_row).unwrap_or("?"),
        member_ids.len(),
        if run.wrote == 0 {
            "nothing new written".to_string()
        } else {
            format!("{} write(s): {}", run.wrote, run.landed.join("; "))
        },
        short(&parent_id),
        also.join(" ")
    ))
}

/// What an approval run has written and still owes, kept so a stop part
/// way names both (review a370f0ae finding 3).
#[derive(Default)]
struct Progress {
    landed: Vec<String>,
    todo: Vec<String>,
    wrote: usize,
}

impl Progress {
    /// A write landed: counted, named as landed, and no longer to do.
    fn land(&mut self, item: String) {
        self.wrote += 1;
        self.done(&item);
        self.landed.push(item);
    }

    fn done(&mut self, item: &str) {
        self.todo.retain(|t| t != item);
    }

    /// A stop part way, in the three parts its reader needs: what stopped
    /// it, every write that LANDED before it (an acknowledged write named
    /// as acknowledged), and every write STILL TO DO, which a rerun of the
    /// same command takes.
    fn stop(&self, what: String) -> anyhow::Error {
        let list = |l: &[String]| {
            if l.is_empty() {
                "nothing".to_string()
            } else {
                l.join("; ")
            }
        };
        anyhow!(
            "boss bundle: stopped part way — {what}\n  landed before it: {}\n  still to do: {}\n  \
             run the same command again: what landed is kept, and it takes the rest",
            list(&self.landed),
            list(&self.todo)
        )
    }
}

fn raised_to(p8: &str, to: Priority) -> String {
    format!("{p8} raised to {}", boss_jobs::priority::word(to))
}

/// RAISE THE PARENT TO ITS MOST PRESSING MEMBER, judged on `parent` and
/// `rows` as read, and answer the parent as it reads after: the row read
/// back from the raise, or `parent` itself when none is owed. The raise is
/// a recorded move through the priority door, never a rank only the queue
/// computes: the queue, urgent-first, the gate line and the conductor all
/// read a packet's recorded priority, and a rank one of them invented would
/// let the door refuse the head the queue shows. Guarded on the priority
/// this run read, so a move by anyone else in between is refused, not
/// overwritten; it never lowers the parent.
async fn raise_parent(
    wire: &Wire,
    parent_id: &str,
    parent: Value,
    rows: &[(String, Value)],
    run: &mut Progress,
) -> Result<Value> {
    let p8 = short(parent_id);
    let prefix = format!("{p8} raised to ");
    run.todo.retain(|t| !t.starts_with(&prefix));
    let Some((from, to, member)) =
        owed_raise(parent_id, &parent, rows).map_err(|e| run.stop(format!("{e:#}")))?
    else {
        return Ok(parent);
    };
    let item = raised_to(&p8, to);
    run.todo.insert(0, item.clone());
    let (from_word, to_word) = (
        boss_jobs::priority::word(from),
        boss_jobs::priority::word(to),
    );
    let raise_why = format!(
        "bundle {p8}: ranks as its most pressing member {} ({to_word}), which waits on it \
         from this approval (backlog 5dd77f43)",
        short(&member),
    );
    let answer = wire
        .call(
            reqwest::Method::PUT,
            &format!("/api/jobs/{parent_id}/priority"),
            Some(raise_ask(from, to, &raise_why)),
        )
        .await
        .map_err(|e| run.stop(format!("raising {p8} to {to_word}: {e:#}")))?
        .ok_or_else(|| run.stop(format!("the priority door answered no body for {p8}")))?;
    // THE DOOR'S ACKNOWLEDGEMENT IS ITS OWN FACT (review a370f0ae finding
    // 3): `changed: true` is answered after the move persisted, so it is
    // named as landed at once, apart from the read-back that confirms it.
    // A read-back that fails, or contradicts it, is then named as that,
    // never as a raise that did not happen.
    let acknowledged = answer.get("changed") == Some(&json!(true));
    let said = if acknowledged {
        run.land(format!(
            "{p8} raised {from_word} -> {to_word} (acknowledged by the priority door, not read \
             back)"
        ));
        run.done(&item);
        format!("the priority door acknowledged raising {p8} to {to_word}")
    } else {
        format!("the priority door answered {p8} unchanged at {to_word}")
    };
    let after = read(wire, parent_id)
        .await
        .map_err(|e| run.stop(format!("{said}, but reading it back failed: {e:#}")))?;
    crate::job::confirm_priority(&answer, &after, to, &raise_why)
        .map_err(|e| run.stop(format!("{said}, but it reads back contradicting it: {e}")))?;
    run.done(&item);
    if acknowledged && let Some(last) = run.landed.last_mut() {
        *last = format!("{p8} raised {from_word} -> {to_word}");
    }
    Ok(after)
}

/// The priority door's body for a parent raise: both priorities as the
/// wire serialises them, a legacy const as its word and any other value
/// as its NUMBER (note_raise_parent_wire, review accf9cd8 F3: it sent
/// `priority::word`, so a 650 went as the string "650", which the door
/// reads only as a word and refuses). Guarded on the priority this run
/// read.
fn raise_ask(from: Priority, to: Priority, why: &str) -> Value {
    json!({
        "priority": to,
        "why": why,
        "expected": { "priority": from, "metadata": {} },
    })
}

/// THE RAISE A BUNDLE OWES ITS PARENT: `(from, to, member)` when a member
/// is more pressing than the parent (the most pressing one, the first in
/// the approval's order on a tie), else `None`, so it only ever raises.
/// Compare the served priority numbers, and refuse an unreadable
/// priority by name.
fn owed_raise(
    parent_id: &str,
    parent: &Value,
    rows: &[(String, Value)],
) -> Result<Option<(Priority, Priority, String)>> {
    use boss_jobs::priority::more_pressing;

    // Read through the one reader (car 2b-1 of design 67f17da0), a word
    // trimmed as `parse_priority` read it (review 1157e2b7, N2), and a
    // number as the wire serves it (D3, 2026-12-08).
    let level = |id: &str, row: &Value| -> Result<Priority> {
        let served = match &row["priority"] {
            Value::String(word) => Value::String(word.trim().to_string()),
            other => other.clone(),
        };
        boss_core::priority::on_wire(&served).with_context(|| {
            format!(
                "{} reads priority {}, which is not a priority",
                short(id),
                row["priority"]
            )
        })
    };
    let from = level(parent_id, parent)?;
    let mut top: Option<(Priority, &str)> = None;
    for (id, row) in rows {
        let p = level(id, row)?;
        if top.is_none_or(|(t, _)| more_pressing(p, t)) {
            top = Some((p, id));
        }
    }
    Ok(top
        .filter(|(p, _)| more_pressing(*p, from))
        .map(|(to, member)| (from, to, member.to_string())))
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

    /// The seat's approval, as `boss bundle` without `--by-rule` makes it.
    async fn bundle_items(
        wire: &Wire,
        parent: &str,
        members: &[String],
        why: &str,
        at: &str,
    ) -> Result<String> {
        approve(wire, parent, members, why, at, Approver::Seat).await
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
        serve_with(b_md, Arc::new(Faults::default())).await
    }

    /// A fault served IN FRONT OF the real jobs router, so every request it
    /// lets through crosses the real doors (review a370f0ae findings 2 and
    /// 3: a run stopped part way must be judged at the real boundary, never
    /// on a stub of it).
    #[derive(Default)]
    struct Faults {
        /// A request with this method whose path starts with this prefix
        /// is answered 503 and never reaches the router.
        refuse: std::sync::Mutex<Option<(axum::http::Method, String)>>,
        /// Once the priority door has answered a success for PARENT, the
        /// next GET of PARENT is answered 503: the raise landed and was
        /// acknowledged, and its read-back fails.
        fail_read_after_raise: std::sync::atomic::AtomicBool,
        /// Once the priority door has answered a success for PARENT,
        /// another writer moves PARENT to this priority before the
        /// read-back: the read-back contradicts the acknowledgement.
        move_after_raise: std::sync::Mutex<Option<Priority>>,
        raised: std::sync::atomic::AtomicBool,
        /// ANOTHER WRITER MOVES A PRIORITY MID-APPROVAL (reviews dc409029
        /// finding 2 and 36572ee6): before the request this names reaches
        /// the router, an ordinary priority write lands through the real
        /// priority door, on a member or on the parent itself.
        interleave: std::sync::Mutex<Option<Interleave>>,
        /// The served base, for the interleaved writer's own signed call.
        base: std::sync::OnceLock<String>,
    }

    /// Before the `nth` request with this method whose path starts with
    /// `prefix`, `packet` is moved to `to` through `PUT
    /// /api/jobs/{member}/priority`. Fires once.
    struct Interleave {
        method: axum::http::Method,
        prefix: String,
        nth: usize,
        packet: &'static str,
        to: Priority,
        seen: usize,
    }

    impl Faults {
        fn refuse(&self, method: axum::http::Method, path: String) {
            *self.refuse.lock().unwrap() = Some((method, path));
        }

        fn clear(&self) {
            *self.refuse.lock().unwrap() = None;
            self.fail_read_after_raise
                .store(false, std::sync::atomic::Ordering::SeqCst);
            *self.move_after_raise.lock().unwrap() = None;
        }
    }

    async fn serve_with(b_md: Value, faults: Arc<Faults>) -> (Wire, Arc<boss_jobs::InMemoryJobs>) {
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
        faults.base.set(format!("http://{addr}")).unwrap();
        let store = jobs.clone();
        let app = app.layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let faults = faults.clone();
                let store = store.clone();
                async move {
                    use axum::response::IntoResponse;
                    use std::sync::atomic::Ordering::SeqCst;
                    let unavailable =
                        || (axum::http::StatusCode::SERVICE_UNAVAILABLE, "fault").into_response();
                    let method = req.method().clone();
                    let path = req.uri().path().to_string();
                    let refused = faults
                        .refuse
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|(m, p)| *m == method && path.starts_with(p.as_str()));
                    if refused {
                        return unavailable();
                    }
                    let fire = {
                        let mut slot = faults.interleave.lock().unwrap();
                        let due = slot.as_mut().is_some_and(|i| {
                            if i.method == method && path.starts_with(i.prefix.as_str()) {
                                i.seen += 1;
                            }
                            i.seen == i.nth
                        });
                        if due { slot.take() } else { None }
                    };
                    if let Some(i) = fire {
                        let writer =
                            Wire::at(faults.base.get().unwrap().clone(), caller()).unwrap();
                        writer
                            .call(
                                reqwest::Method::PUT,
                                &format!("/api/jobs/{}/priority", i.packet),
                                Some(json!({
                                    "priority": boss_jobs::priority::word(i.to),
                                    "why": "another writer, mid-approval",
                                })),
                            )
                            .await
                            .unwrap();
                    }
                    if method == axum::http::Method::GET
                        && path == format!("/api/jobs/{PARENT}")
                        && faults.raised.swap(false, SeqCst)
                    {
                        let moved = *faults.move_after_raise.lock().unwrap();
                        if let Some(p) = moved {
                            let mut job = store.get_job(&id(PARENT)).await.unwrap().unwrap();
                            job.priority = p;
                            store.update_job(&job).await.unwrap();
                        }
                        if faults.fail_read_after_raise.load(SeqCst) {
                            return unavailable();
                        }
                    }
                    let raise = method == axum::http::Method::PUT
                        && path == format!("/api/jobs/{PARENT}/priority");
                    let answer = next.run(req).await;
                    if raise && answer.status().is_success() {
                        faults.raised.store(true, SeqCst);
                    }
                    answer
                }
            },
        ));
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (Wire::at(format!("http://{addr}"), caller()).unwrap(), jobs)
    }

    fn caller() -> Option<crate::identity::Caller> {
        Some(crate::identity::Caller {
            id: "claude-b@algedonic.dev".into(),
            source: crate::identity::Source::Env,
        })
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

    /// `key` set to `value` on each packet, `null` removing it: the
    /// filer's own write, made before the approval reads the rows.
    async fn set_md(jobs: &boss_jobs::InMemoryJobs, ids: &[&str], key: &str, value: Value) {
        for s in ids {
            let mut job = jobs.get_job(&id(s)).await.unwrap().unwrap();
            match &value {
                Value::Null => {
                    job.metadata.as_object_mut().unwrap().remove(key);
                }
                v => job.metadata[key] = v.clone(),
            }
            jobs.update_job(&job).await.unwrap();
        }
    }

    /// The packet's metadata as the jobs API serves it.
    async fn served(wire: &Wire, s: &str) -> Value {
        metadata(&read(wire, s).await.unwrap())
    }

    /// THE PROTOCOL'S RULES APPROVE A CLUSTER (backlog 5dd77f43 slice 4,
    /// David 2026-12-05): at most `BUNDLE_MAX_ITEMS` with the parent, one
    /// trust area, one area. A cluster whose parent and members all record
    /// one area, none of them marked, is approved by the rules: the record
    /// says so and names the area judged, and every member waits on the
    /// parent exactly as under the seat's approval. The seat's own approval
    /// records no rule.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_protocols_rules_approve_a_cluster_in_one_area_with_no_trust_mark() {
        let (wire, jobs) = serve(json!({})).await;
        set_md(&jobs, &[PARENT, A, B], "area", json!("jobs")).await;
        let out = approve(
            &wire,
            PARENT,
            &members(&[A, B]),
            "one door",
            AT,
            Approver::Rules,
        )
        .await
        .unwrap();
        assert!(out.contains("approved by the protocol's rules"), "{out}");
        let parent = served(&wire, PARENT).await;
        assert_eq!(
            parent["bundle"][item_bundle::BY_RULE],
            json!({"area": "jobs"}),
            "{parent}"
        );
        assert_eq!(parent["bundle"]["approved_by"], "claude-b@algedonic.dev");
        assert!(item_bundle::approval_complete(&parent), "{parent}");
        for m in [A, B] {
            let md = served(&wire, m).await;
            assert_eq!(item_bundle::bundled_into(&md), Some(PARENT), "{m}");
            assert_eq!(block::waits_on(&md), Some(PARENT), "{m}");
        }

        // The control: the seat approves the same cluster and records no rule.
        let (wire, jobs) = serve(json!({})).await;
        set_md(&jobs, &[PARENT, A, B], "area", json!("jobs")).await;
        let out = bundle_items(&wire, PARENT, &members(&[A, B]), "one door", AT)
            .await
            .unwrap();
        assert!(!out.contains("the protocol's rules"), "{out}");
        assert_eq!(
            served(&wire, PARENT).await["bundle"].get(item_bundle::BY_RULE),
            None
        );
    }

    /// A CLUSTER THE RULES REFUSE IS THE SEAT'S, AND THE RULES WRITE NOTHING
    /// (David 2026-12-05: the coordinator sees only the clusters the rules
    /// refuse, and trust-area clusters, reviewed adversarially as a whole).
    /// Each refusal is judged before any write and names its reason: two
    /// areas, a member recording none, and a cluster in one trust area. The
    /// seat may still approve every one of them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cluster_the_rules_refuse_is_the_seats_and_the_rules_write_nothing() {
        let mark = json!({ "area": "credentials", "reason": "r" });
        for (case, want) in [
            ("two areas", "spans 2 areas"),
            ("no area", "f82a6534 records no area"),
            ("trust area", "carries a trust mark in credentials"),
        ] {
            let (wire, jobs) = serve(json!({})).await;
            set_md(&jobs, &[PARENT, A, B], "area", json!("jobs")).await;
            match case {
                "two areas" => set_md(&jobs, &[B], "area", json!("delivery")).await,
                "no area" => set_md(&jobs, &[B], "area", Value::Null).await,
                _ => set_md(&jobs, &[PARENT, A, B], "trust_boundary", mark.clone()).await,
            }
            let mut before = Vec::new();
            for s in [PARENT, A, B] {
                before.push(served(&wire, s).await);
            }
            let err = approve(&wire, PARENT, &members(&[A, B]), "w", AT, Approver::Rules)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(want), "{case}: {err}");
            assert!(err.contains("nothing written by this run"), "{case}: {err}");
            assert!(
                err.contains("the coordinator's to approve or split"),
                "{case}: {err}"
            );
            for (s, was) in [PARENT, A, B].iter().zip(&before) {
                assert_eq!(&served(&wire, s).await, was, "{case}: {s} untouched");
            }

            bundle_items(&wire, PARENT, &members(&[A, B]), "w", AT)
                .await
                .unwrap_or_else(|e| panic!("{case}: the seat approves what the rules refuse: {e}"));
            assert_eq!(
                served(&wire, PARENT).await["bundle"].get(item_bundle::BY_RULE),
                None,
                "{case}"
            );
        }
    }

    /// A RULE APPROVAL STOPPED PART WAY IS JUDGED AGAIN BY ITS RERUN. The
    /// record names the rules from its first write. A member whose area
    /// moved before the rerun is refused by the rules before any write, and
    /// the refusal says the earlier record stands pending; once the area is
    /// back the same rerun finishes the approval, the record unchanged.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rule_approval_stopped_part_way_is_judged_again_by_its_rerun() {
        let faults = Arc::new(Faults::default());
        let (wire, jobs) = serve_with(json!({}), faults.clone()).await;
        set_md(&jobs, &[PARENT, A, B], "area", json!("jobs")).await;
        let both = members(&[A, B]);
        let rules = || approve(&wire, PARENT, &both, "w", AT, Approver::Rules);
        faults.refuse(axum::http::Method::POST, format!("/api/jobs/{B}/"));
        let err = rules().await.unwrap_err().to_string();
        assert!(err.contains("stopped part way"), "{err}");
        let parent = served(&wire, PARENT).await;
        assert_eq!(
            parent["bundle"][item_bundle::BY_RULE],
            json!({"area": "jobs"})
        );
        assert!(!item_bundle::approval_complete(&parent), "{parent}");
        faults.clear();

        set_md(&jobs, &[B], "area", json!("delivery")).await;
        let b_before = served(&wire, B).await;
        let err = rules().await.unwrap_err().to_string();
        assert!(err.contains("nothing written by this run"), "{err}");
        assert!(err.contains("spans 2 areas"), "{err}");
        assert!(
            err.contains("9be5e1b3 already records this bundle, still pending"),
            "{err}"
        );
        assert_eq!(served(&wire, B).await, b_before, "B untouched");
        assert_eq!(served(&wire, PARENT).await, parent, "the parent untouched");

        set_md(&jobs, &[B], "area", json!("jobs")).await;
        rules().await.unwrap();
        let parent = served(&wire, PARENT).await;
        assert!(item_bundle::approval_complete(&parent), "{parent}");
        assert_eq!(
            parent["bundle"][item_bundle::BY_RULE],
            json!({"area": "jobs"})
        );
        let b = served(&wire, B).await;
        assert_eq!(item_bundle::bundled_into(&b), Some(PARENT));
        assert_eq!(block::waits_on(&b), Some(PARENT));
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
        // The rules' approval, which leaves this seat only what they refuse
        // (backlog 5dd77f43 slice 4), is named in the spelling that parses.
        assert!(
            flat.contains("`boss bundle <parent> --member <id> ... --why-file <file> --by-rule`"),
            "the coordinator's rules must name the rules' approval"
        );
        let by_rule = [argv.as_slice(), &["--by-rule"]].concat();
        assert!(crate::Cli::try_parse_from(by_rule).is_ok());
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

    async fn set_priority(jobs: &boss_jobs::InMemoryJobs, s: &str, p: Priority) {
        let mut job = jobs.get_job(&id(s)).await.unwrap().unwrap();
        job.priority = p;
        jobs.update_job(&job).await.unwrap();
    }

    async fn priority_of(jobs: &boss_jobs::InMemoryJobs, s: &str) -> Priority {
        jobs.get_job(&id(s)).await.unwrap().unwrap().priority
    }

    fn priority_moves(md: &Value) -> Vec<Value> {
        md.get(boss_jobs::priority::PRIORITY_CHANGES_KEY)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// AN APPROVED BUNDLE IS PULLED BEFORE FRESH WORK OF ITS RANK (backlog
    /// 5dd77f43 slice 1, David 2026-12-05), judged by the selector behind
    /// `boss dispatch --next` on the rows the approval left: one gate run
    /// there closes every member. It never crosses a level.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_approved_bundle_is_pulled_before_fresh_work_of_its_rank() {
        let (wire, jobs) = serve(json!({})).await;
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(OTHER),
            "the control: two urgent items opened the same day tie, and the id breaks it"
        );
        let out = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap();
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(PARENT),
            "the bundle heads fresh work of its rank"
        );
        // What the verb says of the pull is what the pull just did.
        assert!(
            out.contains("the station pull serves it before fresh work of its rank"),
            "{out}"
        );
        set_priority(&jobs, OTHER, Priority::Emergency).await;
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(OTHER),
            "a bundle never passes a higher level"
        );
    }

    /// A BUNDLE RANKS AS ITS MOST PRESSING MEMBER. Every member waits on
    /// the parent from the approval on, so the queue passes over it; an
    /// urgent member behind a standard parent would lose its urgency. The
    /// raise is a recorded move through the priority door, the one truth
    /// every reader of a priority sees (the queue, urgent-first, the gate
    /// line, the conductor), and a rerun writes nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bundle_ranks_as_its_most_pressing_member_through_the_priority_door() {
        let (wire, jobs) = serve(json!({})).await;
        set_priority(&jobs, PARENT, Priority::Standard).await;
        set_priority(&jobs, B, Priority::Scheduled).await;
        // A stays urgent.
        let out = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap();
        assert!(out.contains("9be5e1b3 raised standard -> urgent"), "{out}");
        assert_eq!(priority_of(&jobs, PARENT).await, Priority::Urgent);
        let moves = priority_moves(&md(&jobs, PARENT).await);
        assert_eq!(moves.len(), 1, "{moves:?}");
        assert_eq!(moves[0]["from"], "standard");
        assert_eq!(moves[0]["to"], "urgent");
        let why = moves[0]["why"].as_str().unwrap();
        assert!(why.contains("its most pressing member ee7ef18b"), "{why}");
        // Members keep their own priorities.
        assert_eq!(priority_of(&jobs, A).await, Priority::Urgent);
        assert_eq!(priority_of(&jobs, B).await, Priority::Scheduled);

        let again = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap();
        assert!(again.contains("nothing new written"), "{again}");
        assert_eq!(priority_moves(&md(&jobs, PARENT).await).len(), 1);
    }

    /// The raise only ever raises: a parent already more pressing than
    /// every member keeps its priority and gains no record.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bundle_never_lowers_its_parent() {
        let (wire, jobs) = serve(json!({})).await;
        set_priority(&jobs, PARENT, Priority::Emergency).await;
        bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap();
        assert_eq!(priority_of(&jobs, PARENT).await, Priority::Emergency);
        assert!(priority_moves(&md(&jobs, PARENT).await).is_empty());
    }

    /// A RECORD THAT LANDED WITHOUT ITS RAISE (a run stopped between them,
    /// or a bundle approved before this slice, as 8f1f5b75 and 503201a2
    /// were on 2026-12-01) is finished by the same command: the record
    /// stays as it was, and the parent is raised.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rerun_raises_a_parent_whose_record_landed_without_its_raise() {
        let (wire, jobs) = serve(json!({})).await;
        set_priority(&jobs, PARENT, Priority::Standard).await;
        let record = item_bundle::record(
            &members(&[A, B]),
            "approved before the raise",
            "claude-b@algedonic.dev",
            AT,
        );
        let mut parent = jobs.get_job(&id(PARENT)).await.unwrap().unwrap();
        parent.metadata = json!({ item_bundle::BUNDLE: record.clone() });
        jobs.update_job(&parent).await.unwrap();
        // A record approved before the pending marker existed keeps its
        // lane through the transition (review a370f0ae finding 2): the
        // real pull serves it ahead of fresh work of its rank.
        set_priority(&jobs, OTHER, Priority::Standard).await;
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(PARENT),
            "a legacy bundle keeps its lane"
        );

        let out = bundle_items(&wire, PARENT, &members(&[A, B]), "another why", AT)
            .await
            .unwrap();
        assert!(out.contains("raised standard -> urgent"), "{out}");
        assert_eq!(priority_of(&jobs, PARENT).await, Priority::Urgent);
        let after = md(&jobs, PARENT).await;
        assert_eq!(
            after[item_bundle::BUNDLE],
            record,
            "the record already on the parent stays as it was"
        );
        assert!(
            after.get(item_bundle::BUNDLE_PENDING).is_none(),
            "a rerun of a legacy bundle marks nothing pending: {after}"
        );
    }

    /// AN APPROVAL STOPPED PART WAY TAKES NO BUNDLE LANE (review a370f0ae
    /// finding 2). The record lands first, and with it the pending marker;
    /// here the priority door is down, so the raise the parent owes (A is
    /// urgent, the parent standard) never lands and no member waits. The
    /// real station pull then serves the parent as the fresh work it still
    /// is, and each member stays ready on its own. A rerun with the door
    /// back finishes the approval, and only then does the lane serve it.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_approval_stopped_at_its_raise_takes_no_lane_until_a_rerun_finishes_it() {
        let faults = Arc::new(Faults::default());
        let (wire, jobs) = serve_with(json!({}), faults.clone()).await;
        for s in [PARENT, B, OTHER] {
            set_priority(&jobs, s, Priority::Standard).await;
        }
        faults.refuse(
            axum::http::Method::PUT,
            format!("/api/jobs/{PARENT}/priority"),
        );
        let err = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap_err()
            .to_string();
        // The pull first: PARENT and OTHER are standard and opened the same
        // day, so as fresh work the id tie hands out OTHER.
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(OTHER),
            "an approval stopped part way is not served ahead of fresh work"
        );
        assert_eq!(
            pulled(&jobs, &[A]).await.as_deref(),
            Some(A),
            "a member no write has reached is still ready on its own"
        );
        let parent = md(&jobs, PARENT).await;
        assert_eq!(item_bundle::members(&parent), Some(vec![A, B]));
        assert!(
            parent.get(item_bundle::BUNDLE_PENDING).is_some(),
            "the record landed marked pending: {parent}"
        );
        assert!(err.contains("stopped part way"), "{err}");
        assert!(
            err.contains("still to do: 9be5e1b3 raised to urgent; ee7ef18b waits on 9be5e1b3"),
            "{err}"
        );

        faults.clear();
        let out = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap();
        assert!(out.contains("raised standard -> urgent"), "{out}");
        assert!(out.contains("the approval of 9be5e1b3 completed"), "{out}");
        assert!(
            md(&jobs, PARENT)
                .await
                .get(item_bundle::BUNDLE_PENDING)
                .is_none(),
            "the rerun completed the approval"
        );
        set_priority(&jobs, OTHER, Priority::Urgent).await;
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(PARENT),
            "a completed approval heads fresh work of its rank"
        );
        for m in [A, B] {
            assert_eq!(pulled(&jobs, &[m]).await, None, "{m} waits on the bundle");
        }
    }

    /// The same, stopped at a MEMBER: A waits and is stamped, B's write is
    /// refused. The parent is still fresh work and the stop names B's two
    /// writes and the completion as still to do; a rerun finishes them.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_approval_stopped_at_a_member_takes_no_lane_until_a_rerun_finishes_it() {
        let faults = Arc::new(Faults::default());
        let (wire, jobs) = serve_with(json!({}), faults.clone()).await;
        faults.refuse(axum::http::Method::POST, format!("/api/jobs/{B}/"));
        let err = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(OTHER),
            "both urgent, same day: as fresh work the id tie hands out OTHER"
        );
        assert_eq!(
            pulled(&jobs, &[B]).await.as_deref(),
            Some(B),
            "B is still ready"
        );
        assert!(
            err.contains(
                "still to do: f82a6534 waits on 9be5e1b3; f82a6534 bundled into 9be5e1b3; \
                 the approval of 9be5e1b3 completes"
            ),
            "{err}"
        );
        assert!(err.contains("ee7ef18b bundled into 9be5e1b3"), "{err}");

        faults.clear();
        bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap();
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(PARENT),
            "once the rerun completes it, the bundle heads fresh work of its rank"
        );
    }

    /// AN ACKNOWLEDGED RAISE IS NAMED AS LANDED, APART FROM ITS READ-BACK
    /// (review a370f0ae finding 3). The real priority door persists the
    /// raise and answers `changed: true`; the read-back that follows
    /// fails. The stop names the raise as acknowledged and not read back,
    /// names what the failure was, and names every member write still to
    /// do. The store holds the raise, and a rerun writes the rest without
    /// a second move.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_acknowledged_raise_whose_read_back_fails_is_named_with_what_remains() {
        let faults = Arc::new(Faults::default());
        let (wire, jobs) = serve_with(json!({}), faults.clone()).await;
        for s in [PARENT, B] {
            set_priority(&jobs, s, Priority::Standard).await;
        }
        faults
            .fail_read_after_raise
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let err = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(
                "landed before it: the bundle record on 9be5e1b3, pending; 9be5e1b3 raised \
                 standard -> urgent (acknowledged by the priority door, not read back)"
            ),
            "{err}"
        );
        assert!(
            err.contains("the priority door acknowledged raising 9be5e1b3 to urgent, but reading it back failed"),
            "{err}"
        );
        assert!(
            err.contains(
                "still to do: ee7ef18b waits on 9be5e1b3; ee7ef18b bundled into 9be5e1b3; \
                 f82a6534 waits on 9be5e1b3; f82a6534 bundled into 9be5e1b3; the approval of \
                 9be5e1b3 completes"
            ),
            "{err}"
        );
        assert_eq!(
            priority_of(&jobs, PARENT).await,
            Priority::Urgent,
            "the raise is real"
        );
        assert_eq!(
            pulled(&jobs, &[A]).await.as_deref(),
            Some(A),
            "no member waits yet"
        );

        faults.clear();
        bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap();
        assert_eq!(
            priority_moves(&md(&jobs, PARENT).await).len(),
            1,
            "the rerun does not move the priority again"
        );
        assert!(
            md(&jobs, PARENT)
                .await
                .get(item_bundle::BUNDLE_PENDING)
                .is_none()
        );
    }

    /// A READ-BACK THAT CONTRADICTS THE ACKNOWLEDGEMENT is named as that,
    /// not as a raise that never happened: another writer moved the parent
    /// between the door's answer and the read.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_acknowledged_raise_contradicted_by_its_read_back_is_named_so() {
        let faults = Arc::new(Faults::default());
        let (wire, jobs) = serve_with(json!({}), faults.clone()).await;
        for s in [PARENT, B] {
            set_priority(&jobs, s, Priority::Standard).await;
        }
        *faults.move_after_raise.lock().unwrap() = Some(Priority::Scheduled);
        let err = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("9be5e1b3 raised standard -> urgent (acknowledged by the priority door, not read back)"),
            "{err}"
        );
        assert!(
            err.contains("the priority door acknowledged raising 9be5e1b3 to urgent, but it reads back contradicting it"),
            "{err}"
        );
        assert!(err.contains("reads priority scheduled"), "{err}");
        assert!(
            err.contains("still to do: ee7ef18b waits on 9be5e1b3"),
            "{err}"
        );
    }

    /// A MEMBER RAISED BEFORE IT JOINS IS JUDGED ONCE EVERY MEMBER HAS
    /// JOINED (review dc409029 finding 2). Parent and members are
    /// standard, so the first read plans no raise; then an ordinary
    /// priority write, through the real priority door, makes B urgent:
    /// once before any member waits, once after B waits but before it is
    /// stamped. Neither is a move the door can carry to the parent (B is
    /// not yet a member that waits on it, `item_bundle::waiting_parent`),
    /// so the approval judges the raise again on the rows as they read
    /// after every member joined, raises the parent through the door, and
    /// completes in the same run at the member's rank.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_raised_before_it_joins_is_judged_after_every_member_joined() {
        for (at_member, nth) in [(A, 1), (B, 2)] {
            let faults = Arc::new(Faults::default());
            let (wire, jobs) = serve_with(json!({}), faults.clone()).await;
            for s in [PARENT, A, B, OTHER] {
                set_priority(&jobs, s, Priority::Standard).await;
            }
            *faults.interleave.lock().unwrap() = Some(Interleave {
                method: axum::http::Method::POST,
                prefix: format!("/api/jobs/{at_member}/metadata/conditional"),
                nth,
                packet: B,
                to: Priority::Urgent,
                seen: 0,
            });
            let out = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
                .await
                .unwrap();
            assert_eq!(
                priority_moves(&md(&jobs, B).await).len(),
                1,
                "the interleaved move went through the priority door"
            );
            assert_eq!(priority_of(&jobs, B).await, Priority::Urgent);
            assert!(
                priority_moves(&md(&jobs, PARENT).await)
                    .iter()
                    .all(|m| !m["why"]
                        .as_str()
                        .unwrap()
                        .contains("raised with its bundle member")),
                "the door did not carry a move made before the member joined"
            );
            assert!(out.contains("9be5e1b3 raised standard -> urgent"), "{out}");
            assert!(out.contains("the approval of 9be5e1b3 completed"), "{out}");
            assert_eq!(priority_of(&jobs, PARENT).await, Priority::Urgent);
            set_priority(&jobs, OTHER, Priority::Urgent).await;
            assert_eq!(
                pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
                Some(PARENT),
                "completed at its member's rank, the bundle heads fresh work of it"
            );
        }
    }

    /// A MEMBER RAISED AT THE COMPLETION WRITE, OR AFTER IT, LEAVES THE
    /// PARENT AT LEAST AS PRESSING (review 36572ee6). Every member already
    /// waits on the parent and is stamped, so the real priority door raises
    /// the parent in the member's own write (backlog 227e8b8a). Moved at
    /// the approval's final POST, that raise records a move on the parent,
    /// and the completion, which expects the parent's priority record as
    /// the approval judged it, is refused: the marker stays and the stop
    /// says why. A rerun completes it at the rank the door left. A member
    /// raised after completion raises the completed parent the same way.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_raised_at_or_after_completion_leaves_the_parent_at_least_as_pressing() {
        let faults = Arc::new(Faults::default());
        let (wire, jobs) = serve_with(json!({}), faults.clone()).await;
        for s in [PARENT, A, B, OTHER] {
            set_priority(&jobs, s, Priority::Standard).await;
        }
        // The record is PARENT's first conditional POST, the completion its
        // second.
        *faults.interleave.lock().unwrap() = Some(Interleave {
            method: axum::http::Method::POST,
            prefix: format!("/api/jobs/{PARENT}/metadata/conditional"),
            nth: 2,
            packet: B,
            to: Priority::Urgent,
            seen: 0,
        });
        let err = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(priority_of(&jobs, B).await, Priority::Urgent);
        assert_eq!(
            priority_of(&jobs, PARENT).await,
            Priority::Urgent,
            "the door raised the parent with its member"
        );
        let moves = priority_moves(&md(&jobs, PARENT).await);
        assert_eq!(moves.len(), 1, "{moves:?}");
        assert!(
            moves[0]["why"]
                .as_str()
                .unwrap()
                .contains("raised with its bundle member f82a6534"),
            "{moves:?}"
        );
        assert!(err.contains("stopped part way"), "{err}");
        assert!(
            err.contains("9be5e1b3's priority moved after this approval judged it"),
            "{err}"
        );
        assert!(
            err.contains("still to do: the approval of 9be5e1b3 completes"),
            "{err}"
        );
        assert!(
            md(&jobs, PARENT)
                .await
                .get(item_bundle::BUNDLE_PENDING)
                .is_some(),
            "the marker stays: the approval did not complete on a rank it did not judge"
        );

        let out = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap();
        assert!(out.contains("the approval of 9be5e1b3 completed"), "{out}");
        assert!(
            !out.contains("raised standard"),
            "nothing left to raise: {out}"
        );
        assert_eq!(priority_moves(&md(&jobs, PARENT).await).len(), 1);

        // After completion: a member raise through the real door raises the
        // completed parent in the same write, and the lane serves it there.
        let answer = wire
            .call(
                reqwest::Method::PUT,
                &format!("/api/jobs/{A}/priority"),
                Some(json!({"priority": "emergency", "why": "an operator, after approval"})),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer["parent"]["id"], PARENT, "{answer}");
        assert_eq!(priority_of(&jobs, PARENT).await, Priority::Emergency);
        assert!(item_bundle::approval_complete(&md(&jobs, PARENT).await));
        set_priority(&jobs, OTHER, Priority::Emergency).await;
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(PARENT),
            "the bundle heads fresh work of the rank its member was raised to"
        );
    }

    /// THE PARENT MOVED BETWEEN THE JUDGEMENT AND THE COMPLETION (review
    /// 36572ee6, the parent's half). Every packet is standard, so no raise
    /// is owed; then another writer lowers the PARENT to scheduled through
    /// the real priority door at the approval's final POST. Completed, the
    /// bundle lane would serve a scheduled parent whose standard members
    /// wait on it. The completion expects the parent's priority record as
    /// judged, so it is refused and the approval stays pending; a rerun
    /// judges the raise on the parent as it now reads, raises it back
    /// through the door, and completes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_parent_moved_before_its_completion_write_keeps_the_approval_pending() {
        let faults = Arc::new(Faults::default());
        let (wire, jobs) = serve_with(json!({}), faults.clone()).await;
        for s in [PARENT, A, B, OTHER] {
            set_priority(&jobs, s, Priority::Standard).await;
        }
        *faults.interleave.lock().unwrap() = Some(Interleave {
            method: axum::http::Method::POST,
            prefix: format!("/api/jobs/{PARENT}/metadata/conditional"),
            nth: 2,
            packet: PARENT,
            to: Priority::Scheduled,
            seen: 0,
        });
        let err = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(priority_of(&jobs, PARENT).await, Priority::Scheduled);
        assert!(
            err.contains("9be5e1b3's priority moved after this approval judged it"),
            "{err}"
        );
        assert!(
            md(&jobs, PARENT)
                .await
                .get(item_bundle::BUNDLE_PENDING)
                .is_some(),
            "the approval stays pending"
        );
        set_priority(&jobs, OTHER, Priority::Scheduled).await;
        assert_eq!(
            pulled(&jobs, &[PARENT, OTHER]).await.as_deref(),
            Some(OTHER),
            "a pending approval is fresh work: the id tie hands out OTHER"
        );

        let out = bundle_items(&wire, PARENT, &members(&[A, B]), "one handler", AT)
            .await
            .unwrap();
        assert!(
            out.contains("9be5e1b3 raised scheduled -> standard"),
            "{out}"
        );
        assert!(out.contains("the approval of 9be5e1b3 completed"), "{out}");
        assert_eq!(priority_of(&jobs, PARENT).await, Priority::Standard);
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

    /// The raise reads a stored word TRIMMED, as `parse_priority` did
    /// before car 2b-1 moved it onto the one reader (review 1157e2b7, N2,
    /// 2026-12-06): `on_wire` is exact, so a row holding `" urgent "` was
    /// refused where main raised it. Text that is no word is still
    /// refused by name.
    #[test]
    fn the_owed_raise_reads_a_padded_word_as_it_did() {
        let parent = json!({ "priority": " standard " });
        let rows = vec![(A.to_string(), json!({ "priority": "urgent\n" }))];
        let raise = owed_raise(PARENT, &parent, &rows).expect("a padded word reads");
        assert_eq!(
            raise,
            Some((Priority::Standard, Priority::Urgent, A.to_string()))
        );
        let bad = vec![(A.to_string(), json!({ "priority": "loud" }))];
        let err = owed_raise(PARENT, &parent, &bad).unwrap_err().to_string();
        assert!(err.contains("\"loud\""), "{err}");
    }

    /// Readers first (design 67f17da0 D3, 2026-12-08): the raise reads a
    /// priority served as the NUMBER as it reads the word, so a bundle
    /// keeps raising its parent when the wire serves numbers; as a
    /// string read every numbered row was refused as no priority. A
    /// number out of range is refused naming it.
    #[test]
    fn the_owed_raise_reads_a_served_priority_number() {
        let parent = json!({ "priority": 200 });
        let rows = vec![(A.to_string(), json!({ "priority": 800 }))];
        let raise = owed_raise(PARENT, &parent, &rows).expect("a number reads");
        assert_eq!(
            raise,
            Some((Priority::Standard, Priority::Urgent, A.to_string()))
        );
        let bad = vec![(A.to_string(), json!({ "priority": 1001 }))];
        let err = owed_raise(PARENT, &parent, &bad).unwrap_err().to_string();
        assert!(err.contains("1001"), "{err}");
    }

    /// note_raise_parent_wire (review accf9cd8 F3): a raise to a priority
    /// between the words sends the number, and the door's own ask type
    /// reads the body back as the same two priorities.
    #[test]
    fn the_raise_sends_the_numbers_the_door_reads() {
        let high = Priority::try_from(650_u16).unwrap();
        let body = raise_ask(Priority::Standard, high, "w");
        assert_eq!(body["priority"], json!(650), "{body}");
        assert_eq!(body["expected"]["priority"], "standard", "{body}");
        let ask: boss_jobs::priority::PriorityAsk =
            serde_json::from_value(body.clone()).expect("the door reads it");
        assert_eq!(ask.priority, high);
        assert_eq!(ask.expected.map(|e| e.priority), Some(Priority::Standard));
    }

    #[test]
    fn the_owed_raise_compares_priorities_within_a_band() {
        let high = Priority::try_from(650_u16).unwrap();
        let parent = json!({ "priority": 200 });
        let rows = vec![(A.to_string(), json!({ "priority": 650 }))];
        assert_eq!(
            owed_raise(PARENT, &parent, &rows).unwrap(),
            Some((Priority::Standard, high, A.to_string()))
        );

        let parent = json!({ "priority": 100 });
        let rows = vec![
            (A.to_string(), json!({ "priority": 649 })),
            (B.to_string(), json!({ "priority": 650 })),
        ];
        assert_eq!(
            owed_raise(PARENT, &parent, &rows).unwrap(),
            Some((Priority::Scheduled, high, B.to_string()))
        );
    }
}
