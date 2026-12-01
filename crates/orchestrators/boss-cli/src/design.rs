//! `boss design` — file a design-doc packet in the shape the protocol
//! can actually process.
//!
//! WHY THIS EXISTS. David, 2026-09-02: *"Design doc failures are pretty
//! common. Makes me think we don't provide good instructions on
//! triggering a job of that protocol."* The cause runs deeper than
//! instructions: the `design-doc` workflow's `metadata_schema` is `{}`,
//! its review step declares `title`/`markdown`/`doc_path` and NOT
//! `questions` — the one field the whole protocol exists to process —
//! and a Job's metadata is never validated against a schema anywhere.
//! So a malformed draft is admitted silently and the cost lands on the
//! reviewer, who opens a design doc with nothing to answer.
//!
//! I proved it the same hour by falling in it: a packet filed with its
//! questions written as prose inside `metadata.detail` reached David's
//! queue showing zero questions. With full repo access and the
//! convention in front of me, I still got the shape wrong.
//!
//! This is the door (the `2e136a67` fix, part two). It writes the shape
//! read off a doc that renders correctly: job metadata carrying
//! `title` / `markdown` / `questions`, mirrored onto the
//! `review-design` step alongside `doc_path` and an empty
//! `resolutions`. Nobody has to know that, which is the point.
//!
//! AND THE DOOR WAS SHUT UNTIL 2026-09-04. The body it built set the
//! doc title in `metadata.title` only, and the filer requires the
//! ENVELOPE's `title` at admission — so every invocation of this verb
//! returned `422 invalid job body: missing title`, and design docs kept
//! going in as hand-built JSON POSTed straight at `/api/jobs`, which is
//! the exact failure mode the verb exists to retire. Nothing in the
//! tree exercised the call, so the omission shipped and survived; the
//! test that now closes it deserializes the body into the same
//! `boss_core::job::Job` the handler does, which asks the authoritative
//! type what it demands instead of listing the fields someone
//! remembered. `gate.rs` learned this the same way, for `tags`.
//!
//! `--no-questions` is the flag David asked for: a doc that records a
//! decision already made belongs in the system of record without
//! queuing a review. It writes `no_open_questions = "true"`, which the
//! v4 protocol's predicates route around.
//!
//! THE FLAG IS ALWAYS WRITTEN, never omitted. `boss-expr` errors on an
//! absent identifier rather than resolving it false, and the codebase's
//! own answer to that is to always write the key — `jobs.clear_waiting`
//! clears `waiting_on` to `""` rather than deleting it, "so the edge
//! guard resolves the empty string trivially". A packet that simply
//! left the flag out would stall its own review step.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::sor_client::api;

/// One open question, in the shape the tracker reads.
fn question(anchor: &str, title: &str, proposal: &str) -> Value {
    json!({ "anchor": anchor, "title": title, "proposal": proposal })
}

/// THE PACKET A DESIGN ANSWERS, read off the design — one accessor for
/// the declared `design-doc.answers` job edge this module writes.
///
/// Three callers ask three different questions of the same key and each
/// must read it the same way: `steps::design_link_check` ("does this
/// design answer THAT packet"), `gate::item_a_design_answers` ("which
/// item does a `--park-design` car close"), and the writer above. A
/// blank value is NOT an answer — the edge guard reads `''` as "no
/// claim to check" (migration 104), so a design carrying one answers
/// nothing and must read as absent rather than as an id (CLAUDE.md §9a:
/// collapse, do not pin).
pub(crate) fn answers_edge(design: &Value) -> Option<&str> {
    design
        .get("metadata")
        .and_then(|m| m.get("answers"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|a| !a.is_empty())
}

/// Parse `Qn|title|proposal` — the flag form, so a shell caller can
/// pass several without a heredoc. The pipe is deliberate: question
/// titles routinely contain commas and colons.
pub(crate) fn parse_question(raw: &str) -> Result<Value> {
    let parts: Vec<&str> = raw.splitn(3, '|').collect();
    if parts.len() != 3 {
        bail!(
            "--question wants `anchor|title|proposal`, got {raw:?}. \
             The pipe separates them because titles routinely contain \
             commas and colons."
        );
    }
    let (a, t, p) = (parts[0].trim(), parts[1].trim(), parts[2].trim());
    if a.is_empty() || t.is_empty() || p.is_empty() {
        bail!("--question needs all three of anchor, title and proposal: {raw:?}");
    }
    Ok(question(a, t, p))
}

/// Is this value a file's NAME rather than a document's text? A single
/// line (nothing after trimming but one line) that either is one token
/// ending in `.md`/`.txt` or names a file `exists` answers for. Prose
/// that merely mentions a file ("fold it into decisions.md") is several
/// words and no file, so it passes; an empty body is not a path.
/// `exists` is handed in so the shape is pinned without a filesystem.
pub(crate) fn path_shaped(text: &str, exists: impl Fn(&str) -> bool) -> bool {
    let line = text.trim();
    if line.is_empty() || line.contains('\n') {
        return false;
    }
    let one_token = !line.contains(char::is_whitespace);
    (one_token && (line.ends_with(".md") || line.ends_with(".txt"))) || exists(line)
}

/// `--markdown` takes the doc's TEXT, and the natural misreading of an
/// option whose value is a whole document is to hand it a file name.
/// The verb accepted that: two designs (11e60367, 55417146) reached
/// David's review queue with a one-line /tmp path for a body, rendered
/// on /it/design as "carried by this packet · not yet a file" followed
/// by the path, and neither could be reviewed until the packet and the
/// step's copy were rewritten by hand (backlog 1763d5af, 2026-09-18).
/// A body is prose and a path is not prose, so the path-shaped value
/// is refused at the flag, naming the door that reads a file.
pub(crate) fn body_is_prose(flag: &str, text: &str, exists: impl Fn(&str) -> bool) -> Result<()> {
    if path_shaped(text, exists) {
        bail!(
            "{flag} takes the doc body as text, and {:?} is a path, not prose — pass \
             `--markdown-file <PATH>` to read the body from that file. A design filed \
             with a path for a body reaches the reviewer with nothing to read.",
            text.trim()
        );
    }
    Ok(())
}

/// The same refusal one flag over: a question's title and proposal are
/// prose too, and a path in either reaches the reviewer as a question
/// nobody can answer.
pub(crate) fn question_is_prose(q: &Value, exists: impl Fn(&str) -> bool) -> Result<()> {
    for key in ["title", "proposal"] {
        let text = q.get(key).and_then(Value::as_str).unwrap_or("");
        if path_shaped(text, &exists) {
            bail!(
                "--question takes its {key} as text, and {text:?} is a path, not prose — write \
                 the question inline (`anchor|title|proposal`); only the doc body can come \
                 from a file, through `--markdown-file <PATH>`."
            );
        }
    }
    Ok(())
}

/// The job body, pure so the shape is pinned by tests rather than by
/// the doc comment above it.
pub(crate) fn design_job_body(
    title: &str,
    markdown: &str,
    questions: &[Value],
    no_open_questions: bool,
    answers: Option<&str>,
    owner: &str,
) -> Value {
    let mut body = json!({
        "kind": "design-doc",
        // THE ENVELOPE'S OWN TITLE, not merely metadata's. The filer
        // requires it at admission ("one line; every lens leads with
        // it") and this verb shipped without it, so `boss design`
        // answered every invocation with `422 invalid job body: missing
        // title` and design docs went in as hand-built JSON POSTed
        // straight at /api/jobs instead — repeatedly, through
        // 2026-09-04. Same string as metadata's copy, from the one
        // argument, so the card and the doc cannot disagree.
        "title": title,
        "status": "open",
        // The platform owner as the registry answers it (backlog
        // 3c23662d), or nobody for the jobs API to resolve from the
        // kind's owner_role — never a literal person.
        "owner_id": owner,
        "priority": "standard",
        "tags": ["design"],
        // No `opened_on`: the create handler injects it off its clock
        // and stamps the filing instant as `metadata.opened_at` only
        // when it does — this body's `today` silenced the stamp on
        // every design doc (dd3624a0, 2026-09-15; envelope: a7a07ffb).
        "subject": {"subject_kind": "custom", "id": "boss-platform"},
        "metadata": {
            "title": title,
            "markdown": markdown,
            "questions": questions,
            // Always present, never omitted — see the module header.
            "no_open_questions": if no_open_questions { "true" } else { "false" },
            // The lane, stamped by the one door that files designs
            // (backlog 4fd2fa99): all 86 design-docs in the 2026-09-26
            // window recorded none, so the server's `lane_of` read every
            // one as unclassified. Spelled through the shared vocabulary,
            // never as a literal.
            (boss_jobs::channels::RECORDED_KEY):
                boss_jobs::channels::InputChannel::DesignResolution.label(),
        },
    });
    // The feedback (or backlog item) this design answers, as the
    // DECLARED `design-doc.answers` job edge — ref-checked and
    // prefix-normalised at the write like ship-a-change's
    // `backlog_item`, and the link the dispatcher follows when the
    // design's review completes to complete that packet's
    // design-review (complete-feedback-design-review-on-design-
    // review-decided; the -on-design-doc-published rule is the
    // backstop for a design decided before it was live, 8f83cade).
    // Absent, not null, when there is none: the edge guard resolves a
    // present key.
    if let Some(feedback) = answers {
        body["metadata"]["answers"] = json!(feedback);
    }
    body
}

/// The question the feedback's `design-review` step is given at the
/// moment a design is filed for it. Until backlog 5f0b2661 that step
/// carried `verdict: ""` and nothing else — the design IS the question,
/// and it lived on the other packet — so it rendered as a statement,
/// and if the operator decided it first the design went unread (David,
/// bug 4f6019d7: "There is no question, just a statement"). Prose a
/// person reads, so the short id — and the design's own packet page as
/// the place to decide it, which carries its review: the question used
/// to say `/it/design`, the generic list, and on 25022367 the design it
/// named never reached that list (backlog ac141c99). The full id rides
/// only inside that path.
pub(crate) fn feedback_question(design_title: &str, design_id: &str) -> String {
    let short = &design_id[..8.min(design_id.len())];
    format!(
        "Decide design '{design_title}' ({short}) at /ux/jobs/{design_id} — answering its \
         questions there completes this step: answered as it proposes, the build goes ahead; \
         answered in other words, they are recorded here and the build waits for the design's \
         fold to state what is built."
    )
}

/// One step write this verb owes: method, path, body.
pub(crate) type StepWrite = (reqwest::Method, String, Value);

/// THE STEP MERGE DOOR, `PATCH /api/jobs/{job}/steps/{step}/metadata`:
/// the keys named are merged into what the step holds, in one
/// transaction against the row as it stands, and nothing unnamed is
/// touched.
///
/// Every step write here used to be a PUT carrying `metadata`, and the
/// step PUT REPLACES metadata wholesale (backlog e39a9d2a, the car after
/// `boss prove`, 2026-09-24). Two of the three read the step first and
/// laid their key over it — correct only if nothing wrote between the
/// read and the PUT, and the feedback's review was read BEFORE the
/// design was filed. The third, the review-step mirror, sent a fresh
/// body and deleted every key the registry materializes at admission
/// (`authority_role`, `station`, `audience`, `claimable`,
/// `metadata_defaults`) on every design filed. The item's last car makes
/// the PUT refuse a metadata body; the merge door is the form it routes
/// to, so this verb is on it first.
fn step_merge(job_id: &str, step_id: &str, md: Value) -> StepWrite {
    (
        reqwest::Method::PATCH,
        format!("/api/jobs/{job_id}/steps/{step_id}/metadata"),
        md,
    )
}

/// The status-only flip that follows a merge: a PUT carrying no
/// `metadata`, so it can drop no stored key.
fn step_flip(job_id: &str, step_id: &str) -> StepWrite {
    (
        reqwest::Method::PUT,
        format!("/api/jobs/{job_id}/steps/{step_id}"),
        json!({ "status": "completed" }),
    )
}

/// The feedback's design-review gets its question through the merge
/// door, carrying `question` alone — so `authority_role`, which keeps
/// the step gated, and every other key it holds stay as they are.
pub(crate) fn feedback_question_write(
    feedback: &str,
    review_step: &str,
    design_title: &str,
    design_id: &str,
) -> StepWrite {
    step_merge(
        feedback,
        review_step,
        json!({ "question": feedback_question(design_title, design_id) }),
    )
}

/// Where a packet stands on its design route, as `--answers` needs it:
/// the `design-review` step the question goes onto, and the
/// `draft-design` step this verb completes when the route has one.
///
/// `review` is `None` when the packet HAS a design route but none of
/// it is open — decided already, or triaged somewhere else. The edge
/// is still written; nothing is completed; `records_only` carries the
/// sentence the verb prints saying so (design c0d2787a q2).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DesignRoute {
    pub review: Option<Value>,
    pub draft: Option<Value>,
    /// Why this route completes nothing, when it completes nothing.
    pub records_only: Option<String>,
}

fn step_by_slug<'a>(packet: &'a Value, slug: &str) -> Option<&'a Value> {
    packet
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))
}

fn is_open(step: &Value) -> bool {
    matches!(
        step.get("status").and_then(Value::as_str),
        Some("ready" | "active")
    )
}

/// Can a design be filed against this packet, and what does the verb
/// then write? Pure, so the shapes it must accept are pinned.
///
/// RECORDING IS NOT COMPLETING (design c0d2787a, answered
/// 2026-09-21). This used to refuse whenever the target had no OPEN
/// design route — "a design filed against it would complete nothing
/// when it closes" — which declined to record a TRUE FACT because a
/// side effect would not fire. The loss is larger than the no-op it
/// prevented: the author then writes the relationship into freeform
/// metadata, where nothing resolves it, nothing ref-checks it and
/// nothing can query it. Measured the day this changed: four
/// different ad-hoc spellings in one session, beside one declared
/// edge that was refused.
///
/// So the edge is written whenever the packet is the KIND of thing a
/// design decides, and the verb says plainly what it will and will
/// not cause. The refusal that remains is a different claim — that
/// `answers` does not apply at all — and it now names the relation
/// that does.
///
/// Two protocol versions are live at once (in-flight packets keep
/// theirs). Before f90ca046, routing to `design` opened
/// `design-review` directly, so an OPEN review is the whole test.
/// Since it, the route opens the executor's `draft-design` and the
/// review is `ready_when = steps.draft-design.done` — so an open
/// DRAFT is the other way in, and the verb completes it with the
/// design's id after filing. Neither open is a refusal that names the
/// fix: triage the packet to `design`, or it was already decided.
pub(crate) fn answerable(packet: &Value) -> std::result::Result<DesignRoute, String> {
    let short = packet
        .get("id")
        .and_then(Value::as_str)
        .map(|id| &id[..8.min(id.len())])
        .unwrap_or("?");
    let kind = packet.get("kind").and_then(Value::as_str).unwrap_or("?");
    let review = step_by_slug(packet, "design-review").ok_or_else(|| {
        format!(
            "packet {short} ({kind}) has no design-review step, so `answers` does not apply \
             to it — only a user-feedback or backlog-item can be DECIDED by a design. If \
             that packet merely brought this design about, that is the `occasioned_by` \
             relation: set it in the design's metadata, where it is declared, resolved and \
             queryable"
        )
    })?;
    if is_open(review) {
        return Ok(DesignRoute {
            review: Some(review.clone()),
            draft: None,
            records_only: None,
        });
    }
    let draft = step_by_slug(packet, "draft-design");
    if let Some(draft) = draft.filter(|d| is_open(d)) {
        return Ok(DesignRoute {
            review: Some(review.clone()),
            draft: Some(draft.clone()),
            records_only: None,
        });
    }
    let status = review.get("status").and_then(Value::as_str).unwrap_or("?");
    let draft_status = draft
        .and_then(|d| d.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("absent");
    Ok(DesignRoute {
        review: None,
        draft: None,
        records_only: Some(format!(
            "packet {short}'s design-review is {status} and its draft-design is \
             {draft_status}, so nothing on it is waiting for this design: the edge is \
             recorded and NO step will be completed when the design is decided. If you \
             meant to put the decision in front of someone, triage {short} to `design` \
             first"
        )),
    })
}

/// The draft-design completion, in order: `design_id` through the merge
/// door, then the status-only flip. Merge FIRST — a step's
/// required-at-done fields are judged when it flips to completed.
/// The draft disposition that says the design filed for it asks no
/// question (backlog ac141c99). The answered packet's `design-review`
/// reads its negative and `build` its positive, so a design that records
/// its decisions sends no one a decision with nothing in it.
pub(crate) const RECORDED: &str = "recorded";

/// Is this draft completed `recorded`? Only for a design that asks no
/// question, and only onto a draft whose contract declares the value:
/// a packet pinned to an earlier version refuses it at completion, and
/// that would leave the draft open behind a design already filed. Read
/// off the step's own `fields`, which the jobs API serves beside it.
pub(crate) fn draft_records(draft: &Value, no_questions: bool) -> bool {
    no_questions
        && draft
            .get("fields")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|f| f.get("name").and_then(Value::as_str) == Some("disposition"))
            .filter_map(|f| f.get("field_type").and_then(Value::as_str))
            .any(|t| t.split('|').any(|v| v.trim() == RECORDED))
}

pub(crate) fn draft_done_writes(
    feedback: &str,
    draft_step: &str,
    design_id: &str,
    recorded: bool,
) -> [StepWrite; 2] {
    // NULL, the merge door's delete, when not recorded: the merge keeps
    // every key it omits, so a `recorded` an earlier attempt left on the
    // open draft would stand beside this design and open the build on
    // questions nobody has decided (backlog 52eb2526, review 9c1fa178).
    let disposition = recorded.then_some(RECORDED);
    let md = json!({ "design_id": design_id, "disposition": disposition });
    [
        step_merge(feedback, draft_step, md),
        step_flip(feedback, draft_step),
    ]
}

/// The questions mirrored onto the filed design's own `review-design`
/// step, through the merge door (see [`step_merge`] for why) — with the
/// exhibits, when the design carries any, in the same write, so the
/// merge door judges each question's bindings against the exhibits
/// landing beside it.
pub(crate) fn review_mirror_write(
    design: &str,
    review_step: &str,
    body: &Value,
    doc_path: &str,
    exhibits: &[Value],
) -> StepWrite {
    let mut md = review_step_metadata(body, doc_path);
    // ON THE STEP ONLY. An exhibit is up to 256 KB, and the step is
    // where the review reads it and where completion freezes it; a
    // second copy on the job would be a copy nothing reviews and every
    // job listing carries. Absent, not `[]`, when there are none, so a
    // design without exhibits mirrors exactly what it always did.
    if !exhibits.is_empty() {
        md["exhibits"] = json!(exhibits);
    }
    step_merge(design, review_step, md)
}

/// The review step's own copy. The tracker reads the STEP, so a doc
/// whose questions live only on the Job renders empty — which is
/// exactly how this defect presented.
pub(crate) fn review_step_metadata(body: &Value, doc_path: &str) -> Value {
    let md = body.get("metadata").cloned().unwrap_or_else(|| json!({}));
    json!({
        "title": md.get("title").cloned().unwrap_or(Value::Null),
        "markdown": md.get("markdown").cloned().unwrap_or(Value::Null),
        "questions": md.get("questions").cloned().unwrap_or_else(|| json!([])),
        "doc_path": doc_path,
        "resolutions": [],
    })
}

/// The inline bound on one exhibit's html, in UTF-8 bytes: design
/// 26a89f11's 256 KB. The protocol states it as the design-doc review
/// step's `item_value_max_bytes` on `exhibits` and the merge door holds
/// it; this copy exists because the verb refuses BEFORE it files, which
/// is before any registry is read — so it is pinned equal to the bundle
/// file by `the_verbs_inline_bound_is_the_protocols` (CLAUDE.md §9a).
pub(crate) const EXHIBIT_INLINE_MAX_BYTES: u64 = 256 * 1024;

/// One `--exhibit`, read and judged before anything is filed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Exhibit {
    /// Within the inline bound: `{anchor, title, html}`, ready to ride
    /// the review step as it is.
    Inline(Value),
    /// Over it (design 26a89f11's file_refs arm): attached to the review
    /// step in the file store once the packet exists, and carried as
    /// `{anchor, title, file_ref, sha256, size_bytes}` — see
    /// [`carry_exhibits`].
    Attach {
        anchor: String,
        title: String,
        path: PathBuf,
    },
}

impl Exhibit {
    pub(crate) fn anchor(&self) -> &str {
        match self {
            Exhibit::Inline(v) => v.get("anchor").and_then(Value::as_str).unwrap_or(""),
            Exhibit::Attach { anchor, .. } => anchor,
        }
    }
}

/// `anchor|title|path.html` — one `--exhibit`. The file is read as
/// BYTES by `read` (the filesystem in production, a closure in the
/// tests), with no shell between the file and the record: a byte a
/// shell re-encodes is a byte the review no longer shows as authored.
/// Refused, naming the flag: a partial triple, an unreadable, empty or
/// non-UTF-8 file, and one the file store could not take either (over
/// [`crate::attach::largest_file`]). Within [`EXHIBIT_INLINE_MAX_BYTES`]
/// it rides inline; above it, it is attached after filing.
pub(crate) fn read_exhibit(
    raw: &str,
    read: impl Fn(&Path) -> std::io::Result<Vec<u8>>,
) -> Result<Exhibit> {
    let parts: Vec<&str> = raw.splitn(3, '|').map(str::trim).collect();
    let [anchor, title, path] = parts[..] else {
        bail!("--exhibit wants `anchor|title|path.html`, got {raw:?}");
    };
    if anchor.is_empty() || title.is_empty() || path.is_empty() {
        bail!("--exhibit needs all three of anchor, title and path: {raw:?}");
    }
    let bytes =
        read(Path::new(path)).with_context(|| format!("--exhibit {anchor}: reading {path}"))?;
    if bytes.is_empty() {
        bail!("--exhibit {anchor}: {path} is empty — an exhibit with nothing in it shows nothing");
    }
    let size = bytes.len() as u64;
    let largest = crate::attach::largest_file();
    if size > largest {
        bail!(
            "--exhibit {anchor}: {path} is {size} bytes. An exhibit rides inline up to \
             {EXHIBIT_INLINE_MAX_BYTES} bytes and is attached to the file store above that, \
             which takes a file of at most {largest} bytes (design 26a89f11) — make the \
             rendering smaller, or split it into two exhibits. {}",
            crate::attach::limit_sentence()
        );
    }
    let html = String::from_utf8(bytes).map_err(|_| {
        anyhow::anyhow!(
            "--exhibit {anchor}: {path} is not UTF-8 text — an exhibit is an HTML document, \
             rendered from its text"
        )
    })?;
    if size > EXHIBIT_INLINE_MAX_BYTES {
        return Ok(Exhibit::Attach {
            anchor: anchor.to_string(),
            title: title.to_string(),
            path: PathBuf::from(path),
        });
    }
    Ok(Exhibit::Inline(
        json!({ "anchor": anchor, "title": title, "html": html }),
    ))
}

/// The exhibits as the review step carries them: inline ones as they
/// are, and each [`Exhibit::Attach`] attached to `target` (the filed
/// design's review step) through the `boss attach` path — which reads
/// the file back by id and refuses unless the bytes on disk, the row's
/// sha256 and the bytes read back are one digest — and carried as its
/// `file_ref` with the sha256 and size that read-back CONFIRMED: the
/// receipt copied, not retyped. The review surface checks what it
/// fetches against that sha256 before it renders anything.
pub(crate) async fn carry_exhibits(
    http: &crate::machine_http::MachineClient,
    content_base: &str,
    target: &crate::attach::Target,
    exhibits: &[Exhibit],
    signature: crate::identity::Signature,
) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(exhibits.len());
    for e in exhibits {
        match e {
            Exhibit::Inline(v) => out.push(v.clone()),
            Exhibit::Attach {
                anchor,
                title,
                path,
            } => {
                let a =
                    crate::attach::attach_at(http, content_base, target, path, signature.clone())
                        .await
                        .with_context(|| {
                            format!("--exhibit {anchor}: attaching {}", path.display())
                        })?;
                out.push(json!({
                    "anchor": anchor,
                    "title": title,
                    "file_ref": a.file_id,
                    "sha256": a.sha256,
                    "size_bytes": a.size_bytes,
                }));
            }
        }
    }
    Ok(out)
}

/// Apply every `--bind Q|E`: exhibit anchor E joins question Q's
/// `exhibits` list — the element key the protocol's `binds = "exhibits"`
/// names. Refused before filing, naming the anchor: a question or an
/// exhibit this design does not carry, and an exhibit anchor used twice
/// (the merge door refuses both; refusing here keeps a half-filed
/// packet from existing). Questions nothing binds carry no key.
pub(crate) fn bind_exhibits(
    questions: &[Value],
    exhibits: &[Value],
    binds: &[String],
) -> Result<Vec<Value>> {
    let anchor = |v: &Value| {
        v.get("anchor")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let carried: Vec<String> = exhibits.iter().map(anchor).collect();
    if let Some(dup) = carried
        .iter()
        .enumerate()
        .find(|(i, a)| carried[..*i].contains(a))
        .map(|(_, a)| a)
    {
        bail!("--exhibit anchor {dup} is used twice — an anchor names one exhibit");
    }
    let mut out = questions.to_vec();
    for raw in binds {
        let (q, e) = raw
            .split_once('|')
            .map(|(q, e)| (q.trim(), e.trim()))
            .filter(|(q, e)| !q.is_empty() && !e.is_empty())
            .with_context(|| format!("--bind wants `question|exhibit` anchors, got {raw:?}"))?;
        if !carried.iter().any(|a| a == e) {
            bail!(
                "--bind {raw:?}: this design carries no exhibit {e} (it carries: {}) — attach it \
                 with --exhibit {e}|title|path.html",
                if carried.is_empty() {
                    "none".to_string()
                } else {
                    carried.join(", ")
                }
            );
        }
        let question = out
            .iter_mut()
            .find(|v| anchor(v) == q)
            .with_context(|| format!("--bind {raw:?}: this design asks no question {q}"))?;
        let list = question
            .as_object_mut()
            .context("a question is an object")?
            .entry("exhibits")
            .or_insert_with(|| json!([]));
        if let Some(items) = list.as_array_mut()
            && !items.iter().any(|v| v.as_str() == Some(e))
        {
            items.push(json!(e));
        }
    }
    Ok(out)
}

/// What a design may still ASK David, in the words the drafting
/// procedures use (backlog 4f71e608; the Workflow rows' copies are
/// pinned by boss-jobs' the_author_decides_from_the_company_frame.rs).
/// Everything else the author decides from the company frame.
const ESCALATE_ONLY: &str = "strategy or priority trade-offs, trust and security boundaries, \
                             credentials, money, and brand or voice";

#[allow(clippy::too_many_arguments)]
pub async fn run(
    title: String,
    markdown: String,
    markdown_file: Option<PathBuf>,
    questions: Vec<String>,
    no_questions: bool,
    doc_path: Option<String>,
    answers: Option<String>,
    exhibits: Vec<String>,
    binds: Vec<String>,
) -> Result<()> {
    // Refuse before filing, not after: a doc with neither questions nor
    // the flag is the exact packet this verb exists to stop reaching a
    // reviewer.
    if questions.is_empty() && !no_questions {
        bail!(
            "a design doc needs open questions, or --no-questions if it records a \
             decision already made.\n\n\
             Pass questions as `--question 'Q1|title|proposal'` (repeatable). A doc \
             with neither reaches the reviewer with nothing to answer, which is the \
             failure this verb exists to prevent.\n\n\
             A question is for David, and only for {ESCALATE_ONLY}. Every other \
             choice, decide from the company frame (one person plus agents; a hosting \
             business on the open-source release; our instance runs only the modules \
             it uses; the demo tenant's leftovers cleared out, then cleaned up), write it into \
             the markdown with its reason, and file with --no-questions when none are \
             left (backlog 4f71e608)."
        );
    }
    // The body: read from the file named, or the text given — and a
    // path handed to the text flag is refused here, before anything is
    // filed (backlog 1763d5af). clap keeps the two flags exclusive.
    let is_file = |p: &str| Path::new(p).is_file();
    let markdown = match markdown_file {
        Some(path) => std::fs::read_to_string(&path)
            .with_context(|| format!("--markdown-file: reading {}", path.display()))?,
        None => {
            body_is_prose("--markdown", &markdown, is_file)?;
            markdown
        }
    };
    let parsed = questions
        .iter()
        .map(|q| parse_question(q).and_then(|q| question_is_prose(&q, is_file).map(|()| q)))
        .collect::<Result<Vec<_>>>()?;
    // EXHIBITS (design 26a89f11): read and bound-checked, and every
    // `--bind` resolved, BEFORE anything is filed. They ride the review
    // step, which a --no-questions doc never queues, so nothing would
    // ever render one there — refused rather than recorded unseen.
    if no_questions && !exhibits.is_empty() {
        bail!(
            "--exhibit rides the review step, and --no-questions queues no review, so nothing \
             would render it. File the design with its questions, or without --exhibit."
        );
    }
    let exhibits = exhibits
        .iter()
        .map(|raw| read_exhibit(raw, |p| std::fs::read(p)))
        .collect::<Result<Vec<_>>>()?;
    let anchors: Vec<Value> = exhibits
        .iter()
        .map(|e| json!({ "anchor": e.anchor() }))
        .collect();
    let parsed = bind_exhibits(&parsed, &anchors, &binds)?;
    // An exhibit over the inline bound is ATTACHED after filing, and an
    // attachment is a write of its own: an unnamed one is refused here,
    // before the packet exists, rather than after it is half-built.
    let attach_signature = crate::identity::signature_for(
        &reqwest::Method::POST,
        "/api/files",
        crate::identity::caller(),
    );
    if exhibits.iter().any(|e| matches!(e, Exhibit::Attach { .. }))
        && let crate::identity::Signature::Refused(msg) = &attach_signature
    {
        bail!("{msg}");
    }
    let http = crate::sor_client::machine_client()?;

    // `--answers`: the feedback (or backlog item) this design decides.
    // Read BEFORE filing — the edge needs the full id, and the packet
    // must be on its design route (`answerable`); a design filed for a
    // packet nobody routed to design would carry an edge the close
    // rule can act on nothing with. Refusing here keeps the filer on
    // the line, where the fix is one triage away.
    let answered = match answers.as_deref() {
        Some(given) => {
            let id = crate::job::fetch_and_resolve(&http, given).await?;
            let packet = api(
                &http,
                reqwest::Method::GET,
                &format!("/api/jobs/{id}"),
                None,
            )
            .await?
            .with_context(|| format!("--answers: reading packet {id}"))?;
            let route = answerable(&packet).map_err(|e| anyhow::anyhow!("--answers: {e}"))?;
            Some((id, route))
        }
        None => None,
    };

    let owner = crate::owner::for_filing_at(&crate::sor_client::resolve_jobs_base(None)?).await;
    let body = design_job_body(
        &title,
        &markdown,
        &parsed,
        no_questions,
        answered.as_ref().map(|(id, _)| id.as_str()),
        &owner,
    );
    let created = api(
        &http,
        reqwest::Method::POST,
        "/api/jobs",
        Some(body.clone()),
    )
    .await
    .context("filing the design-doc packet")?;
    let id = created
        .as_ref()
        .and_then(|c| c.get("data").unwrap_or(c).get("id"))
        .and_then(Value::as_str)
        .context("jobs api returned no id for the new design doc")?
        .to_string();
    let short = &id[..8.min(id.len())];

    // The other half of the link: the answered packet's design-review
    // step gets a real question, naming this design. The edge on the
    // design is what the close rule follows; this is what the person
    // assigned that step reads. Through the step merge door, so the
    // step's own keys are untouched (e39a9d2a).
    if let Some((feedback, route)) = &answered {
        // RECORDED, BUT COMPLETING NOTHING. The edge went onto the
        // design at filing, which is the fact; there is no open step
        // to put a question on, so say what that means and stop —
        // loud and recorded beats silent and absent (c0d2787a q2).
        if let Some(why) = &route.records_only {
            println!(
                "boss design: {short} records `answers` {} — {why}",
                &feedback[..8]
            );
        } else if let Some(review) = &route.review {
            // A design that asks no question is RECORDED on a draft that
            // declares it (ac141c99): the review below is then skipped by
            // the packet's own route, so no question is written onto a
            // step no one will ever be handed.
            let recorded = route
                .draft
                .as_ref()
                .is_some_and(|d| draft_records(d, no_questions));
            if !recorded {
                let sid = review
                    .get("id")
                    .and_then(Value::as_str)
                    .context("the answered packet's design-review step has no id")?;
                let (method, path, md) = feedback_question_write(feedback, sid, &title, &id);
                api(&http, method, &path, Some(md)).await.with_context(|| {
                    format!(
                        "writing the question onto {}'s design-review (the design {short} is \
                         filed and carries the edge; only the question is missing)",
                        &feedback[..8]
                    )
                })?;
            }
            // The draft step is done BY THIS VERB, carrying the id it just
            // got back (f90ca046): the record is copied from the filing,
            // never retyped, and completing it is what opens the review —
            // which by now already asks its question, so it is never ready
            // and empty — or, recorded, what opens the build.
            if let Some(draft) = &route.draft {
                let did = draft
                    .get("id")
                    .and_then(Value::as_str)
                    .context("the answered packet's draft-design step has no id")?;
                for (method, path, body) in draft_done_writes(feedback, did, &id, recorded) {
                    api(&http, method, &path, Some(body))
                        .await
                        .with_context(|| {
                            format!(
                                "completing {}'s draft-design with design_id {short} (the design \
                                 is filed, the edge and the question are written; only the \
                                 draft's record is missing)",
                                &feedback[..8]
                            )
                        })?;
                }
            }
            if recorded {
                println!(
                    "boss design: {short} answers {} — it asks no question, so the draft is \
                     recorded `{RECORDED}`: no review opens for anyone, and the build goes \
                     ahead as the design decides",
                    &feedback[..8]
                );
            } else {
                println!(
                    "boss design: {short} answers {} — its design-review now asks for this \
                     design at /ux/jobs/{id}, and deciding the design completes it",
                    &feedback[..8]
                );
                // Said, not hidden: a packet pinned to a version before
                // ac141c99 cannot take `recorded`, so its review opens
                // for a person on a design with nothing to decide, and
                // closes when this design's fold publishes it.
                if no_questions {
                    println!(
                        "boss design: {}'s draft declares no `{RECORDED}` (an earlier version), \
                         so its design-review opens for a person and closes when {short} is \
                         folded",
                        &feedback[..8]
                    );
                }
            }
        }
    }

    if no_questions {
        println!("boss design: {short} filed — no open questions, no review queued");
        return Ok(());
    }

    // Mirror onto the review step, which is what the tracker reads.
    let job = api(
        &http,
        reqwest::Method::GET,
        &format!("/api/jobs/{id}"),
        None,
    )
    .await?
    .context("re-reading the filed design doc")?;
    let sid = job
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|s| s.get("kind").and_then(Value::as_str) == Some("review-design"))
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .context("the filed doc has no review-design step")?
        .to_string();
    // Exhibits over the inline bound are attached to THAT step — the
    // one whose completion freezes the record that names them — before
    // the mirror write, so the questions' bindings and every exhibit
    // land in one write the merge door judges together.
    let exhibits = if exhibits.iter().any(|e| matches!(e, Exhibit::Attach { .. })) {
        let content = crate::tenant_publish::service_on_door(
            &crate::sor_client::resolve_jobs_base(None)?,
            "content",
        )?;
        let target = crate::attach::Target {
            kind: "step",
            id: sid.clone(),
            label: format!("the review step of design {short}"),
        };
        carry_exhibits(&http, &content, &target, &exhibits, attach_signature)
            .await
            .with_context(|| {
                format!(
                    "attaching exhibits to the review step (the design {short} is filed; its \
                     review step carries no questions yet)"
                )
            })?
    } else {
        exhibits
            .iter()
            .filter_map(|e| match e {
                Exhibit::Inline(v) => Some(v.clone()),
                Exhibit::Attach { .. } => None,
            })
            .collect()
    };
    let (method, path, step_md) = review_mirror_write(
        &id,
        &sid,
        &body,
        doc_path.as_deref().unwrap_or(""),
        &exhibits,
    );
    api(&http, method, &path, Some(step_md))
        .await
        .context("writing the questions onto the review step")?;

    println!(
        "boss design: {short} filed with {} open question(s) — review queued",
        parsed.len()
    );
    // Each exhibit named the way a terminal lists one — anchor, title,
    // size, hash — since a terminal cannot render it (design 26a89f11).
    for e in &exhibits {
        println!("  exhibit {}", crate::brief::exhibit_line(e));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The flag is written on EVERY doc, both ways. boss-expr errors on
    /// an absent identifier, so a packet that omitted it would stall its
    /// own review step — the trap the module header records.
    #[test]
    fn the_flag_is_always_present() {
        let with = design_job_body("t", "m", &[], true, None, "emp-owner");
        let without = design_job_body("t", "m", &[], false, None, "emp-owner");
        assert_eq!(with["metadata"]["no_open_questions"], json!("true"));
        assert_eq!(without["metadata"]["no_open_questions"], json!("false"));
    }

    /// The tracker reads the STEP, so the questions must be mirrored
    /// there — a doc carrying them only on the Job renders empty, which
    /// is exactly how this defect presented on 2026-09-02.
    #[test]
    fn the_review_step_carries_the_questions_too() {
        let q = vec![question("Q1", "which brick first?", "the cheap one")];
        let body = design_job_body("t", "# doc", &q, false, None, "emp-owner");
        let step = review_step_metadata(&body, "docs/design/x.md");
        assert_eq!(step["questions"].as_array().map(Vec::len), Some(1));
        assert_eq!(step["questions"][0]["anchor"], json!("Q1"));
        assert_eq!(step["markdown"], json!("# doc"));
        assert_eq!(step["doc_path"], json!("docs/design/x.md"));
        assert!(step["resolutions"].as_array().is_some_and(Vec::is_empty));
    }

    /// THE TEST THAT WOULD HAVE CAUGHT THE BUG THAT MADE THE VERB
    /// UNUSABLE.
    ///
    /// `boss design` 422'd on every invocation — `invalid job body:
    /// missing 'title' (one line; every lens leads with it)` — because
    /// the body carried the doc title in `metadata.title` and nowhere
    /// else, while the filer requires the ENVELOPE's `title` at
    /// admission. So the sanctioned door for filing a design doc could
    /// not file one, and docs went in as hand-built JSON POSTed
    /// straight at `/api/jobs` instead — repeatedly, through
    /// 2026-09-04. A door that 422s is not a door.
    ///
    /// The two tests above pin the fields I already knew to look for,
    /// which is exactly the blind spot that shipped: `title` was not
    /// one of them. `POST /api/jobs` deserializes the body into
    /// `boss_core::job::Job` and rejects what will not, so running that
    /// same deserialization here asks the authoritative type what it
    /// demands rather than asking my memory. `gate.rs` carries the same
    /// pin for the same reason (its verb shipped unable to file too,
    /// for want of `tags`); this crate now has it on both bodies.
    ///
    /// `opened_on` is injected by the handler before it deserializes
    /// (the body leaves it to the clock, dd3624a0), so injecting it
    /// here reproduces what the type actually sees — as gate.rs does.
    #[test]
    fn the_body_deserializes_into_the_job_type_the_api_parses_it_as() {
        let body = as_the_handler_sees_it(design_job_body(
            "the doc",
            "# body",
            &[],
            true,
            None,
            "emp-owner",
        ));
        let job: boss_core::job::Job = serde_json::from_value(body).expect(
            "design body must deserialize into Job — this is verbatim what the API does before \
             it admits the packet",
        );
        assert_eq!(job.kind, "design-doc");
        assert_eq!(job.title, "the doc");
        assert_eq!(job.owner_id, "emp-owner", "the owner is the one handed in");
    }

    /// The create handler injects `opened_on` off its clock before it
    /// deserializes the body (boss-jobs http/jobs.rs); a test that asks
    /// `Job` what it admits has to do the same.
    fn as_the_handler_sees_it(mut body: Value) -> Value {
        body.as_object_mut()
            .expect("body is an object")
            .insert("opened_on".into(), json!("2026-09-15"));
        body
    }

    /// The create handler stamps `metadata.opened_at` — the precise
    /// filing instant behind the one-day `opened_on` — ONLY when its
    /// clock owns the date, i.e. when the body carries no `opened_on`
    /// (boss-jobs http/jobs.rs). This body sent `now.date_naive()`, so
    /// no design doc had a filing instant (measured 2026-09-15: the
    /// three newest design-docs all lacked `opened_at` while every
    /// pr-train beside them carried one; backlog dd3624a0). `boss
    /// design` files today's doc, never a backdated one.
    #[test]
    fn the_design_body_leaves_the_open_date_to_the_api_clock() {
        let body = design_job_body("t", "m", &[], true, None, "emp-owner");
        assert!(
            body.get("opened_on").is_none(),
            "`opened_on` must be left to the create handler's clock, \
             or the packet gets no `opened_at`: {body}"
        );
    }

    /// The title is written TWICE by design — once on the envelope
    /// (what every lens leads with) and once in metadata, which is
    /// where the tracker and the review step read it. Two copies of one
    /// fact, so they are pinned equal here and written from the single
    /// argument: a doc whose card says one thing and whose body says
    /// another is the drift this costs nothing to prevent.
    #[test]
    fn the_envelope_title_and_the_tracker_title_are_the_same_string() {
        let body = design_job_body(
            "stations hold, they do not drop",
            "# doc",
            &[],
            true,
            None,
            "emp-owner",
        );
        assert_eq!(body["title"], json!("stations hold, they do not drop"));
        assert_eq!(body["title"], body["metadata"]["title"]);
        assert_eq!(
            review_step_metadata(&body, "docs/design/x.md")["title"],
            body["title"]
        );
    }

    /// `anchor|title|proposal`, and a partial one is refused rather than
    /// filed half-formed.
    #[test]
    fn a_question_needs_all_three_parts() {
        let ok = parse_question("Q1 | first brick? | ship the cheap one").unwrap();
        assert_eq!(ok["anchor"], json!("Q1"));
        assert_eq!(ok["title"], json!("first brick?"));
        assert_eq!(ok["proposal"], json!("ship the cheap one"));
        // A proposal may contain pipes; only the first two split.
        let piped = parse_question("Q2|title|a || b").unwrap();
        assert_eq!(piped["proposal"], json!("a || b"));
        for bad in ["Q1|only-two", "|title|proposal", "Q1||proposal"] {
            assert!(parse_question(bad).is_err(), "should refuse {bad:?}");
        }
    }

    /// `--answers <feedback>` (backlog 5f0b2661). The design names the
    /// feedback it answers as `metadata.answers` — a DECLARED job edge
    /// on `design-doc`, ref-checked at the write like ship-a-change's
    /// `backlog_item` — never as prose. Until now the only link was
    /// `metadata.design_packet`, a string an operator typed onto the
    /// feedback, which nothing read: the design was decided at
    /// /it/design and the feedback's own design-review step stayed
    /// open, an empty second decision for the same person (David's bug
    /// 4f6019d7, 2026-09-15). ABSENT when not given, not null: the edge
    /// guard treats a present key as a reference to resolve.
    #[test]
    fn answers_rides_as_the_declared_edge_and_is_absent_otherwise() {
        const FEEDBACK: &str = "61366e5a-d15f-472c-a667-f4cc007ef8f8";
        let with = design_job_body("t", "m", &[], false, Some(FEEDBACK), "emp-owner");
        assert_eq!(with["metadata"]["answers"], json!(FEEDBACK));
        let without = design_job_body("t", "m", &[], false, None, "emp-owner");
        assert!(
            without["metadata"].get("answers").is_none(),
            "a design that answers nothing carries no edge key at all"
        );
        // Still the body the API admits.
        let job: boss_core::job::Job =
            serde_json::from_value(as_the_handler_sees_it(with)).expect("deserializes");
        assert_eq!(job.metadata["answers"], json!(FEEDBACK));
    }

    /// THE DESIGN DOOR STAMPS ITS LANE (backlog 4fd2fa99). Measured in
    /// the 1eea4554 window (2026-09-26), all 86 design-docs recorded no
    /// `input_channel`, so the server's one rule (`lane_of`) read every
    /// one as unclassified though this door knows exactly what it files.
    /// The stamp is read back through that same rule, so a label this
    /// door spells and the server cannot read fails here, not on a board.
    #[test]
    fn a_design_is_filed_in_the_design_resolution_lane() {
        for answers in [None, Some("61366e5a-d15f-472c-a667-f4cc007ef8f8")] {
            let body = design_job_body("t", "m", &[], false, answers, "emp-owner");
            let read = boss_jobs::channels::lane_of(&body["metadata"]);
            assert_eq!(read.lane, "design-resolution", "{answers:?}");
            assert_eq!(
                read.basis,
                boss_jobs::channels::LaneBasis::Recorded,
                "{answers:?}"
            );
        }
    }

    /// The feedback's design-review step is an `answer-question` with
    /// no question — the design IS the question, and it lives on the
    /// other packet. So the verb writes a real one, naming the design
    /// and saying what deciding it does. The step's own keys survive
    /// because the question goes through the step MERGE door carrying
    /// `question` alone (backlog e39a9d2a): nothing else is named, so
    /// nothing else — `authority_role`, `verdict`, the keys the registry
    /// materialized — can be dropped.
    #[test]
    fn the_feedbacks_design_review_gets_a_real_question_through_the_merge_door() {
        let (method, path, md) = feedback_question_write(
            "61366e5a-d15f-472c-a667-f4cc007ef8f8",
            "s-review",
            "A car lands where its change goes live",
            "c6bd173e-3dc9-426f-8fff-866a3b2a6117",
        );
        assert_eq!(method, reqwest::Method::PATCH);
        assert_eq!(
            path,
            "/api/jobs/61366e5a-d15f-472c-a667-f4cc007ef8f8/steps/s-review/metadata"
        );
        assert_eq!(
            md.as_object()
                .map(|m| m.keys().cloned().collect::<Vec<_>>()),
            Some(vec!["question".to_string()]),
            "the merge names only the key it adds: {md}"
        );
        let q = md["question"].as_str().expect("a question is written");
        assert!(
            q.contains("A car lands where its change goes live") && q.contains("c6bd173e"),
            "the question names the design by title and short id: {q}"
        );
        assert!(
            q.contains("completes this step"),
            "and says that deciding the design is what completes it: {q}"
        );
        // WHERE to decide it is the design's own packet page, which
        // carries its review — never the generic list (backlog
        // ac141c99: "Decide design 195276f0 at /it/design" sent David to
        // a station the design never reached). The full id rides only
        // inside the path, which a person follows rather than reads.
        assert!(
            q.contains("/ux/jobs/c6bd173e-3dc9-426f-8fff-866a3b2a6117 "),
            "the question names the design's own page: {q}"
        );
        assert!(
            !q.contains("/it/design"),
            "and not the generic design list: {q}"
        );
        assert_eq!(
            q.matches("c6bd173e-3dc9").count(),
            1,
            "the full id appears once, in the path; the prose names the short one: {q}"
        );
    }

    /// A draft is RECORDED — `disposition = "recorded"` — only when the
    /// design asks no question AND the answered packet's draft declares
    /// the value (backlog ac141c99). A packet pinned to a version before
    /// it would refuse the value at completion, which would leave the
    /// filed design's draft open; so an undeclared draft is completed
    /// exactly as before, and the verb says what that means.
    #[test]
    fn a_draft_is_recorded_only_for_a_design_with_no_questions_on_a_draft_that_declares_it() {
        let declares = json!({ "id": "s-draft", "fields": [
            { "name": "design_id", "field_type": "string", "required": true },
            { "name": "disposition", "field_type": "duplicate|filed|recorded", "required": false },
        ]});
        let earlier = json!({ "id": "s-draft", "fields": [
            { "name": "design_id", "field_type": "string", "required": true },
            { "name": "disposition", "field_type": "duplicate|filed", "required": false },
        ]});
        let bare = json!({ "id": "s-draft" });
        assert!(draft_records(&declares, true));
        assert!(
            !draft_records(&declares, false),
            "a design with questions is reviewed"
        );
        assert!(
            !draft_records(&earlier, true),
            "an earlier version cannot take it"
        );
        assert!(
            !draft_records(&bare, true),
            "a step with no contract cannot either"
        );
    }

    /// The value the verb writes is the value the protocol reads: every
    /// bundled Workflow with a design route declares it on its draft
    /// (CLAUDE.md 9a — a fact that lives twice gets an equality test).
    #[test]
    fn every_bundled_draft_declares_the_recorded_disposition_the_verb_writes() {
        let bundle =
            boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
                .expect("the platform bundle parses");
        let drafts: Vec<_> = bundle
            .iter()
            .filter_map(|w| {
                w.steps
                    .iter()
                    .find(|s| s.title == "draft-design")
                    .map(|s| (w.kind.clone(), s))
            })
            .collect();
        assert!(
            drafts.len() >= 2,
            "backlog-item and user-feedback both carry a design route"
        );
        for (kind, draft) in drafts {
            let step = json!({ "fields": draft.fields });
            assert!(
                draft_records(&step, true),
                "{kind}.draft-design must declare disposition `{RECORDED}`: {:#?}",
                draft.fields
            );
        }
    }

    fn packet(steps: Vec<Value>) -> Value {
        json!({
            "id": "54f0ab33-335e-46a7-a49f-d9afd3107d54",
            "kind": "user-feedback",
            "steps": steps,
        })
    }

    fn step(slug: &str, status: &str) -> Value {
        json!({ "id": format!("s-{slug}"), "spec_slug": slug, "status": status,
                "metadata": { "authority_role": "platform-admin" } })
    }

    /// Backlog f90ca046: the design route opens the executor's draft
    /// first, and the review waits on it. The verb must take BOTH
    /// shapes — a packet in flight under the version before (review
    /// open, no draft step at all) and one under it (draft open,
    /// review pending) — and in the second complete the draft. What
    /// it refuses is a packet on neither: not routed to design, or
    /// already decided.
    #[test]
    fn a_packet_is_answerable_at_its_open_review_or_at_its_open_draft() {
        // The shape before f90ca046, still live for in-flight packets.
        let v1 = packet(vec![
            step("triage", "completed"),
            step("design-review", "ready"),
        ]);
        let route = answerable(&v1).expect("an open review is answerable");
        assert_eq!(
            route.review.as_ref().expect("a review to write onto")["spec_slug"],
            json!("design-review")
        );
        assert!(route.records_only.is_none(), "this route completes a step");
        assert!(route.draft.is_none(), "no draft to complete");

        // The shape since: the draft is open and the review pending.
        let v2 = packet(vec![
            step("triage", "completed"),
            step("draft-design", "ready"),
            step("design-review", "pending"),
        ]);
        let route = answerable(&v2).expect("an open draft is answerable");
        assert_eq!(
            route.review.as_ref().expect("a review to write onto")["status"],
            json!("pending")
        );
        assert_eq!(
            route.draft.as_ref().map(|d| d["spec_slug"].clone()),
            Some(json!("draft-design")),
            "the verb completes the draft it stands at"
        );

        // The draft done by hand and the review open: the review is
        // the target, and the draft is not touched again.
        let drafted = packet(vec![
            step("draft-design", "completed"),
            step("design-review", "active"),
        ]);
        assert!(answerable(&drafted).expect("open review").draft.is_none());

        // Not routed to design (both pending), or already decided:
        // the fact is RECORDED and the verb says what it will not
        // cause. Refusing here used to push the author into freeform
        // metadata, which is worse in every way (c0d2787a q2).
        for (draft, review) in [("pending", "pending"), ("completed", "completed")] {
            let route = answerable(&packet(vec![
                step("draft-design", draft),
                step("design-review", review),
            ]))
            .expect("a packet with a design route is recordable even when nothing is open");
            assert!(
                route.review.is_none() && route.draft.is_none(),
                "nothing open means nothing to complete"
            );
            let why = route
                .records_only
                .expect("a sentence saying what will not happen");
            assert!(
                why.contains("54f0ab33") && why.contains(review) && why.contains(draft),
                "it names the packet and both statuses: {why}"
            );
            assert!(
                why.contains("NO step will be completed"),
                "it says plainly that nothing completes: {why}"
            );
        }

        // A kind a design cannot DECIDE is still a refusal — `answers`
        // does not apply — and it names the relation that does.
        let err = answerable(&json!({ "id": "abc", "kind": "ship-a-change", "steps": [] }))
            .expect_err("no design-review step");
        assert!(err.contains("ship-a-change"), "{err}");
        assert!(
            err.contains("occasioned_by"),
            "a refusal points at the door that fits: {err}"
        );
    }

    /// `--markdown` takes the doc's TEXT, and the natural misreading of
    /// an option whose value is a whole document is to hand it a file
    /// name. The verb accepted that: two designs (11e60367, 55417146)
    /// reached David's review queue with a one-line /tmp path for a
    /// body, and neither could be reviewed until the packet and the
    /// step's copy were rewritten by hand (backlog 1763d5af,
    /// 2026-09-18). A body is prose; a path is not prose. A single
    /// token ending in .md/.txt, or a single line naming a file that
    /// exists, is refused and told about `--markdown-file`.
    #[test]
    fn a_path_is_not_a_body() {
        let none = |_: &str| false;
        let tmp_file = |p: &str| p == "/home/david/design-body.md" || p == "notes";
        for path in [
            "/home/david/design-body.md",
            "docs/design/x.md",
            "body.txt",
            " README.md\n",
        ] {
            assert!(path_shaped(path, none), "a path-shaped body: {path:?}");
            let err = body_is_prose("--markdown", path, none).expect_err("refused");
            assert!(
                err.to_string().contains("--markdown-file")
                    && err.to_string().contains(path.trim()),
                "the refusal names the path and the door: {err}"
            );
        }
        // A bare name is a path when it names a file that exists.
        assert!(path_shaped("notes", tmp_file));
        assert!(
            !path_shaped("notes", none),
            "and just a word when it does not"
        );
        // Prose is prose: several lines, or one that only mentions a file.
        for prose in [
            "# the doc\n\nBody, on lines.\n",
            "fold it into architecture-decisions.md",
            "ship the cheap one",
            "",
        ] {
            assert!(
                !path_shaped(prose, tmp_file),
                "prose, not a path: {prose:?}"
            );
            body_is_prose("--markdown", prose, tmp_file).expect("accepted");
        }
        // A one-line body that is prose still passes: the shape refused
        // is a path, not brevity.
        body_is_prose("--markdown", "# only a heading", none).expect("accepted");
    }

    /// The same refusal on a question: its title and proposal are prose
    /// too, and a path in either is the same misreading one flag over.
    #[test]
    fn a_question_is_prose_too() {
        let none = |_: &str| false;
        let q = parse_question("Q1|first brick?|ship the cheap one").unwrap();
        question_is_prose(&q, none).expect("prose");
        let bad = parse_question("Q1|first brick?|/home/david/proposal.md").unwrap();
        let err = question_is_prose(&bad, none).expect_err("a path proposal is refused");
        assert!(
            err.to_string().contains("/home/david/proposal.md")
                && err.to_string().contains("--question"),
            "{err}"
        );
        let bad = parse_question("Q1|title.txt|a real proposal").unwrap();
        assert!(
            question_is_prose(&bad, none).is_err(),
            "a path title is refused"
        );
    }

    /// The refusal of a doc with no questions is the one place this verb
    /// instructs an author on questions, and it used to say only "a
    /// design doc needs open questions" — so the author filled the flag
    /// with choices the company frame answered, and David got three of
    /// them on design e1dba350 (backlog 4f71e608). It now names what a
    /// question is FOR, in the words the drafting procedures use, and
    /// offers `--no-questions` for a doc whose choices were decided.
    #[tokio::test]
    async fn the_no_questions_refusal_says_what_a_question_is_for() {
        let err = run(
            "a title".into(),
            "a body".into(),
            None,
            vec![],
            false,
            None,
            None,
            vec![],
            vec![],
        )
        .await
        .expect_err("a doc with neither questions nor the flag is refused");
        let text = err.to_string();
        for phrase in [
            "strategy or priority trade-offs, trust and security boundaries, credentials, money, and brand or voice",
            "decide",
            "--no-questions",
        ] {
            assert!(text.contains(phrase), "the refusal says `{phrase}`: {text}");
        }
    }

    /// The draft's completion carries the id the filing returned —
    /// copied, never retyped — as TWO writes (backlog e39a9d2a): the id
    /// through the step merge door, then a status-only flip. Merge
    /// first, because `design_id` is what the flip is judged on; the flip
    /// carries no `metadata`, so it can drop no stored key.
    #[test]
    fn the_draft_merges_the_filed_id_then_flips_the_status_alone() {
        let writes = draft_done_writes(
            "fb-1",
            "s-draft",
            "5fc71f03-db4f-4be2-9839-484ccf29781a",
            false,
        );
        assert_eq!(writes.len(), 2, "one merge, one flip: {writes:?}");
        let (method, path, body) = &writes[0];
        assert_eq!(*method, reqwest::Method::PATCH);
        assert_eq!(path, "/api/jobs/fb-1/steps/s-draft/metadata");
        // AND IT CLEARS THE DISPOSITION (backlog 52eb2526, review 9c1fa178):
        // the design just filed asks a question, and a `recorded` an
        // earlier attempt left on the open draft would stand through a
        // merge that omits it — opening the build unreviewed on a design
        // nobody has decided. A null is the merge door's delete.
        assert_eq!(
            body,
            &json!({ "design_id": "5fc71f03-db4f-4be2-9839-484ccf29781a", "disposition": null })
        );
        let (method, path, body) = &writes[1];
        assert_eq!(*method, reqwest::Method::PUT);
        assert_eq!(path, "/api/jobs/fb-1/steps/s-draft");
        assert_eq!(body, &json!({ "status": "completed" }));
    }

    /// A RECORDED draft carries its disposition in the same merge as
    /// the id, so the flip that follows is judged on both — and the
    /// item's `design-review` never opens for anyone (ac141c99).
    #[test]
    fn a_recorded_draft_merges_its_disposition_with_the_id() {
        let writes = draft_done_writes(
            "fb-1",
            "s-draft",
            "195276f0-a14b-4c17-b236-736a89ee7df5",
            true,
        );
        assert_eq!(
            writes[0].2,
            json!({
                "design_id": "195276f0-a14b-4c17-b236-736a89ee7df5",
                "disposition": "recorded",
            })
        );
        assert_eq!(writes[1].2, json!({ "status": "completed" }));
    }

    /// The questions are mirrored onto the design's own review step
    /// through the merge door too. That step was just admitted, so every
    /// key it holds is one the registry materialized (`authority_role`,
    /// `station`, `audience`, `claimable`, `metadata_defaults`); a PUT of
    /// the fresh mirror replaced all of them, on every design filed
    /// (correction_2026_09_23 on backlog e39a9d2a, design.rs ~549-571).
    #[test]
    fn the_review_mirror_merges_onto_the_review_step() {
        let q = vec![question("Q1", "which brick first?", "the cheap one")];
        let body = design_job_body("t", "# doc", &q, false, None, "emp-owner");
        let (method, path, md) =
            review_mirror_write("d-1", "s-review", &body, "docs/design/x.md", &[]);
        assert_eq!(method, reqwest::Method::PATCH);
        assert_eq!(path, "/api/jobs/d-1/steps/s-review/metadata");
        assert_eq!(md, review_step_metadata(&body, "docs/design/x.md"));
        // The merge door DELETES a key sent as null, where the PUT stored
        // it; the mirror sends none, so nothing it means to write is lost.
        assert!(
            md.as_object()
                .is_some_and(|m| m.values().all(|v| !v.is_null())),
            "no mirrored key is null: {md}"
        );
    }

    /// `--exhibit anchor|title|path.html` (design 26a89f11): the file is
    /// read as BYTES, with no shell between it and the record, and rides
    /// as `{anchor, title, html}` up to the inline bound. A partial
    /// triple, an empty file and a file that is not UTF-8 are each
    /// refused before anything is filed, naming the flag. Over the inline
    /// bound it is to be ATTACHED (the file_refs arm); over what the file
    /// store takes it is refused, naming both numbers.
    #[test]
    fn an_exhibit_is_read_from_its_file_and_attached_over_the_bound() {
        let board = b"<!doctype html><style>b{color:red}</style><b>palette</b>".to_vec();
        let read_ok = |_: &Path| Ok(board.clone());
        let Exhibit::Inline(e) =
            read_exhibit("E1 | IT map motion | /x/board.html", read_ok).expect("an exhibit")
        else {
            panic!("a small exhibit rides inline");
        };
        assert_eq!(e["anchor"], json!("E1"));
        assert_eq!(e["title"], json!("IT map motion"));
        assert_eq!(
            e["html"].as_str().map(str::as_bytes),
            Some(board.as_slice()),
            "the bytes arrive as they were on disk"
        );

        for bad in ["E1|only-two", "|t|/x.html", "E1||/x.html", "E1|t|"] {
            assert!(
                read_exhibit(bad, read_ok).is_err(),
                "a partial triple is refused: {bad:?}"
            );
        }
        let err = read_exhibit("E1|t|/x.html", |_: &Path| Ok(Vec::new())).unwrap_err();
        assert!(err.to_string().contains("empty"), "{err}");
        let err = read_exhibit("E1|t|/x.html", |_: &Path| Ok(vec![0xff, 0xfe])).unwrap_err();
        assert!(err.to_string().contains("UTF-8"), "{err}");
        let err = read_exhibit("E1|t|/x.html", |_: &Path| {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "gone"))
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("/x.html"), "{err:#}");

        let at = vec![b'a'; EXHIBIT_INLINE_MAX_BYTES as usize];
        assert!(
            matches!(
                read_exhibit("E1|t|/x.html", |_: &Path| Ok(at.clone())),
                Ok(Exhibit::Inline(_))
            ),
            "exactly the bound rides inline"
        );
        let over = vec![b'a'; EXHIBIT_INLINE_MAX_BYTES as usize + 1];
        assert_eq!(
            read_exhibit("E1 | big board | /x.html", |_: &Path| Ok(over.clone())).unwrap(),
            Exhibit::Attach {
                anchor: "E1".into(),
                title: "big board".into(),
                path: PathBuf::from("/x.html"),
            },
            "one byte over is attached, not refused"
        );
        // Over the inline bound, still UTF-8 or refused: it renders as
        // text either way.
        let mut not_text = vec![b'a'; EXHIBIT_INLINE_MAX_BYTES as usize + 1];
        not_text.push(0xff);
        let err = read_exhibit("E1|t|/x.html", |_: &Path| Ok(not_text.clone())).unwrap_err();
        assert!(err.to_string().contains("UTF-8"), "{err}");

        let largest = crate::attach::largest_file();
        let too_big = vec![b'a'; largest as usize + 1];
        let text = read_exhibit("E1|t|/x.html", |_: &Path| Ok(too_big.clone()))
            .unwrap_err()
            .to_string();
        assert!(
            text.contains(&(largest + 1).to_string())
                && text.contains(&largest.to_string())
                && text.contains(&EXHIBIT_INLINE_MAX_BYTES.to_string()),
            "the refusal names the size, the store's limit and the inline bound: {text}"
        );
    }

    /// The file_refs arm, through the REAL files router (in-memory
    /// adapters, on a socket): an inline exhibit passes through as it is,
    /// and an attached one is sent to the review step and carried as its
    /// `file_ref` with the sha256 and size the attach path CONFIRMED by
    /// reading the bytes back — the receipt copied, not retyped. The
    /// store then lists the file on that step.
    #[tokio::test]
    async fn an_exhibit_over_the_bound_is_attached_to_the_review_step_and_carried_by_ref() {
        use sha2::Digest;
        let big = format!(
            "<!doctype html><style>b{{color:red}}</style>{}",
            "<b>frame</b>".repeat(30_000)
        );
        let path = boss_testing::scratch_dir("boss-design-exhibit").join("motion.html");
        std::fs::write(&path, &big).unwrap();
        let big_exhibit = read_exhibit(&format!("E2|Motion prototype|{}", path.display()), |p| {
            std::fs::read(p)
        })
        .unwrap();
        assert!(matches!(big_exhibit, Exhibit::Attach { .. }));
        let small = Exhibit::Inline(json!({"anchor": "E1", "title": "board", "html": "<p>x</p>"}));

        let base = crate::attach::tests::store().await;
        let target = crate::attach::Target {
            kind: "step",
            id: "5f8ec71b-60a5-4d6c-99d1-2591fcea966f".into(),
            label: "the review step".into(),
        };
        let carried = carry_exhibits(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &target,
            &[small.clone(), big_exhibit],
            crate::identity::Signature::As("agent-test".into()),
        )
        .await
        .expect("carried");
        assert_eq!(
            carried[0],
            json!({"anchor": "E1", "title": "board", "html": "<p>x</p>"})
        );
        let e2 = &carried[1];
        assert_eq!(e2["anchor"], json!("E2"));
        assert_eq!(e2["title"], json!("Motion prototype"));
        assert!(e2.get("html").is_none(), "one of html and file_ref: {e2}");
        assert_eq!(
            e2["sha256"],
            json!(hex::encode(sha2::Sha256::digest(big.as_bytes())))
        );
        assert_eq!(e2["size_bytes"], json!(big.len()));
        let file = e2["file_ref"].as_str().expect("a file id");

        let listed: Value = crate::sor_client::machine_client()
            .unwrap()
            .get(format!(
                "{base}/api/files?target_kind=step&target_id={}",
                target.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(listed[0]["id"].as_str(), Some(file), "{listed}");

        // An unnamed attach is refused before the socket, naming why.
        let err = carry_exhibits(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &target,
            &[Exhibit::Attach {
                anchor: "E3".into(),
                title: "t".into(),
                path: path.clone(),
            }],
            crate::identity::Signature::Refused(crate::identity::refusal("POST", "/api/files")),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("E3"), "{err:#}");
    }

    /// The verb's bound IS the protocol's: the design-doc review step's
    /// `item_value_max_bytes` on `exhibits`, read out of the bundle file
    /// the registry seeds. A copy is pinned (CLAUDE.md §9a) — the verb
    /// must refuse before filing, which is before any registry is read.
    #[test]
    fn the_verbs_inline_bound_is_the_protocols() {
        let toml = include_str!("../../../../infra/platform/workflows/design-doc.toml");
        let line = toml
            .lines()
            .find(|l| l.trim_start().starts_with("item_value_max_bytes"))
            .expect("design-doc.toml declares item_value_max_bytes");
        let declared: u64 = line
            .split('=')
            .nth(1)
            .map(str::trim)
            .and_then(|n| n.parse().ok())
            .expect("a number");
        assert_eq!(declared, EXHIBIT_INLINE_MAX_BYTES);
    }

    /// `--bind Q|E` puts the exhibit anchor on the question as its
    /// `exhibits` list — the key the protocol's `binds` names — and
    /// refuses a question or an exhibit the design does not carry, and a
    /// repeated exhibit anchor, before anything is filed.
    #[test]
    fn a_bind_attaches_an_exhibit_to_a_question_and_refuses_what_is_not_there() {
        let qs = vec![
            question("Q1", "which palette?", "the warm one"),
            question("Q2", "t", "p"),
        ];
        let ex = vec![
            json!({"anchor": "E1", "title": "a", "html": "x"}),
            json!({"anchor": "E2", "title": "b", "html": "y"}),
        ];
        let bound =
            bind_exhibits(&qs, &ex, &["Q1|E1".to_string(), "Q1 | E2".to_string()]).expect("binds");
        assert_eq!(bound[0]["exhibits"], json!(["E1", "E2"]));
        assert!(
            bound[1].get("exhibits").is_none(),
            "an unbound question carries no key"
        );
        assert_eq!(
            bound[0]["title"],
            json!("which palette?"),
            "the rest untouched"
        );

        let err = bind_exhibits(&qs, &ex, &["Q1|E9".to_string()]).unwrap_err();
        assert!(err.to_string().contains("E9"), "{err}");
        let err = bind_exhibits(&qs, &ex, &["Q7|E1".to_string()]).unwrap_err();
        assert!(err.to_string().contains("Q7"), "{err}");
        assert!(bind_exhibits(&qs, &ex, &["Q1".to_string()]).is_err());
        let twice = vec![ex[0].clone(), ex[0].clone()];
        let err = bind_exhibits(&qs, &twice, &[]).unwrap_err();
        assert!(err.to_string().contains("E1"), "{err}");
    }

    /// The exhibits ride onto the REVIEW STEP through the same merge that
    /// mirrors the questions — the step whose completion freezes them —
    /// and a design without exhibits mirrors exactly what it did before.
    #[test]
    fn exhibits_ride_the_review_mirror_and_only_when_there_are_some() {
        let q = vec![question("Q1", "which palette?", "the warm one")];
        let body = design_job_body("t", "# doc", &q, false, None, "emp-owner");
        let ex = vec![json!({"anchor": "E1", "title": "board", "html": "<p>x</p>"})];
        let (_, _, md) = review_mirror_write("d-1", "s-review", &body, "", &ex);
        assert_eq!(md["exhibits"], json!(ex));
        let (_, _, md) = review_mirror_write("d-1", "s-review", &body, "", &[]);
        assert!(md.get("exhibits").is_none(), "{md}");
        assert!(
            body["metadata"].get("exhibits").is_none(),
            "the bytes ride the step, not a second copy on the job"
        );
    }

    /// An exhibit rides the REVIEW step, and `--no-questions` queues no
    /// review: nothing would ever render it, so the pair is refused
    /// before anything is read or filed.
    #[tokio::test]
    async fn an_exhibit_on_a_doc_with_no_review_is_refused() {
        let err = run(
            "a title".into(),
            "a body".into(),
            None,
            vec![],
            true,
            None,
            None,
            vec!["E1|board|/nonexistent/board.html".into()],
            vec![],
        )
        .await
        .expect_err("refused");
        assert!(err.to_string().contains("--no-questions"), "{err}");
    }

    /// The text half of the pins above: no step write in this verb
    /// carries a `metadata` body through the PUT any longer, so a later
    /// edit that builds one by hand again fails here by name.
    #[test]
    fn no_design_step_write_puts_metadata() {
        let src = include_str!("design.rs");
        let production = src
            .split("#[cfg(test)]")
            .next()
            .expect("split always yields a first piece");
        for banned in [
            "json!({ \"metadata\"",
            "\"status\": \"completed\", \"metadata\"",
        ] {
            assert!(
                !production.contains(banned),
                "a design step write PUTs a metadata body ({banned}) — that replaces the \
                 step's stored keys wholesale; write through step_merge (e39a9d2a)"
            );
        }
    }
}
