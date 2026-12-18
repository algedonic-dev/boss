//! A row that merely shares a step's name with a linked-step rule is not
//! that rule's parent, and nothing protected today is let go for it
//! (backlog 6c9e0a57, part 1).
//!
//! `jobs.complete_linked_step` draws parent -> child edges into the
//! passkey rule (`boss_jobs::publish_passkey`). Its parent was every live
//! row with a step of the right NAME, so the tenant row
//! `publish-a-blog-post`, whose `publish` step a person completes, was
//! judged passkey-protected through
//! `complete-protocol-publish-on-publish-workflow-answered` and no door
//! could publish it: David signed ops-request 03144bb7 on 2026-12-16 and
//! the publish was refused 409.
//!
//! The parent is now narrowed by the kinds the rule's own `target_when`
//! admits — the predicate the handler evaluates over the linked packet
//! before it completes anything, so a kind outside it is one the rule
//! cannot complete. This is a security boundary, so these pin both sides:
//!
//! 1. over the tree's own rows and rules, no platform row loses its
//!    passkey to the narrowing;
//! 2. a row that shares only the step's name is not protected;
//! 3. a rule whose reach cannot be read still protects every row with
//!    the step's name;
//! 4. the reader admits every kind the handler's evaluator admits;
//! 5. no rule write through the HTTP doors can narrow a protected kind
//!    out (the pairs `removed_protected_edges` names are refused there).

use std::collections::BTreeMap;

use boss_dispatcher::rules::expr::{self, Context, NoHelpers, Value as Dsl};
use boss_dispatcher::rules::registry::parse_raw_dir;
use boss_jobs::publish_passkey::{edges, protected_kinds, removed_protected_edges};
use boss_jobs::registry::WorkflowSpec;
use serde_json::{Value, json};

const ANSWER_RULE: &str = "complete-protocol-publish-on-publish-workflow-answered";

/// The authored rules in the shape `GET /api/dispatcher/rules` serves
/// and the HTTP rule doors judge: each rule as its `RawRule`.
fn shipped_rules() -> Vec<Value> {
    parse_raw_dir(&boss_testing::dispatcher_rules_dir())
        .expect("the rule directory parses")
        .rules
        .iter()
        .map(|r| serde_json::to_value(r).expect("a rule is JSON"))
        .collect()
}

fn platform_rows() -> Vec<WorkflowSpec> {
    boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
        .expect("the platform workflow bundle parses")
}

/// `rules` with the answer rule's `target_when` set to `spelled` — the
/// raw arg as a rule row carries it — or removed.
fn with_reach(rules: &[Value], spelled: Option<&str>) -> Vec<Value> {
    let mut touched = 0;
    let out = rules
        .iter()
        .cloned()
        .map(|mut rule| {
            if rule["name"] == ANSWER_RULE {
                let args = rule["do"][0]["args"].as_object_mut().expect("args");
                args.remove("target_when");
                if let Some(s) = spelled {
                    args.insert("target_when".into(), json!(s));
                }
                touched += 1;
            }
            rule
        })
        .collect();
    assert_eq!(touched, 1, "{ANSWER_RULE} ships once");
    out
}

/// Every rule judged by step name alone, as the judge read them before
/// this car.
fn by_step_name_alone(rules: &[Value]) -> Vec<Value> {
    rules
        .iter()
        .cloned()
        .map(|mut rule| {
            for step in rule["do"].as_array_mut().into_iter().flatten() {
                if let Some(args) = step["args"].as_object_mut() {
                    args.remove("target_when");
                }
            }
            rule
        })
        .collect()
}

fn protected(rules: &[Value], rows: &[WorkflowSpec]) -> BTreeMap<String, String> {
    protected_kinds(rows, &edges(rules, rows))
}

/// The shape of the live tenant row: a task step named `publish`, no
/// `ops_verb`, completed by a person, and no presence anywhere.
fn blog_post() -> WorkflowSpec {
    boss_jobs::seed_loader::parse_workflows(
        r#"[[workflow]]
kind = "publish-a-blog-post"
label = "Publish a blog post"
category = "marketing"
subject_kinds = ["custom"]
owning_team = "tenant"

[[workflow.step]]
title = "draft"
kind = "task"
ready_when = "true"
fields = [{ name = "head_sha", field_type = "string", required = true }]

[[workflow.step]]
title = "publish"
kind = "task"
ready_when = "steps.draft.done"
metadata_defaults = { procedure = "Merge the branch, then record the sha." }
fields = [{ name = "merge_sha", field_type = "string", required = true }]

[[workflow.step]]
title = "published"
kind = "outcome"
ready_when = "steps.publish.done"
metadata_defaults = { outcome_kind = "completed" }
terminal = { outcome = "published" }
"#,
        "tenant",
        "fixture.toml",
    )
    .expect("the fixture row parses")
    .remove(0)
}

#[test]
fn no_platform_row_loses_its_passkey_to_the_narrowing() {
    let rows = platform_rows();
    let rules = shipped_rules();
    let before = protected(&by_step_name_alone(&rules), &rows);
    let after = protected(&rules, &rows);
    // Controls: a presence row; two rows protected through the answer
    // rule alone, so a narrowing that dropped them could not hide; and
    // one no edge reaches, so the comparison is not over everything.
    for kind in ["publish-a-protocol", "workflow-design", "publish-request"] {
        assert!(before.contains_key(kind), "{kind}: {before:?}");
    }
    for kind in ["workflow-design", "publish-request"] {
        assert!(before[kind].contains(ANSWER_RULE), "{}", before[kind]);
    }
    assert!(!before.contains_key("backlog-item"), "{before:?}");

    let changed: Vec<String> = rows
        .iter()
        .map(|r| r.kind.as_str())
        .filter(|k| before.contains_key(*k) != after.contains_key(*k))
        .map(|k| {
            format!(
                "{k}: was {:?}, is {:?}",
                before.get(k).map(String::as_str).unwrap_or("unprotected"),
                after.get(k).map(String::as_str).unwrap_or("unprotected"),
            )
        })
        .collect();
    assert!(
        changed.is_empty(),
        "these platform rows changed their passkey answer:\n{}",
        changed.join("\n")
    );
}

#[test]
fn a_row_that_only_shares_the_steps_name_is_not_protected() {
    let mut rows = platform_rows();
    rows.push(blog_post());
    let rules = shipped_rules();
    // Control: by step name alone it is, through this rule — the 409.
    let before = protected(&by_step_name_alone(&rules), &rows);
    assert!(
        before["publish-a-blog-post"].contains(ANSWER_RULE),
        "{before:?}"
    );
    let after = protected(&rules, &rows);
    assert_eq!(after.get("publish-a-blog-post"), None);
    // ...and a presence step of its own still protects it.
    let blog = rows.last_mut().expect("the blog row");
    blog.steps[0].assurance_required = Some(boss_core::job::Assurance::Presence);
    assert!(protected(&rules, &rows).contains_key("publish-a-blog-post"));
}

#[test]
fn a_rule_whose_reach_cannot_be_read_still_protects() {
    let mut rows = platform_rows();
    rows.push(blog_post());
    let rules = shipped_rules();
    let unreadable = [
        // No predicate: the link follows any id a filer wrote.
        None,
        // Not a literal: the predicate itself comes off the event.
        Some("metadata.target_when"),
        Some(r#"concat("kind = ", "x")"#),
        Some("1"),
        // A literal that does not parse, or parses to no kind test.
        Some(r#""""#),
        Some(r#""kind = ""#),
        Some(r#""status = \"open\"""#),
        Some(r#""true""#),
        // One open arm of an OR opens the whole predicate.
        Some(r#""kind = \"publish-a-protocol\" OR status = \"open\"""#),
        // A negation admits every other kind.
        Some(r#""kind != \"publish-a-protocol\"""#),
        Some(r#""NOT (kind = \"publish-a-protocol\")""#),
        Some(r#""NOT (kind != \"publish-a-protocol\")""#),
        // Another field is not the packet's kind, and a kind compared
        // with anything but a string literal names nothing.
        Some(r#""metadata.kind = \"publish-a-protocol\"""#),
        Some(r#""workflow_kind = \"publish-a-protocol\"""#),
        Some(r#""kind = metadata.kind""#),
        Some(r#""kind >= \"publish-a-protocol\"""#),
    ];
    let released: Vec<&Option<&str>> = unreadable
        .iter()
        .filter(|spelled| {
            !protected(&with_reach(&rules, **spelled), &rows).contains_key("publish-a-blog-post")
        })
        .collect();
    assert!(
        released.is_empty(),
        "unreadable, yet read as a narrowing: {released:?}"
    );
}

#[test]
fn a_kind_the_predicate_admits_keeps_its_edge() {
    let mut rows = platform_rows();
    rows.push(blog_post());
    let rules = shipped_rules();
    for (spelled, admitted) in [
        (r#""kind = \"publish-a-blog-post\"""#, true),
        (r#""\"publish-a-blog-post\" = kind""#, true),
        (
            r#""kind = \"publish-a-protocol\" OR kind = \"publish-a-blog-post\"""#,
            true,
        ),
        (
            r#""status = \"open\" AND kind = \"publish-a-blog-post\"""#,
            true,
        ),
        (
            r#""status = \"open\" AND kind = \"publish-a-protocol\"""#,
            false,
        ),
        (
            r#""(status = \"open\" OR kind = \"x\") AND kind = \"publish-a-protocol\"""#,
            false,
        ),
    ] {
        assert_eq!(
            protected(&with_reach(&rules, Some(spelled)), &rows)
                .contains_key("publish-a-blog-post"),
            admitted,
            "{spelled}"
        );
    }
}

/// The reader's narrowing is true only because the handler evaluates the
/// same arg over the linked packet and completes nothing when it is
/// false (`an_external_step_completion_cannot_deliver_a_verdictless_reviewer`
/// in boss-dispatcher-handlers pins that refusal). So over every shipped
/// linked-step rule and every row: a kind the evaluator admits and whose
/// row has the step keeps its edge.
#[test]
fn every_kind_the_shipped_predicate_admits_is_still_a_parent() {
    let mut rows = platform_rows();
    rows.push(blog_post());
    let rules = shipped_rules();
    let drawn = edges(&rules, &rows);
    let rule = rules
        .iter()
        .find(|r| r["name"] == ANSWER_RULE)
        .expect("the answer rule ships");
    let source = rule["do"][0]["args"]["target_when"]
        .as_str()
        .expect("the answer rule says which kinds it may complete");
    let expr::Expr::Literal(Dsl::String(predicate)) = expr::parse(source).expect("an arg") else {
        panic!("target_when is a string literal: {source}");
    };
    let predicate = expr::parse(&predicate).expect("the predicate parses");
    let admits = |kind: &str| {
        let payload = json!({ "kind": kind, "status": "open", "metadata": {} });
        expr::eval(
            &predicate,
            &Context {
                payload: &payload,
                helpers: &NoHelpers,
            },
        ) == Ok(Dsl::Bool(true))
    };
    assert!(
        admits("publish-a-protocol"),
        "the packet the link was made for"
    );
    for row in rows
        .iter()
        .filter(|r| r.steps.iter().any(|s| s.title == "publish"))
    {
        let is_parent = drawn
            .iter()
            .any(|e| e.parent == row.kind && e.via == format!("dispatcher rule {ANSWER_RULE}"));
        assert_eq!(is_parent, admits(&row.kind), "{}", row.kind);
    }
}

/// The HTTP rule doors refuse whatever `removed_protected_edges` names,
/// so the edge cannot be cut first and the row republished after.
#[test]
fn a_rule_write_cannot_narrow_a_protected_kind_out() {
    let mut rows = platform_rows();
    rows.push(blog_post());
    let shipped = shipped_rules();
    let cut = |before: &[Value], after: &[Value]| -> Vec<String> {
        let mut pairs: Vec<String> = removed_protected_edges(before, after, &rows)
            .into_iter()
            .map(|(e, _)| format!("{} -> {}", e.parent, e.child))
            .collect();
        pairs.sort();
        pairs
    };
    // Narrower than shipped, and retired: both named. publish-a-protocol
    // keeps its pair through its own spawn rule.
    let narrower = with_reach(&shipped, Some(r#""kind = \"publish-a-protocol\"""#));
    let both = vec![
        "publish-request -> ops-request",
        "workflow-design -> ops-request",
    ];
    assert_eq!(cut(&shipped, &narrower), both);
    let retired: Vec<Value> = shipped
        .iter()
        .filter(|r| r["name"] != ANSWER_RULE)
        .cloned()
        .collect();
    assert_eq!(cut(&shipped, &retired), both);
    // Widening is free; narrowing back is then refused for every row the
    // wide rule reached, the tenant's included — that road is a car's.
    let wide = with_reach(&shipped, None);
    assert_eq!(cut(&shipped, &wide), Vec::<String>::new());
    assert_eq!(
        cut(&wide, &shipped),
        vec!["publish-a-blog-post -> ops-request"]
    );
}
