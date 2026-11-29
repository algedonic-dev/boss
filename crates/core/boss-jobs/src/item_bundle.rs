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

use serde_json::{Map, Value, json};

use crate::conditional_metadata::{Command, Expected};

/// The parent's record: `{members, why, approved_by, at}`.
pub const BUNDLE: &str = "bundle";
/// A member's edge to its parent: the parent's full id.
pub const BUNDLED_INTO: &str = "bundled_into";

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

/// The parent a member is bundled into, when it is.
pub fn bundled_into(metadata: &Value) -> Option<&str> {
    non_empty(metadata, BUNDLED_INTO)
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

#[cfg(test)]
mod tests {
    use super::*;

    const PARENT: &str = "9be5e1b3-00bd-47eb-88c9-d255dfa21064";
    const A: &str = "ee7ef18b-92a5-40de-b0f9-75b75937992a";
    const B: &str = "f82a6534-de44-4394-9ef8-0ba80fd59e7d";
    const OTHER: &str = "37ac46f4-0760-4011-9379-0737b4000beb";

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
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
}
