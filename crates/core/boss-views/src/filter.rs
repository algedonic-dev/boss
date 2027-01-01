//! View filters, on top of the shared `boss-expr` DSL.
//!
//! One consumer of that DSL among several; the roster lives in the
//! DSL's own header, where a test holds it to the manifests that
//! decide it (`the_header_names_every_crate_that_depends_on_the_dsl`).
//! An ordinal here would be a second, unpinned copy of that count —
//! this one said `third` while there were four (backlog f1bfc954).
//! Reusing the DSL rather than inventing a filter language is the
//! whole reason this phase needs no sandbox:
//! the grammar has no loops, no recursion and no Turing-completeness,
//! so an operator-authored predicate provably terminates. Q3 of the
//! review deferred agent-written code precisely because *that* needs
//! infrastructure for running user code safely; this does not.

use boss_expr::{BinaryOp, Context, Expr, NoHelpers, Value};

use crate::error::ViewsError;
use crate::pushdown::flip;
use crate::types::ViewSource;

/// Refuse a filter its author should fix now, before it is saved: one
/// that does not parse, or one comparing a Job's priority with text that
/// names no priority, which would match nothing and look like an empty
/// queue. A View saved before this rule still opens.
pub fn check(filter: &str, source: ViewSource) -> Result<(), ViewsError> {
    fn unnamed(expr: &Expr) -> Option<&str> {
        match expr {
            Expr::BinaryOp(BinaryOp::And | BinaryOp::Or, l, r) => unnamed(l).or_else(|| unnamed(r)),
            Expr::BinaryOp(op, l, r) => priority_text(*op, l, r)
                .map(|(_, text)| text)
                .filter(|text| boss_core::priority::numbers_named(text).is_none()),
            Expr::UnaryOp(_, inner) => unnamed(inner),
            _ => None,
        }
    }
    let compiled = compile(filter)?;
    match compiled.as_ref().and_then(unnamed) {
        Some(text) if source == ViewSource::Jobs => Err(ViewsError::InvalidFilter(format!(
            "`{text}` names no priority: compare it with a number from 0 to {} or a band's name",
            boss_core::priority::MAX
        ))),
        _ => Ok(()),
    }
}

/// [`compile`], as `source` is asked it. A Job's priority is a number, so
/// text compared with it becomes the numbers it names (backlog 9ca42fe5,
/// design 67f17da0 D7): `priority = "high"` is the High band, and a View
/// saved with an old word finds the packets that word was stored for.
pub fn compile_for(filter: &str, source: ViewSource) -> Result<Option<Expr>, ViewsError> {
    let compiled = compile(filter)?;
    Ok(match source {
        ViewSource::Jobs => compiled.map(priority_as_numbers),
        ViewSource::Subjects | ViewSource::Steps | ViewSource::Events => compiled,
    })
}

/// `priority <op> "<text>"` in either order, read from priority's side.
fn priority_text<'a>(op: BinaryOp, l: &'a Expr, r: &'a Expr) -> Option<(BinaryOp, &'a str)> {
    let is_priority = |path: &[String]| matches!(path, [name] if name == "priority");
    match (l, r) {
        (Expr::Identifier(p), Expr::Literal(Value::String(s))) if is_priority(p) => Some((op, s)),
        (Expr::Literal(Value::String(s)), Expr::Identifier(p)) if is_priority(p) => {
            Some((flip(op), s))
        }
        _ => None,
    }
}

fn priority_as_numbers(expr: Expr) -> Expr {
    let to = |op, n: u16| {
        Expr::BinaryOp(
            op,
            Box::new(Expr::Identifier(vec!["priority".into()])),
            Box::new(Expr::Literal(Value::Int(n.into()))),
        )
    };
    let both = |op, l, r| Expr::BinaryOp(op, Box::new(l), Box::new(r));
    match expr {
        Expr::BinaryOp(op @ (BinaryOp::And | BinaryOp::Or), l, r) => {
            both(op, priority_as_numbers(*l), priority_as_numbers(*r))
        }
        Expr::UnaryOp(op, inner) => Expr::UnaryOp(op, Box::new(priority_as_numbers(*inner))),
        Expr::BinaryOp(op, l, r) => {
            let named = priority_text(op, &l, &r)
                .and_then(|(op, s)| Some((op, boss_core::priority::numbers_named(s)?)));
            match named {
                Some((BinaryOp::Eq, (low, high))) => both(
                    BinaryOp::And,
                    to(BinaryOp::Gte, low),
                    to(BinaryOp::Lte, high),
                ),
                Some((BinaryOp::Neq, (low, high))) => {
                    both(BinaryOp::Or, to(BinaryOp::Lt, low), to(BinaryOp::Gt, high))
                }
                Some((op @ (BinaryOp::Gte | BinaryOp::Lt), (low, _))) => to(op, low),
                Some((op @ (BinaryOp::Gt | BinaryOp::Lte), (_, high))) => to(op, high),
                _ => Expr::BinaryOp(op, l, r),
            }
        }
        other => other,
    }
}

/// Parse a filter, rejecting anything malformed.
pub fn compile(filter: &str) -> Result<Option<Expr>, ViewsError> {
    let trimmed = filter.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    boss_expr::parse(trimmed)
        .map(Some)
        .map_err(|e| ViewsError::InvalidFilter(e.to_string()))
}

/// Evaluate a compiled filter against one row.
///
/// A row that errors — an identifier the payload doesn't carry, a
/// comparison across types — is treated as **not matching** rather
/// than failing the whole View. One malformed row in ten thousand
/// should not blank the surface, and the alternative (propagate) makes
/// a View's success depend on the shape of data it did not choose.
///
/// The DSL requires strict booleans, so a filter that evaluates to a
/// string or an int does not match either; it is not truthy-coerced.
pub fn matches(expr: &Expr, row: &serde_json::Value) -> bool {
    let ctx = Context {
        payload: row,
        helpers: &NoHelpers,
    };
    matches!(boss_expr::eval(expr, &ctx), Ok(Value::Bool(true)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_filter_compiles_to_none() {
        assert!(compile("").unwrap().is_none());
        assert!(compile("   ").unwrap().is_none());
    }

    #[test]
    fn malformed_filter_is_rejected_at_compile() {
        let err = compile("status =").unwrap_err();
        assert!(matches!(err, ViewsError::InvalidFilter(_)));
    }

    #[test]
    fn matches_on_a_simple_comparison() {
        let e = compile("status = \"open\"").unwrap().unwrap();
        assert!(matches(&e, &json!({"status": "open"})));
        assert!(!matches(&e, &json!({"status": "closed"})));
    }

    #[test]
    fn combines_with_and_or_not() {
        let e = compile("status = \"open\" AND priority = \"high\"")
            .unwrap()
            .unwrap();
        assert!(matches(&e, &json!({"status": "open", "priority": "high"})));
        assert!(!matches(&e, &json!({"status": "open", "priority": "low"})));
    }

    /// Text compared with a Job's priority is the numbers it names, on
    /// either side and under every operator; the other sources' `priority`
    /// is theirs.
    #[test]
    fn a_text_priority_is_read_as_the_numbers_it_names() {
        for (filter, holds, not) in [
            (
                "priority = \"high\"",
                vec![400, 500, 699],
                vec![200, 399, 700],
            ),
            ("priority != \"high\"", vec![0, 399, 700], vec![400, 699]),
            ("priority = \"urgent\"", vec![800, 899], vec![700, 900]),
            ("priority = \"emergency\"", vec![900, 1000], vec![899]),
            ("priority >= \"high\"", vec![400, 1000], vec![399]),
            ("priority > \"high\"", vec![700], vec![699]),
            ("\"high\" > priority", vec![399], vec![400]),
            ("priority <= \"high\"", vec![0, 699], vec![700]),
            ("NOT (priority = \"high\")", vec![700], vec![500]),
            (
                "priority = 500 OR priority = \"critical\"",
                vec![500, 700],
                vec![501],
            ),
        ] {
            let e = compile_for(filter, ViewSource::Jobs).unwrap().unwrap();
            for n in holds {
                assert!(matches(&e, &json!({"priority": n})), "{filter}: {n}");
            }
            for n in not {
                assert!(!matches(&e, &json!({"priority": n})), "{filter}: {n}");
            }
        }
        let theirs = "priority = \"high\"";
        assert_eq!(
            compile_for(theirs, ViewSource::Events).unwrap(),
            compile(theirs).unwrap()
        );
    }

    #[test]
    fn text_that_names_no_priority_is_refused_on_save_and_still_opens() {
        let bad = "status = \"open\" AND NOT (priority = \"someday\")";
        let err = check(bad, ViewSource::Jobs).unwrap_err().to_string();
        assert!(err.contains("`someday` names no priority"), "{err}");
        assert!(compile_for(bad, ViewSource::Jobs).is_ok());
        assert!(check(bad, ViewSource::Events).is_ok());
        for good in ["priority = \"high\"", "priority >= 700", "kind = \"x\"", ""] {
            check(good, ViewSource::Jobs).unwrap_or_else(|e| panic!("{good}: {e}"));
        }
        assert!(check("status =", ViewSource::Events).is_err());
    }

    #[test]
    fn a_row_missing_the_field_does_not_match_and_does_not_explode() {
        // The failure mode this guards: one row without `status`
        // taking down the whole View.
        let e = compile("status = \"open\"").unwrap().unwrap();
        assert!(!matches(&e, &json!({"other": 1})));
    }

    #[test]
    fn a_non_boolean_filter_does_not_match() {
        // `title` evaluates to a string. The DSL refuses truthy
        // coercion, and so does this: no accidental "everything
        // matches" from a filter that forgot its comparison.
        let e = compile("title").unwrap().unwrap();
        assert!(!matches(&e, &json!({"title": "anything"})));
    }

    #[test]
    fn nested_paths_resolve() {
        let e = compile("subject.subject_kind = \"account\"")
            .unwrap()
            .unwrap();
        assert!(matches(
            &e,
            &json!({"subject": {"subject_kind": "account"}})
        ));
        assert!(!matches(&e, &json!({"subject": {"subject_kind": "asset"}})));
    }
}
