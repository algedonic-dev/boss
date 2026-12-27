//! An approved bundle: related backlog items that one car closes
//! together (backlog 5dd77f43, David 2026-11-26: "Multi-item cars,
//! coordinator approves, pilot credentials").
//!
//! WHY. On 2026-11-26 854 open items were ready to build and each became
//! its own car — its own gate run, review, train slot and proof — while
//! the gates were the binding stage. The credentials pilot that day
//! proposed six clusters and the coordinator approved four of them
//! (`pilot_verdicts` on the item), and they were built as consecutive
//! cars. But the approval lived only in that one key on the item that
//! asked for bundling: no member said it was bundled, and every member
//! stayed ready work, so the next pull could dispatch any of them alone.
//! The approval was a belief about the queue, not a fact in it.
//!
//! THE SHAPE. The parent is one open backlog item — a new item filed for
//! the theme, or the lead member the car will name as its
//! `backlog_item`. It carries the `bundle` record: the members' full ids,
//! why they belong in one change, who approved it and when. Each member
//! carries `bundled_into`, the parent's full id, which outlives the close,
//! and waits on the parent through the block door (`crate::block`), so
//! urgent-first and the station pull (`crate::station_claim`) pass over it
//! until the parent closes. The
//! car built for the parent names the members on its `also_answers` edge,
//! and the arrival rule closes every one of them on merge. One definition
//! here, read by every writer and reader of the two keys (CLAUDE.md §9a).
//!
//! BOUNDED (builder rule 21.1). A bundle records at most [`MAX_MEMBERS`]
//! members, which with the parent fill one car, and a why of at most
//! [`WHY_MAX_CHARS`] characters, so neither record grows with data.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::conditional_metadata::{Command, Expected};

use boss_core::job::{Job, JobId, JobStatus};

/// The parent's record: `{members, why, approved_by, at}`.
pub const BUNDLE: &str = "bundle";
/// AN APPROVAL STILL BEING WRITTEN (review a370f0ae finding 2, backlog
/// 5dd77f43 slice 1): `{by, at}` on the parent, landed in the SAME
/// conditional write as its [`BUNDLE`] record ([`pending_record_write`])
/// and cleared by the approval's last write ([`complete_write`]), once the
/// parent's raise and every member's wait and `bundled_into` have read
/// back. Until then the record names members that may still be ready work
/// on their own and a priority that may still be stale, so the bundle
/// lane does not serve it ([`approval_complete`]); a rerun of `boss
/// bundle` finishes it. A record with no such key is complete: every
/// bundle approved before this key existed (2026-12-05) keeps its lane.
pub const BUNDLE_PENDING: &str = "bundle_pending";
/// AN APPROVAL THE PROTOCOL'S RULES MADE, not a seat (backlog 5dd77f43
/// slice 4, David 2026-12-05): `{area}` inside the [`BUNDLE`] record, the
/// one area the rules judged the parent and every member in. A record
/// without it is a seat's approval.
pub const BY_RULE: &str = "by_rule";
/// A member's edge to its parent: the parent's full id.
pub const BUNDLED_INTO: &str = "bundled_into";
/// The gate's declared `{member, reason}` entries copied onto the car.
pub const PARK_BUNDLE_LEAVES: &str = "park_bundle_leaves";
/// The members left open by the car and their reasons.
pub const BUNDLE_LEAVES: &str = "bundle_leaves";

/// The most members one bundle records: what a car carries, less the
/// parent, which rides as the car's own item. A record is written once
/// and nothing resizes it, so one past the car's cap would stand for ever
/// with no car the gate takes (review 68204a1f finding 1: it was 12). A
/// cluster bigger than this is two bundles, each with a parent and a car
/// of its own.
pub const MAX_MEMBERS: usize = crate::car::BUNDLE_MAX_ITEMS - 1;

/// The longest why a bundle records. The theme's detail belongs on the
/// parent's description; this says why the members are one change.
/// Bounded below the block door's own bound
/// ([`crate::block::WHY_MAX_CHARS`]), which carries it inside
/// [`block_why`].
pub const WHY_MAX_CHARS: usize = 1000;

/// Coverage recorded at a bundle parent's close: `{parent, car, at}` for
/// a verified omission, with `coverage: "unverified"` and a bounded
/// `why` when the closure could not be judged. An unknown car or time is null.
pub const PARENT_CLOSED_UNANSWERED: &str = "bundle_parent_closed_unanswered";

fn non_empty<'a>(metadata: &'a Value, key: &str) -> Option<&'a str> {
    metadata
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Does an edge value (a full id, or an 8+ character prefix a hand
/// writer used) name `id`?
fn names(edge: &str, id: &str) -> bool {
    edge == id || (edge.len() >= 8 && id.starts_with(edge))
}

fn id8(id: &str) -> String {
    id.chars().take(8).collect()
}

/// The members a parent's `bundle` record names, when it records one.
pub fn members(metadata: &Value) -> Option<Vec<&str>> {
    metadata
        .get(BUNDLE)?
        .get("members")?
        .as_array()
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
}

/// Whether the packet is the parent of a bundle whose approval FINISHED:
/// it records members and no [`BUNDLE_PENDING`]. The one question the
/// bundle lane of the station queue asks (`station_queue::is_bundle`).
pub fn approval_complete(metadata: &Value) -> bool {
    members(metadata).is_some() && metadata.get(BUNDLE_PENDING).is_none()
}

/// The parent a member is bundled into, when it is.
pub fn bundled_into(metadata: &Value) -> Option<&str> {
    non_empty(metadata, BUNDLED_INTO)
}

/// The parent a member WAITS ON as a bundle member, in the shape `boss
/// bundle` writes: `bundled_into` names the parent's full id and the
/// member waits on that same whole packet through the block door (no
/// step-level wait). The priority door raises this parent with its
/// member (backlog 227e8b8a), so it reads exactly that shape and nothing
/// looser: a prefix, a hand stamp, or a wait on another packet or on
/// one step of this one is not a wait the bundle placed.
pub fn waiting_parent(metadata: &Value) -> Option<JobId> {
    let parent = bundled_into(metadata)?;
    let id = Uuid::parse_str(parent).ok()?;
    (crate::block::waits_on(metadata) == Some(parent)
        && crate::block::waits_on_step(metadata).is_none())
    .then(|| JobId::from_uuid(id))
}

/// Does the parent's `bundle` record list `member` by its full id?
pub fn lists_member(parent_metadata: &Value, member: &JobId) -> bool {
    let member = member.to_string();
    members(parent_metadata).is_some_and(|ids| ids.contains(&member.as_str()))
}

/// Whether the item records a bundle membership in ANY shape — the
/// question every refusal asks, where [`bundled_into`] answers only
/// "which parent". A `bundled_into` that is not a parent id is still a
/// bundle, never its absence (builder rule 21.2): the credentials pilot
/// of 2026-11-26 stamped seven members, still open on 2026-12-04, by hand
/// as `{bundle, builder, position, by, why}` before `boss bundle`
/// existed, and read through [`bundled_into`] alone each one looked free
/// to the cluster pass and to the approval door.
pub fn records_a_bundle(metadata: &Value) -> bool {
    metadata
        .get(BUNDLED_INTO)
        .is_some_and(|stamp| !stamp.is_null())
}

/// How a refusal names a membership [`bundled_into`] cannot read: the
/// bundle's title when the stamp carries one, else the stamp's JSON
/// type. Bounded, so a refusal never grows with the stamp.
fn unread_stamp(metadata: &Value) -> String {
    let stamp = metadata.get(BUNDLED_INTO).unwrap_or(&Value::Null);
    match stamp.get("bundle").and_then(Value::as_str) {
        Some(title) => format!("\"{}\"", title.chars().take(80).collect::<String>()),
        None => match stamp {
            Value::String(_) => "a blank parent id".into(),
            Value::Object(_) => "an object naming no bundle".into(),
            Value::Array(_) => "a list".into(),
            Value::Number(_) => "a number".into(),
            Value::Bool(_) => "a boolean".into(),
            Value::Null => "null".into(),
        },
    }
}

/// The parent's `bundle` record. `members` are full ids.
pub fn record(members: &[String], why: &str, by: &str, at: &str) -> Value {
    json!({
        "members": members,
        "why": why,
        "approved_by": by,
        "at": at,
    })
}

/// The why a member's block carries: which parent, and why the members
/// are one change. At most [`WHY_MAX_CHARS`] of `why` plus a short
/// prefix, so it stays inside the block door's bound.
pub fn block_why(parent: &str, why: &str) -> String {
    format!(
        "bundled into {} (boss bundle): built and closed with it — {why}",
        id8(parent)
    )
}

/// A write of `key` that lands only while the packet is open and holds
/// no `key` at all: the first record of a bundle on its parent, or of a
/// parent on a member. A second writer's record is never replaced.
pub fn first_write(key: &str, value: Value, idempotency_key: uuid::Uuid) -> Command {
    let mut patch = Map::new();
    patch.insert(key.to_string(), value);
    Command {
        contract_version: 1,
        idempotency_key,
        expected: [(
            key.to_string(),
            Expected {
                present: false,
                value: Value::Null,
            },
        )]
        .into_iter()
        .collect(),
        patch,
        immutable_keys: Vec::new(),
        expected_step: None,
        guarded_keys: Vec::new(),
    }
}

/// The marker an approval in progress carries: who is writing it, and
/// since when. Bounded: two short strings.
pub fn pending(by: &str, at: &str) -> Value {
    json!({ "by": by, "at": at })
}

/// THE APPROVAL'S FIRST WRITE: the parent's [`BUNDLE`] record and its
/// [`BUNDLE_PENDING`] marker in ONE conditional write, landing only while
/// the parent holds no record, so no reader ever sees the record without
/// the marker before the approval completes (review a370f0ae finding 2).
pub fn pending_record_write(record: Value, pending: Value, idempotency_key: Uuid) -> Command {
    let mut command = first_write(BUNDLE, record, idempotency_key);
    command.patch.insert(BUNDLE_PENDING.to_string(), pending);
    command
}

/// THE APPROVAL'S LAST WRITE: clear the [`BUNDLE_PENDING`] marker this
/// approval read, and only that one, so the bundle lane serves the parent
/// from here on. A marker another writer replaced is not cleared.
///
/// And only while the parent's priority record
/// ([`crate::priority::PRIORITY_CHANGES_KEY`]) reads as the approval
/// judged it, `None` for a parent never moved (review 36572ee6): every
/// move through the priority door appends to it, the parent's own and the
/// raise the door makes with a member (backlog 227e8b8a), so a parent
/// moved after the approval judged its rank fails this write and the
/// approval stays pending rather than completing at a rank it did not
/// judge.
pub fn complete_write(
    pending: Value,
    priority_record: Option<Value>,
    idempotency_key: Uuid,
) -> Command {
    let mut patch = Map::new();
    patch.insert(BUNDLE_PENDING.to_string(), Value::Null);
    let judged = Expected {
        present: priority_record.is_some(),
        value: priority_record.unwrap_or(Value::Null),
    };
    Command {
        contract_version: 1,
        idempotency_key,
        expected: [
            (
                BUNDLE_PENDING.to_string(),
                Expected {
                    present: true,
                    value: pending,
                },
            ),
            (crate::priority::PRIORITY_CHANGES_KEY.to_string(), judged),
        ]
        .into_iter()
        .collect(),
        patch,
        immutable_keys: Vec::new(),
        expected_step: None,
        guarded_keys: Vec::new(),
    }
}

/// A why the bundle will record: non-empty and bounded.
pub fn checked_why(why: &str) -> Result<&str, String> {
    let why = why.trim();
    if why.is_empty() {
        return Err(
            "--why is empty: say why these items are one change (same crate, same door, \
             same invariant)"
                .into(),
        );
    }
    let n = why.chars().count();
    if n > WHY_MAX_CHARS {
        return Err(format!(
            "--why is {n} characters, over the {WHY_MAX_CHARS} a bundle records: put the \
             detail on the parent's description and say the reason here"
        ));
    }
    Ok(why)
}

/// A member count no bundle records. The verb asks it before it reads a
/// row, and [`checked_members`] asks it again of the ids read.
pub fn size_refusal(members: usize) -> Option<String> {
    (members > MAX_MEMBERS).then(|| {
        format!(
            "{members} members, over the {MAX_MEMBERS} a bundle records: a car carries at \
             most {} items and the parent is one of them. Split the cluster into two \
             bundles, each with its own parent",
            crate::car::BUNDLE_MAX_ITEMS
        )
    })
}

/// THE PROTOCOL'S RULES ON A CLUSTER (backlog 5dd77f43 slice 4, David
/// 2026-12-05: at most `BUNDLE_MAX_ITEMS` with the parent, one trust area,
/// one area; the coordinator sees only the clusters the rules refuse, and
/// trust-area clusters, reviewed adversarially as a whole). `items` is the
/// parent then its members, as `(full id, metadata)`. `Ok(area)`: the
/// rules approve the cluster, every item recording that one area. `Err`:
/// every reason they do not, so the seat reads them all at once.
///
/// The cap and a mix of trust areas are refused for every approver before
/// this is asked ([`size_refusal`], and the gate's own trust judgement),
/// because no car could be gated for them. What is the rules' alone: an
/// item recording no area is not in one area (an absent area is no
/// agreement, builder rule 21.2), and a marked cluster is the seat's even
/// in one trust area. The area is read as the marshalling planner and the
/// cluster pass read it ([`plan_marshalling`], [`suggest_bundles`]), the
/// mark by [`crate::trust_mark::read`], the gate's reading. Bounded: at most
/// one line per item, an area quoted to 80 characters.
pub fn rule_judgement<'a>(items: &[(&str, &'a Value)]) -> Result<&'a str, Vec<String>> {
    let quoted = |area: &str| format!("\"{}\"", area.chars().take(80).collect::<String>());
    let areas: Vec<Option<&'a str>> = items
        .iter()
        .map(|&(_, metadata)| non_empty(metadata, "area"))
        .collect();
    let mut why: Vec<String> = items
        .iter()
        .zip(&areas)
        .filter(|(_, area)| area.is_none())
        .map(|((id, _), _)| format!("{} records no area", id8(id)))
        .collect();
    let distinct: BTreeSet<&str> = areas.iter().flatten().copied().collect();
    if distinct.len() > 1 {
        let each: Vec<String> = items
            .iter()
            .zip(&areas)
            .filter_map(|((id, _), area)| area.map(|a| format!("{} {}", id8(id), quoted(a))))
            .collect();
        why.push(format!(
            "the cluster spans {} areas: {}",
            distinct.len(),
            each.join(", ")
        ));
    }
    for (id, metadata) in items {
        if let Some(mark) = crate::trust_mark::read(metadata) {
            why.push(format!(
                "{} carries a trust mark{}: a trust-area cluster is reviewed adversarially as a \
                 whole",
                id8(id),
                mark.area
                    .map(|a| format!(" in {}", a.chars().take(80).collect::<String>()))
                    .unwrap_or_default()
            ));
        }
    }
    match (why.is_empty(), distinct.into_iter().next()) {
        (true, Some(area)) => Ok(area),
        (true, None) => Err(vec!["the cluster names no item".into()]),
        (false, _) => Err(why),
    }
}

/// The member list as given (full ids): at least one, at most
/// [`MAX_MEMBERS`], each once, and never the parent.
pub fn checked_members(parent: &str, members: &[String]) -> Result<(), String> {
    if members.is_empty() {
        return Err("a bundle names at least one --member beside its parent".into());
    }
    if let Some(why) = size_refusal(members.len()) {
        return Err(why);
    }
    if let Some(m) = members.iter().find(|m| m.as_str() == parent) {
        return Err(format!(
            "{} is the parent: a parent is not its own member",
            id8(m)
        ));
    }
    for (i, m) in members.iter().enumerate() {
        if members[..i].contains(m) {
            return Err(format!("{} is named twice", id8(m)));
        }
    }
    Ok(())
}

fn full_id(value: &Value) -> Result<Uuid, String> {
    let id = value.as_str().unwrap_or_default();
    Uuid::try_parse(id)
        .ok()
        .filter(|uuid| !uuid.is_nil() && uuid.hyphenated().to_string() == id)
        .ok_or_else(|| "expected a canonical full item id in bundle declaration".into())
}

/// Validate a park declaration against the parent's immutable approval.
/// Additional answers may name other items. Their trust area is checked
/// by the gate, as for any multi-item car.
pub fn checked_park_coverage(
    parent: &str,
    metadata: &Value,
    answers: Option<&Value>,
    leaves: Option<&Value>,
) -> Result<(), String> {
    let Some(approval) = metadata.get(BUNDLE) else {
        return if leaves.is_some() {
            Err(format!(
                "{parent} must have an approved bundle before declaring bundle leaves"
            ))
        } else {
            Ok(())
        };
    };
    let members = approval["members"]
        .as_array()
        .ok_or_else(|| format!("approved bundle {parent} has no member list"))?;
    let members = members.iter().map(full_id).collect::<Result<Vec<_>, _>>()?;
    checked_members(
        parent,
        &members.iter().map(Uuid::to_string).collect::<Vec<_>>(),
    )?;

    let mut declared = BTreeSet::new();
    if let Some(answers) = answers {
        let answers = answers
            .as_array()
            .ok_or_else(|| "--park-also-answers must be a list".to_string())?;
        if let Some(why) = size_refusal(answers.len()) {
            return Err(why);
        }
        for answer in answers {
            let id = full_id(answer)?;
            if id.hyphenated().to_string() == parent || !declared.insert(id) {
                return Err(format!("item {id} is declared more than once"));
            }
        }
    }
    if let Some(leaves) = leaves {
        let leaves = leaves
            .as_array()
            .ok_or_else(|| "bundle leaves must be a list".to_string())?;
        if let Some(why) = size_refusal(leaves.len()) {
            return Err(why);
        }
        for leave in leaves {
            if leave.as_object().is_none_or(|entry| entry.len() != 2) {
                return Err("each bundle leave must contain only member and reason".into());
            }
            let id = full_id(&leave["member"])?;
            let reason = leave["reason"].as_str().unwrap_or_default();
            if !members.contains(&id) {
                return Err(format!("item {id} is outside approved bundle {parent}"));
            }
            if reason.trim().is_empty() || reason.chars().count() > WHY_MAX_CHARS {
                return Err(format!(
                    "item {id} needs a leave reason of 1–{WHY_MAX_CHARS} characters"
                ));
            }
            if !declared.insert(id) {
                return Err(format!("bundle member {id} is declared more than once"));
            }
        }
    }
    let missing: Vec<_> = members
        .into_iter()
        .filter(|member| !declared.contains(member))
        .map(|member| member.to_string())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "approved bundle {parent} has undeclared members ({}). Use --park-also-answers \
             for answered members and record a leave reason for each member left open",
            missing.join(", ")
        ));
    }
    Ok(())
}

/// Read the receipt's leaves without dropping a malformed declaration.
pub fn leave_pairs(leaves: &Value) -> Result<Vec<(String, String)>, String> {
    let leaves = leaves
        .as_array()
        .ok_or_else(|| "bundle leaves must be a list".to_string())?;
    if let Some(why) = size_refusal(leaves.len()) {
        return Err(why);
    }
    leaves
        .iter()
        .map(|leave| {
            match (
                leave.as_object().map(Map::len),
                leave["member"].as_str(),
                leave["reason"].as_str(),
            ) {
                (Some(2), Some(member), Some(reason)) => {
                    Ok((member.to_string(), reason.to_string()))
                }
                _ => Err("each bundle leave must contain only member and reason".into()),
            }
        })
        .collect()
}

/// Judge a closing parent's coverage against the items the car closes
/// and the leaves that belong to this parent's approved bundle.
/// The caller supplies one placement flag per leave and refuses any
/// leave that no closing parent could place.
pub fn closing_parent_coverage(
    parent: &str,
    metadata: &Value,
    closes: &[&str],
    leaves: &[(String, String)],
    placed: &mut [bool],
) -> Result<(), String> {
    if leaves.len() != placed.len() {
        return Err("bundle leaves and placement flags must have the same length".into());
    }
    let answers: Vec<&str> = closes
        .iter()
        .copied()
        .filter(|other| *other != parent)
        .collect();
    let held = members(metadata).unwrap_or_default();
    let mut own = Vec::new();
    for ((member, reason), placed) in leaves.iter().zip(placed) {
        if held.contains(&member.as_str()) {
            *placed = true;
            own.push(json!({ "member": member, "reason": reason }));
        }
    }
    let own = (!own.is_empty()).then(|| json!(own));
    checked_park_coverage(parent, metadata, Some(&json!(answers)), own.as_ref())
}

fn not_an_open_item(status: &str, kind: &str) -> Option<String> {
    if kind != "backlog-item" {
        return Some(format!("is a {kind}, not a backlog-item"));
    }
    if status != "open" {
        return Some(format!("is {status}; only an open item is bundled"));
    }
    None
}

/// Why `parent`, read as `status`/`kind`/`metadata`, must not take this
/// bundle. `None`: it may. Its own record of the SAME members is no
/// refusal: running the verb again finishes what an earlier run left.
pub fn parent_refusal(
    status: &str,
    kind: &str,
    metadata: &Value,
    members_given: &[String],
) -> Option<String> {
    if let Some(why) = not_an_open_item(status, kind) {
        return Some(format!("the parent {why}"));
    }
    if let Some(of) = bundled_into(metadata) {
        return Some(format!(
            "the parent is itself bundled into {}: a bundle does not nest",
            id8(of)
        ));
    }
    if records_a_bundle(metadata) {
        return Some(format!(
            "the parent already records a bundle, {}, in a bundled_into that names no parent \
             id: a bundle does not nest",
            unread_stamp(metadata)
        ));
    }
    if let Some(edge) = crate::block::waits_on(metadata)
        && let Some(m) = members_given.iter().find(|m| names(edge, m))
    {
        return Some(format!(
            "the parent waits on member {}: the members would wait on it forever",
            id8(m)
        ));
    }
    if metadata.get(BUNDLE).is_some() {
        let held = members(metadata).unwrap_or_default();
        let same = held.len() == members_given.len()
            && members_given.iter().all(|m| held.contains(&m.as_str()));
        if !same {
            return Some(format!(
                "the parent already records a bundle of {} member(s) ({}); this verb \
                 records a bundle once and does not change one",
                held.len(),
                held.iter().map(|m| id8(m)).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    None
}

/// Why `member`, read as `status`/`kind`/`metadata`, must not join
/// `parent`'s bundle. `None`: it may. Already bundled into this parent,
/// or already waiting on it as a whole packet, is no refusal: that is
/// the part an earlier run of the verb finished.
pub fn member_refusal(parent: &str, status: &str, kind: &str, metadata: &Value) -> Option<String> {
    if let Some(why) = not_an_open_item(status, kind) {
        return Some(why);
    }
    if metadata.get(BUNDLE).is_some() {
        return Some("is itself the parent of a bundle: a bundle does not nest".into());
    }
    if let Some(of) = bundled_into(metadata)
        && !names(of, parent)
    {
        return Some(format!("is already bundled into {}", id8(of)));
    }
    // Judged before any write: the verb's own first write of
    // `bundled_into` refuses against this stamp, and by then the parent's
    // record and the member's wait had landed, so every rerun stopped there.
    if bundled_into(metadata).is_none() && records_a_bundle(metadata) {
        return Some(format!(
            "already records a bundle, {}, in a bundled_into that names no parent id: it is \
             not bundled a second time",
            unread_stamp(metadata)
        ));
    }
    if let Some(edge) = crate::block::waits_on(metadata) {
        let on_parent = names(edge, parent) && crate::block::waits_on_step(metadata).is_none();
        if !on_parent {
            return Some(format!(
                "already waits on {}; end that block first with `boss unblock`",
                crate::block::describe(metadata).unwrap_or_default()
            ));
        }
    }
    None
}

/// Prepare the member-side metadata write for an explicit leave at arrival.
///
/// The caller must supply the member and reason from the verified
/// declaration on this car. The planner checks the approved membership
/// and recorded arrival before assembling a single guarded member
/// write. It does not read a declaration wire format, move a workflow
/// step or authorize publication of the command (design 8d6eff86 D2).
pub fn plan_bundle_left(
    member: &Job,
    parent: &Value,
    car: &Value,
    leave: (JobId, &str),
    by: &str,
    at: chrono::DateTime<chrono::Utc>,
    idempotency_key: uuid::Uuid,
) -> Result<Option<Command>, String> {
    const ARRIVAL_RULE: &str = "complete-feedback-branch-on-car-merged";
    const BUNDLE_LEFT: &str = "bundle_left";
    let (left_id, reason) = leave;
    let member_id = member.id.to_string();
    if member.kind != "backlog-item" || member.status != JobStatus::Open || member.id != left_id {
        return Err("the declared member must be the open backlog item being updated".into());
    }
    if reason.trim().is_empty() || reason.chars().take(WHY_MAX_CHARS + 1).count() > WHY_MAX_CHARS {
        return Err("the bundle leave reason is empty or exceeds its recorded bound".into());
    }
    let parent_id = parent["id"]
        .as_str()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .ok_or("the bundle parent has no full id")?;
    let approved = parent["metadata"][BUNDLE]["members"]
        .as_array()
        .filter(|ids| !ids.is_empty() && ids.len() <= MAX_MEMBERS)
        .ok_or("the parent has no bounded approved member list")?;
    if parent["kind"] != "backlog-item"
        || parent["status"] != "closed"
        || parent_id == member_id
        || approved
            .iter()
            .filter(|id| id.as_str() == Some(member_id.as_str()))
            .count()
            != 1
        || bundled_into(&member.metadata) != Some(parent_id)
    {
        return Err("the member must belong to the recorded closed bundle".into());
    }
    let car_id = car["id"]
        .as_str()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .ok_or("the closing car has no full id")?;
    let build = crate::car::find_step(parent, "build", "Build the change")
        .ok_or("the bundle parent has no recorded build step")?;
    let arrival = &build["metadata"]["arrived_from"];
    let car_metadata = &car["metadata"];
    let names_parent = car_metadata[crate::car::BACKLOG_ITEM] == parent_id
        || car_metadata[crate::car::ALSO_ANSWERS]
            .as_array()
            .is_some_and(|items| items.iter().any(|id| id == parent_id));
    if build["status"] != "completed"
        || build["completed_by"] != format!("automation:rule:{ARRIVAL_RULE}")
        || arrival["by_rule"] != ARRIVAL_RULE
        || arrival["outcome"] != "merged"
        || arrival["car"] != car_id
        || car["kind"] != "ship-a-change"
        || car["status"] != "closed"
        || car_metadata["outcome"] != "merged"
        || !names_parent
        || !crate::car::is_landed(car)
    {
        return Err("the parent has no qualifying arrival from this merged car".into());
    }
    if car_metadata[crate::car::BACKLOG_ITEM] == member_id {
        return Err("the car's primary delivery edge contradicts the leave".into());
    }
    if let Some(answers) = car_metadata.get(crate::car::ALSO_ANSWERS)
        && answers.as_array().is_none_or(|answers| {
            answers.len() > MAX_MEMBERS
                || answers.iter().any(|id| {
                    id.as_str()
                        .is_none_or(|id| uuid::Uuid::parse_str(id).is_err() || id == member_id)
                })
        })
    {
        return Err("the car's committed delivery edges contradict or obscure the leave".into());
    }
    let merge_ref = car_metadata["merge_ref"]
        .as_str()
        .filter(|sha| {
            (7..=64).contains(&sha.len()) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .ok_or("the closing car has no recorded merge ref")?;
    let evidence = json!({
        "parent": parent_id, "car": car_id, "merge_ref": merge_ref, "reason": reason
    });
    let exact_wait = crate::block::waits_on(&member.metadata) == Some(parent_id)
        && crate::block::waits_on_step(&member.metadata).is_none();
    if let Some(previous) = member.metadata.get(BUNDLE_LEFT) {
        if previous == &evidence && !exact_wait {
            return Ok(None);
        }
        return Err("the member already carries a bundle leave record".into());
    }
    if !exact_wait {
        return Err("the member no longer carries the exact whole-parent bundle wait".into());
    }

    let mut patch = crate::block::clear_patch(
        &member.metadata,
        "the merged bundle car explicitly left this member open",
        by,
        Some(&at.to_rfc3339()),
    );
    patch[BUNDLE_LEFT] = evidence;
    let mut command = crate::block::guarded(&member.metadata, patch, idempotency_key);
    for key in [BUNDLED_INTO, BUNDLE_LEFT, crate::block::WAITING_ON_CLEARED] {
        let value = member.metadata.get(key);
        command.expected.insert(
            key.to_owned(),
            Expected {
                present: value.is_some(),
                value: value.cloned().unwrap_or_default(),
            },
        );
    }
    Ok(Some(command))
}

/// The two proposals marshalling can make from admitted backlog items (00fa31bf).
pub enum MarshallingProposal<'a> {
    Car {
        items: &'a [Job],
        summary: &'a str,
        excludes: &'a str,
    },
    /// The caller resolved the owning registry and its publish door.
    DataOnly {
        item: &'a Job,
        registry: &'a str,
        publish_door: &'a str,
    },
}

/// A checked proposal. Creating a car or publishing data still requires
/// the corresponding door to recheck current state and authority.
#[derive(Debug, PartialEq, Eq)]
pub enum MarshallingPlan<'a> {
    Car {
        item_ids: Vec<JobId>,
        summary: &'a str,
        excludes: &'a str,
        trust_area: Option<&'a str>,
    },
    DataOnly {
        item_id: JobId,
        registry: &'a str,
        publish_door: &'a str,
    },
}

fn check_marshalling_item(item: &Job) -> Result<(), String> {
    if item.kind != "backlog-item" || item.status != JobStatus::Open {
        return Err(format!("{} is not an open backlog item", item.id));
    }
    if item.metadata.get(BUNDLE).is_some()
        || records_a_bundle(&item.metadata)
        || crate::block::waits_on(&item.metadata).is_some()
    {
        return Err(format!("{} already belongs to a bundle or waits", item.id));
    }
    Ok(())
}

/// The item's trust area as marshalling plans a car with it. The mark is
/// read by [`crate::trust_mark::read`], the gate's reading too (backlog
/// a3ecca05); the DECISION is this door's own and fails closed: a mark
/// that names no area is refused here on a car of any size.
fn marshalling_trust_area(item: &Job) -> Result<Option<&str>, String> {
    match crate::trust_mark::read(&item.metadata) {
        None => Ok(None),
        Some(mark) => mark
            .area
            .map(Some)
            .ok_or_else(|| format!("{} has a trust mark without an area", item.id)),
    }
}

/// Check scope and item snapshots before marshalling asks any door to
/// write. A data-only proposal never falls through to a code car.
pub fn plan_marshalling(proposal: MarshallingProposal<'_>) -> Result<MarshallingPlan<'_>, String> {
    match proposal {
        MarshallingProposal::Car {
            items,
            summary,
            excludes,
        } => {
            let (first, rest) = items.split_first().ok_or("a car needs at least one item")?;
            if let Some(why) = size_refusal(rest.len()) {
                return Err(why);
            }
            let (summary, excludes) = (summary.trim(), excludes.trim());
            if summary.is_empty() || excludes.is_empty() {
                return Err("a car needs a summary and excludes".into());
            }
            let area = non_empty(&first.metadata, "area").ok_or("a car needs a recorded area")?;
            let trust_area = marshalling_trust_area(first)?;
            let mut item_ids = Vec::with_capacity(items.len());
            for item in items {
                check_marshalling_item(item)?;
                if item_ids.contains(&item.id) {
                    return Err(format!("{} is named twice", item.id));
                }
                if item.partition != first.partition {
                    return Err(format!("{} is in a different partition", item.id));
                }
                if non_empty(&item.metadata, "area") != Some(area) {
                    return Err(format!("{} is outside the car's recorded area", item.id));
                }
                if marshalling_trust_area(item)? != trust_area {
                    return Err(format!("{} is outside the car's trust area", item.id));
                }
                item_ids.push(item.id);
            }
            Ok(MarshallingPlan::Car {
                item_ids,
                summary,
                excludes,
                trust_area,
            })
        }
        MarshallingProposal::DataOnly {
            item,
            registry,
            publish_door,
        } => {
            check_marshalling_item(item)?;
            let (registry, publish_door) = (registry.trim(), publish_door.trim());
            if registry.is_empty() || publish_door.is_empty() {
                return Err("a data-only item needs a registry and its publish door".into());
            }
            Ok(MarshallingPlan::DataOnly {
                item_id: item.id,
                registry,
                publish_door,
            })
        }
    }
}

/// The analyst's explicit evidence for why items belong in one change.
/// Values are compared exactly after trimming. No title or defect-class
/// heuristic stands in for a recorded affinity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BundleAffinity<'a> {
    pub crate_name: &'a str,
    pub door: &'a str,
    pub invariant: &'a str,
}

/// A snapshot from the Ready build queue with independently estimated size.
pub struct BundleCandidate<'a> {
    pub item: &'a Job,
    pub affinity: BundleAffinity<'a>,
    pub estimated_lines: u32,
}

/// Advisory grouping only. The approval door must still read current
/// item eligibility and apply its authority and trust checks.
#[derive(Debug, PartialEq, Eq)]
pub struct BundleSuggestion<'a> {
    pub item_ids: Vec<JobId>,
    pub area: &'a str,
    pub trust_area: Option<&'a str>,
    pub affinity: BundleAffinity<'a>,
    pub estimated_lines: u64,
}

/// Group supplied candidates by area, partition, trust area and affinity
/// (5dd77f43). Members stay in input order, and a suggestion keeps its
/// place by the first member's position. Start a new suggestion at the
/// car item cap and leave singletons available for individual work.
/// Missing evidence or a duplicate snapshot refuses the pass before a
/// caller receives any suggestions.
pub fn suggest_bundles<'a>(
    candidates: &[BundleCandidate<'a>],
) -> Result<Vec<BundleSuggestion<'a>>, String> {
    use std::collections::{HashMap, HashSet};

    let mut seen = HashSet::with_capacity(candidates.len());
    let mut latest = HashMap::new();
    let mut suggestions: Vec<BundleSuggestion<'a>> = Vec::new();

    for candidate in candidates {
        let item = candidate.item;
        check_marshalling_item(item)?;
        if !seen.insert(item.id) {
            return Err(format!("{} is named twice", item.id));
        }
        let area = non_empty(&item.metadata, "area")
            .ok_or_else(|| format!("{} needs a recorded area", item.id))?;
        let trust_area = marshalling_trust_area(item)?;
        let affinity = BundleAffinity {
            crate_name: candidate.affinity.crate_name.trim(),
            door: candidate.affinity.door.trim(),
            invariant: candidate.affinity.invariant.trim(),
        };
        if [affinity.crate_name, affinity.door, affinity.invariant]
            .iter()
            .any(|part| part.is_empty())
        {
            return Err(format!("{} needs its crate, door and invariant", item.id));
        }

        let key = (item.partition, area, trust_area, affinity);
        let index = latest.entry(key).or_insert(suggestions.len());
        if *index == suggestions.len()
            || suggestions[*index].item_ids.len() == crate::car::BUNDLE_MAX_ITEMS
        {
            *index = suggestions.len();
            suggestions.push(BundleSuggestion {
                item_ids: Vec::new(),
                area,
                trust_area,
                affinity,
                estimated_lines: 0,
            });
        }
        let suggestion = &mut suggestions[*index];
        suggestion.item_ids.push(item.id);
        suggestion.estimated_lines += u64::from(candidate.estimated_lines);
    }
    suggestions.retain(|suggestion| suggestion.item_ids.len() > 1);
    Ok(suggestions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{Job, JobStatus, Priority, Subject};

    const PARENT: &str = "9be5e1b3-00bd-47eb-88c9-d255dfa21064";
    const A: &str = "ee7ef18b-92a5-40de-b0f9-75b75937992a";
    const B: &str = "f82a6534-de44-4394-9ef8-0ba80fd59e7d";
    const OTHER: &str = "37ac46f4-0760-4011-9379-0737b4000beb";

    #[test]
    fn only_the_exact_whole_parent_wait_names_a_parent_to_raise() {
        let parent = JobId::from_uuid(Uuid::parse_str(PARENT).unwrap());
        let shape = |into: &str, on: &str, step: &str| {
            json!({BUNDLED_INTO: into, crate::block::WAITING_ON: on,
                   crate::block::WAITING_ON_STEP: step})
        };
        assert_eq!(waiting_parent(&shape(PARENT, PARENT, "")), Some(parent));
        // A prefix, a wait on another packet, a wait on one step, an
        // edge with no wait, and a hand stamp are not the bundle's wait.
        for md in [
            shape(&PARENT[..8], &PARENT[..8], ""),
            shape(PARENT, OTHER, ""),
            shape(PARENT, PARENT, "build"),
            json!({BUNDLED_INTO: PARENT}),
            json!({BUNDLED_INTO: {"bundle": "creds"}, crate::block::WAITING_ON: PARENT}),
        ] {
            assert_eq!(waiting_parent(&md), None, "{md}");
        }
        let a = JobId::from_uuid(Uuid::parse_str(A).unwrap());
        assert!(lists_member(&json!({BUNDLE: {"members": [A, B]}}), &a));
        assert!(!lists_member(&json!({BUNDLE: {"members": [&A[..8]]}}), &a));
        assert!(!lists_member(&json!({}), &a));
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn bundle_park_accounts_for_every_member_once() {
        let metadata = json!({ BUNDLE: record(&ids(&[A, B]), "one handler", "agent", "t") });
        let covers = |answered: &[&str], leaves: Value| {
            checked_park_coverage(PARENT, &metadata, Some(&json!(answered)), Some(&leaves))
        };
        let missing = covers(&[A], json!([])).unwrap_err();
        assert!(missing.contains(B));
        assert!(missing.contains("--park-also-answers"));
        assert!(missing.contains("record a leave reason for each member left open"));
        let leave = json!([{ "member": B, "reason": "needs separate proof" }]);
        assert!(covers(&[A], leave.clone()).is_ok());
        assert!(covers(&[A, B], leave).unwrap_err().contains(B));
        let outsider = json!([{ "member": OTHER, "reason": "unrelated" }]);
        assert!(covers(&[A, B], outsider).unwrap_err().contains(OTHER));
        let blank = json!([{ "member": B, "reason": "  " }]);
        assert!(covers(&[A], blank).unwrap_err().contains(B));
        let twice = json!([{ "member": B, "reason": "one" }, { "member": B, "reason": "two" }]);
        assert!(covers(&[A], twice).unwrap_err().contains(B));
        assert!(covers(&[A, A, B], json!([])).unwrap_err().contains(A));
        let long = json!([{ "member": B, "reason": "x".repeat(WHY_MAX_CHARS + 1) }]);
        assert!(covers(&[A], long).unwrap_err().contains(B));
        let corrupt = json!({ BUNDLE: { "members": [A, 42] } });
        assert!(checked_park_coverage(PARENT, &corrupt, Some(&json!([A])), None).is_err());
    }

    /// The two keys read back exactly what the writers put: the parent's
    /// members, and a member's parent.
    #[test]
    fn a_record_reads_back_its_members_and_a_member_its_parent() {
        let md = json!({ BUNDLE: record(&ids(&[A, B]), "one handler", "agent-claude-b", "t") });
        assert_eq!(members(&md), Some(vec![A, B]));
        assert_eq!(members(&json!({})), None);
        let member = json!({ BUNDLED_INTO: PARENT });
        assert_eq!(bundled_into(&member), Some(PARENT));
        assert_eq!(bundled_into(&json!({ BUNDLED_INTO: " " })), None);
    }

    fn explicit_leave_fixture() -> (Job, Value, Value) {
        let mut member = marshalling_item("policy");
        member.id = JobId::from_uuid(uuid::Uuid::parse_str(A).unwrap());
        member.metadata = crate::block::block_patch(
            PARENT,
            None,
            "approved bundle",
            "agent",
            "2026-12-04T10:06:00Z",
        );
        member.metadata[BUNDLED_INTO] = json!(PARENT);
        let parent = json!({
            "id": PARENT,
            "kind": "backlog-item",
            "status": "closed",
            "metadata": { BUNDLE: record(&ids(&[A, B]), "shared work", "agent", "t") },
            "steps": [{
                "spec_slug": "build",
                "status": "completed",
                "completed_by": "automation:rule:complete-feedback-branch-on-car-merged",
                "metadata": { "arrived_from": {
                    "by_rule": "complete-feedback-branch-on-car-merged", "car": OTHER, "outcome": "merged"
                }},
            }],
        });
        let car = json!({
            "id": OTHER, "kind": "ship-a-change", "status": "closed",
            "metadata": {"outcome": "merged", "merge_ref": "9e19c7118ac9", "backlog_item": PARENT,
                         "also_answers": [B]},
        });
        (member, parent, car)
    }

    fn plan_explicit_leave(
        member: &Job,
        parent: &Value,
        car: &Value,
    ) -> Result<Option<Command>, String> {
        plan_bundle_left(
            member,
            parent,
            car,
            (
                JobId::from_uuid(uuid::Uuid::parse_str(A).unwrap()),
                "separate work",
            ),
            "rule:jobs-clear-waiting-on",
            "2026-12-04T10:06:00Z".parse().unwrap(),
            uuid::Uuid::parse_str("0b24c3d1-8f68-43ca-9dc9-55a425a4dcff").unwrap(),
        )
    }

    #[test]
    fn explicit_leave_plans_one_guarded_wait_clear_and_open_member_receipt() {
        let (member, parent, car) = explicit_leave_fixture();
        let command = plan_explicit_leave(&member, &parent, &car)
            .unwrap()
            .unwrap();
        assert!(command.matches(&member));
        command.validate().unwrap();
        assert_eq!(
            command.patch["bundle_left"],
            json!({
                "parent": PARENT, "car": OTHER, "merge_ref": "9e19c7118ac9", "reason": "separate work"
            })
        );
        let applied = command.apply(&member).unwrap();
        assert_eq!(applied.status, JobStatus::Open);
        assert_eq!(bundled_into(&applied.metadata), Some(PARENT));
        assert_eq!(crate::block::waits_on(&applied.metadata), None);
        assert!(
            plan_explicit_leave(&applied, &parent, &car)
                .unwrap()
                .is_none()
        );

        for key in [
            BUNDLED_INTO,
            "waiting_on",
            "waiting_on_why",
            "waiting_on_cleared",
            "bundle_left",
        ] {
            let mut moved = member.clone();
            moved.metadata[key] = json!("another writer");
            assert!(!command.matches(&moved), "{key} was not guarded");
        }
    }

    #[test]
    fn explicit_leave_rejects_ambiguous_delivery_or_a_different_wait() {
        let (member, parent, car) = explicit_leave_fixture();
        let mut contradicted = car.clone();
        contradicted["metadata"]["also_answers"] = json!([A, B]);
        assert!(plan_explicit_leave(&member, &parent, &contradicted).is_err());
        let mut not_arrived = parent.clone();
        not_arrived["steps"][0]["metadata"]["arrived_from"]["car"] = json!(B);
        assert!(plan_explicit_leave(&member, &not_arrived, &car).is_err());
        let mut missing_ref = car.clone();
        missing_ref["metadata"]["merge_ref"] = Value::Null;
        assert!(plan_explicit_leave(&member, &parent, &missing_ref).is_err());
        let mut superseded = car.clone();
        superseded["metadata"][crate::car_supersede::SUPERSEDED_MARKER] = json!(true);
        assert!(plan_explicit_leave(&member, &parent, &superseded).is_err());
        let mut moved = member.clone();
        moved.metadata["waiting_on"] = json!(B);
        assert!(plan_explicit_leave(&moved, &parent, &car).is_err());
        let mut historical = member.clone();
        historical.metadata["bundle_left"] = json!({"parent": B});
        assert!(plan_explicit_leave(&historical, &parent, &car).is_err());
    }

    /// The member list is bounded, distinct and never the parent.
    #[test]
    fn the_member_list_is_bounded_distinct_and_never_the_parent() {
        assert!(checked_members(PARENT, &ids(&[A, B])).is_ok());
        assert!(checked_members(PARENT, &[]).is_err());
        let twice = checked_members(PARENT, &ids(&[A, B, A])).unwrap_err();
        assert!(twice.contains("ee7ef18b is named twice"), "{twice}");
        let own = checked_members(PARENT, &ids(&[A, PARENT])).unwrap_err();
        assert!(own.contains("not its own member"), "{own}");
        let many: Vec<String> = (0..=MAX_MEMBERS)
            .map(|i| format!("00000000-0000-4000-8000-{i:012}"))
            .collect();
        let over = checked_members(PARENT, &many).unwrap_err();
        assert!(over.contains("over the 5"), "{over}");
        assert!(checked_members(PARENT, &many[..MAX_MEMBERS]).is_ok());
    }

    /// THE LARGEST BUNDLE IS ONE CAR (review 68204a1f finding 1): the
    /// parent rides beside its members, so the members are the car's cap
    /// less one. A record past it could never be gated, and no verb
    /// resizes a record.
    #[test]
    fn the_largest_bundle_and_its_parent_fill_one_car() {
        use crate::car::BUNDLE_MAX_ITEMS;
        assert_eq!(MAX_MEMBERS + 1, BUNDLE_MAX_ITEMS);
        let six: Vec<String> = (0..BUNDLE_MAX_ITEMS)
            .map(|i| format!("00000000-0000-4000-8000-{i:012}"))
            .collect();
        let over = checked_members(PARENT, &six).unwrap_err();
        assert!(over.contains("6 members"), "{over}");
        assert!(over.contains("a car carries at most 6 items"), "{over}");
    }

    /// The why is required and bounded, and the block carrying it stays
    /// inside the block door's own bound at the longest why allowed.
    #[test]
    fn a_why_is_required_bounded_and_fits_the_block_door() {
        assert!(checked_why("  ").is_err());
        assert_eq!(checked_why(" same handler "), Ok("same handler"));
        let long = "x".repeat(WHY_MAX_CHARS + 1);
        assert!(checked_why(&long).unwrap_err().contains("over the 1000"));
        let longest = "x".repeat(WHY_MAX_CHARS);
        let why = block_why(PARENT, &longest);
        assert!(why.starts_with("bundled into 9be5e1b3"), "{why}");
        assert!(why.chars().count() <= crate::block::WHY_MAX_CHARS);
    }

    /// A first write lands only where the key is absent, on an open row,
    /// and is a command the conditional door accepts.
    #[test]
    fn a_first_write_lands_only_where_the_key_is_absent() {
        use boss_core::job::{Job, JobStatus, Priority, Subject};
        let command = first_write(BUNDLED_INTO, json!(PARENT), uuid::Uuid::new_v4());
        assert!(command.validate().is_ok(), "{:?}", command.validate());
        let mut job = Job::new(
            "backlog-item",
            Subject::new("custom", "/it/backlog"),
            "a member",
            "emp-1",
            Priority::Urgent,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap(),
        );
        job.status = JobStatus::Open;
        job.metadata = json!({ "area": "credentials" });
        assert!(command.matches(&job));
        let after = command.apply(&job).unwrap();
        assert_eq!(bundled_into(&after.metadata), Some(PARENT));
        assert_eq!(after.metadata["area"], "credentials", "other keys are kept");
        let mut taken = job.clone();
        taken.metadata = json!({ BUNDLED_INTO: OTHER });
        assert!(!command.matches(&taken), "another writer's parent stays");
    }

    /// THE PARENT: an open backlog item, not itself a member, not waiting
    /// on one of its members, and recording no OTHER bundle. Its record
    /// of the same members is a rerun, not a refusal.
    #[test]
    fn a_parent_is_an_open_item_holding_no_other_bundle() {
        let given = ids(&[A, B]);
        assert_eq!(
            parent_refusal("open", "backlog-item", &json!({}), &given),
            None
        );
        let closed = parent_refusal("closed", "backlog-item", &json!({}), &given).unwrap();
        assert!(closed.contains("is closed"), "{closed}");
        let car = parent_refusal("open", "ship-a-change", &json!({}), &given).unwrap();
        assert!(car.contains("not a backlog-item"), "{car}");
        let nested = json!({ BUNDLED_INTO: OTHER });
        let nested = parent_refusal("open", "backlog-item", &nested, &given).unwrap();
        assert!(nested.contains("does not nest"), "{nested}");
        let cycle = json!({ "waiting_on": &A[..8] });
        let cycle = parent_refusal("open", "backlog-item", &cycle, &given).unwrap();
        assert!(cycle.contains("waits on member ee7ef18b"), "{cycle}");
        let same = json!({ BUNDLE: record(&ids(&[B, A]), "w", "x", "t") });
        assert_eq!(parent_refusal("open", "backlog-item", &same, &given), None);
        let other = json!({ BUNDLE: record(&ids(&[A, OTHER]), "w", "x", "t") });
        let other = parent_refusal("open", "backlog-item", &other, &given).unwrap();
        assert!(other.contains("already records a bundle of 2"), "{other}");
    }

    /// A MEMBER: an open backlog item, not a parent, bundled into no
    /// other parent and waiting on nothing else. Already bundled into
    /// this parent and waiting on it is what a rerun finds.
    #[test]
    fn a_member_is_an_open_item_bound_to_nothing_else() {
        assert_eq!(
            member_refusal(PARENT, "open", "backlog-item", &json!({})),
            None
        );
        assert!(member_refusal(PARENT, "closed", "backlog-item", &json!({})).is_some());
        let parent = json!({ BUNDLE: record(&ids(&[OTHER]), "w", "x", "t") });
        let parent = member_refusal(PARENT, "open", "backlog-item", &parent).unwrap();
        assert!(parent.contains("does not nest"), "{parent}");
        let elsewhere = json!({ BUNDLED_INTO: OTHER });
        let elsewhere = member_refusal(PARENT, "open", "backlog-item", &elsewhere).unwrap();
        assert!(
            elsewhere.contains("already bundled into 37ac46f4"),
            "{elsewhere}"
        );
        let blocked = crate::block::block_patch(OTHER, Some("merged"), "w", "x", "t");
        let blocked = member_refusal(PARENT, "open", "backlog-item", &blocked).unwrap();
        assert!(
            blocked.contains("already waits on 37ac46f4:merged"),
            "{blocked}"
        );
        let on_step = crate::block::block_patch(PARENT, Some("build"), "w", "x", "t");
        assert!(
            member_refusal(PARENT, "open", "backlog-item", &on_step).is_some(),
            "a step-level wait on the parent is not the bundle's wait"
        );
        let mut done = crate::block::block_patch(PARENT, None, "w", "x", "t");
        done[BUNDLED_INTO] = json!(PARENT);
        assert_eq!(member_refusal(PARENT, "open", "backlog-item", &done), None);
    }

    /// The credentials pilot's hand stamp, copied from item 737b72f8's
    /// record on 2026-12-04: written before `boss bundle` existed, it
    /// names the bundle by title, not by a parent id.
    fn pilot_stamp() -> Value {
        json!({
            "builder": "agent-codex",
            "bundle": "boss-gcp root-door deposits: audit and receivers",
            "by": "agent-claude-b",
            "position": 1,
            "why": "David 2026-11-26 bundling pilot (5dd77f43 pilot_verdicts): build as \
                    consecutive cars in the stated order until c6e4d75e lands."
        })
    }

    /// A `bundled_into` this module cannot read as a parent id is still a
    /// bundle, never its absence (builder rule 21.2). Seven credentials
    /// pilot members were open and ready on 2026-12-04 carrying the hand
    /// stamp above, and every reader here answered "not bundled": the
    /// cluster pass offered them for a second bundle, and `boss bundle`
    /// wrote the new parent's record and blocked the member before its
    /// own first write of `bundled_into` refused against the stamp, so
    /// every rerun stopped at the same place.
    #[test]
    fn a_bundle_stamp_of_any_other_shape_is_never_read_as_none() {
        let given = ids(&[A]);
        for stamp in [pilot_stamp(), json!(" "), json!(7)] {
            let md = json!({ BUNDLED_INTO: stamp.clone() });
            assert!(records_a_bundle(&md), "{stamp}");
            let member = member_refusal(PARENT, "open", "backlog-item", &md)
                .unwrap_or_else(|| panic!("{stamp}: a stamped member joined a second bundle"));
            assert!(member.contains("already records a bundle"), "{member}");
            let parent = parent_refusal("open", "backlog-item", &md, &given)
                .unwrap_or_else(|| panic!("{stamp}: a stamped item became a parent"));
            assert!(parent.contains("does not nest"), "{parent}");

            let mut item = marshalling_item("credentials");
            item.metadata[BUNDLED_INTO] = stamp.clone();
            assert!(
                plan_marshalling(proposed_car(std::slice::from_ref(&item))).is_err(),
                "{stamp}: marshalling planned a car of a stamped member"
            );
            let other = marshalling_item("credentials");
            assert!(
                suggest_bundles(&[candidate(&other), candidate(&item)]).is_err(),
                "{stamp}: the cluster pass suggested a stamped member"
            );
        }
        assert!(!records_a_bundle(&json!({})));
        assert!(records_a_bundle(&json!({ BUNDLED_INTO: PARENT })));
    }

    fn marshalling_item(area: &str) -> Job {
        let mut job = Job::new(
            "backlog-item",
            Subject::new("custom", "bosspipeline"),
            "A change",
            "agent",
            Priority::Standard,
            chrono::NaiveDate::MIN,
        );
        job.status = JobStatus::Open;
        job.metadata = json!({ "area": area });
        job
    }

    fn proposed_car(items: &[Job]) -> MarshallingProposal<'_> {
        MarshallingProposal::Car {
            items,
            summary: "One shared change",
            excludes: "Unrelated changes",
        }
    }

    #[test]
    fn marshalling_keeps_every_proposed_car_item_in_order() {
        let items = [
            marshalling_item("delivery"),
            marshalling_item("delivery"),
            marshalling_item("delivery"),
        ];
        let item_ids: Vec<_> = items.iter().map(|item| item.id).collect();
        assert_eq!(
            plan_marshalling(proposed_car(&items)).unwrap(),
            MarshallingPlan::Car {
                item_ids,
                summary: "One shared change",
                excludes: "Unrelated changes",
                trust_area: None,
            }
        );
    }

    #[test]
    fn marshalling_refuses_duplicate_items_and_uses_the_car_cap() {
        let item = marshalling_item("delivery");
        assert!(plan_marshalling(proposed_car(&[item.clone(), item])).is_err());
        let mut items: Vec<_> = (0..crate::car::BUNDLE_MAX_ITEMS)
            .map(|_| marshalling_item("delivery"))
            .collect();
        assert!(plan_marshalling(proposed_car(&items)).is_ok());
        items.push(marshalling_item("delivery"));
        assert!(plan_marshalling(proposed_car(&items)).is_err());
        assert!(plan_marshalling(proposed_car(&[])).is_err());
    }

    #[test]
    fn marshalling_requires_one_area_and_preserves_one_trust_area() {
        let mut first = marshalling_item("delivery");
        let mut second = marshalling_item("jobs");
        assert!(plan_marshalling(proposed_car(&[first.clone(), second.clone()])).is_err());
        second.metadata["area"] = json!("delivery");
        first.metadata["trust_boundary"] = json!({ "area": "policy" });
        assert!(plan_marshalling(proposed_car(&[first.clone(), second.clone()])).is_err());
        second.metadata["trust_boundary"] = json!({ "area": "credentials" });
        assert!(plan_marshalling(proposed_car(&[first.clone(), second.clone()])).is_err());
        second.metadata["trust_boundary"] = json!("mark without an area");
        assert!(plan_marshalling(proposed_car(&[first.clone(), second.clone()])).is_err());
        second.metadata["trust_boundary"] = json!({ "area": "policy" });
        assert!(matches!(
            plan_marshalling(proposed_car(&[first, second])),
            Ok(MarshallingPlan::Car {
                trust_area: Some("policy"),
                ..
            })
        ));
    }

    /// MARSHALLING'S DECISION, characterised (backlog a3ecca05, design
    /// 543c7ee1): a mark that names no area is refused on a car of ONE
    /// item too, in every stored shape the one reading
    /// ([`crate::trust_mark::read`]) calls arealess. Gate admission also
    /// refuses a one-item car with no recorded area, even with a hold.
    #[test]
    fn marshalling_refuses_an_arealess_mark_even_on_a_one_item_car() {
        for mark in [
            json!(true),
            json!("mark without an area"),
            json!({ "reason": "no area named" }),
            json!({ "area": " " }),
        ] {
            let mut item = marshalling_item("delivery");
            item.metadata[crate::trust_mark::KEY] = mark.clone();
            assert!(
                matches!(
                    crate::trust_mark::read(&item.metadata),
                    Some(crate::trust_mark::TrustMark { area: None, .. })
                ),
                "{mark} reads as a mark naming no area"
            );
            let why = plan_marshalling(proposed_car(std::slice::from_ref(&item))).unwrap_err();
            assert!(why.contains("trust mark without an area"), "{mark}: {why}");
        }
        let mut named = marshalling_item("delivery");
        named.metadata[crate::trust_mark::KEY] = json!({ "area": "policy" });
        assert!(matches!(
            plan_marshalling(proposed_car(std::slice::from_ref(&named))),
            Ok(MarshallingPlan::Car {
                trust_area: Some("policy"),
                ..
            })
        ));
    }

    #[test]
    fn marshalling_uses_only_the_explicit_data_destination() {
        let item = marshalling_item("delivery");
        assert_eq!(
            plan_marshalling(MarshallingProposal::DataOnly {
                item: &item,
                registry: "workflows",
                publish_door: "publish-a-protocol",
            })
            .unwrap(),
            MarshallingPlan::DataOnly {
                item_id: item.id,
                registry: "workflows",
                publish_door: "publish-a-protocol",
            }
        );
        assert!(
            plan_marshalling(MarshallingProposal::DataOnly {
                item: &item,
                registry: "workflows",
                publish_door: " ",
            })
            .is_err()
        );
    }

    #[test]
    fn marshalling_refuses_closed_or_already_bundle_owned_items() {
        let mut item = marshalling_item("delivery");
        item.status = JobStatus::Closed;
        assert!(plan_marshalling(proposed_car(&[item.clone()])).is_err());
        item.status = JobStatus::Open;
        item.metadata[BUNDLED_INTO] = json!(PARENT);
        assert!(plan_marshalling(proposed_car(&[item])).is_err());
    }

    fn candidate(item: &Job) -> BundleCandidate<'_> {
        BundleCandidate {
            item,
            affinity: BundleAffinity {
                crate_name: "boss-jobs",
                door: "return",
                invariant: "same packet",
            },
            estimated_lines: 12,
        }
    }

    #[test]
    fn bundle_suggestions_use_explicit_affinity_and_keep_trust_and_partitions_apart() {
        let jobs: Vec<_> = (0..2).map(|_| marshalling_item("jobs")).collect();
        let mut marked = marshalling_item("delivery");
        marked.metadata["trust_boundary"] = json!({ "area": "policy" });
        let mut shadow = marshalling_item("delivery");
        shadow.partition = boss_core::partition::Partition::Shadow;
        let same_area = [
            marshalling_item("delivery"),
            marshalling_item("delivery"),
            marshalling_item("delivery"),
            marshalling_item("delivery"),
            marshalling_item("delivery"),
        ];
        let mut candidates = vec![candidate(&same_area[0]), candidate(&jobs[0])];
        candidates.push(candidate(&marked));
        candidates.push(candidate(&shadow));
        let mut other_crate = candidate(&same_area[2]);
        other_crate.affinity.crate_name = "boss-core";
        let mut other_door = candidate(&same_area[3]);
        other_door.affinity.door = "claim";
        let mut other_invariant = candidate(&same_area[4]);
        other_invariant.affinity.invariant = "different packet";
        candidates.extend([
            other_crate,
            other_door,
            other_invariant,
            candidate(&jobs[1]),
            candidate(&same_area[1]),
        ]);

        let suggested = suggest_bundles(&candidates).unwrap();
        assert_eq!(suggested.len(), 2);
        assert_eq!(suggested[0].item_ids, [same_area[0].id, same_area[1].id]);
        assert_eq!(suggested[1].item_ids, [jobs[0].id, jobs[1].id]);
        assert_eq!(suggested[0].estimated_lines, 24);
        assert_eq!(suggested[0].area, "delivery");
        assert_eq!(suggested[0].affinity.invariant, "same packet");
    }

    #[test]
    fn bundle_suggestions_split_at_the_car_cap_and_leave_singletons_out() {
        let cap = crate::car::BUNDLE_MAX_ITEMS;
        let items: Vec<_> = (0..(cap * 2 + 1))
            .map(|_| marshalling_item("delivery"))
            .collect();
        let candidates: Vec<_> = items.iter().map(candidate).collect();
        let suggested = suggest_bundles(&candidates).unwrap();
        assert_eq!(suggested.len(), 2);
        assert!(suggested.iter().all(|bundle| bundle.item_ids.len() == cap));
        let item_ids: Vec<_> = suggested
            .into_iter()
            .flat_map(|bundle| bundle.item_ids)
            .collect();
        assert!(
            item_ids
                .into_iter()
                .eq(items[..cap * 2].iter().map(|job| job.id))
        );
    }

    #[test]
    fn bundle_suggestions_refuse_ambiguous_or_unusable_inputs() {
        let item = marshalling_item("delivery");
        let mut incomplete = candidate(&item);
        incomplete.affinity.door = " ";
        assert!(suggest_bundles(&[incomplete]).is_err());
        assert!(suggest_bundles(&[candidate(&item), candidate(&item)]).is_err());

        let mut malformed_mark = marshalling_item("delivery");
        malformed_mark.metadata["trust_boundary"] = json!(true);
        assert!(suggest_bundles(&[candidate(&item), candidate(&malformed_mark)]).is_err());
        let mut waiting = marshalling_item("delivery");
        waiting.metadata[BUNDLED_INTO] = json!(PARENT);
        assert!(suggest_bundles(&[candidate(&item), candidate(&waiting)]).is_err());
    }
}
