//! A MARKED PIECE HOLDS THE CAR THAT NAMES ITS PARENT (backlog 1f15b1c5).
//! A car built for one piece of an item names that item as
//! `--park-partial-item`, and the gate reads trust marks only off the
//! items a car names. A piece that is an item of its own can be marked
//! while its parent is not, so a car built for the marked piece boarded
//! with no hold by naming the parent (measured: car f5f82e5f, built for
//! 79a3f319 under 2ae53ee2).
//!
//! THE MARK COUNTS WHATEVER THE CAR SAYS IT BUILDS. Every open marked item
//! that names the parent as its `source` adds its mark to the car's, and
//! the gate asks for a hold as it does for any mark. Some cars held this
//! way build another piece; whether one does is for the reviewer to judge
//! before it boards, never for its builder to declare (review db0d72ba).
//!
//! WHAT IT CANNOT SEE: a piece whose source does not name the parent, a
//! car that closes its item, and a car that names an unrelated item.

use std::collections::BTreeSet;
use std::future::Future;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::trust_boundary::{KEY, Mark, declared};

/// About 600 open items carry a mark (2026-12-28), so two pages of two
/// picked keys each, some three seconds.
const PAGE: usize = 500;

/// How the refusal names a piece beside the flags a car's own items ride.
const FLAG: &str = "--park-partial-item's open piece";

/// An open item's mark, in the shape the gate reads off a car's own items.
type Marked = (&'static str, String, Mark);

/// The mark and the source of a row, wherever this listing put them: a
/// picked read answers `picked`, a full one `metadata`.
fn child_of(parent: &str, row: &Value) -> Option<Marked> {
    let keys = row.get("picked").or_else(|| row.get("metadata"))?;
    if keys.pointer("/source/id").and_then(Value::as_str) != Some(parent) {
        return None;
    }
    let id = row.get("id").and_then(Value::as_str)?.to_string();
    let mark = declared(&serde_json::json!({ "metadata": keys }))?;
    Some((FLAG, id, mark))
}

/// Every open marked item, read whole. The API filters on a flat metadata
/// value and `source.id` is nested, so the rows are matched here. A page
/// that is short, repeated or whose total moved is a read that failed: an
/// unread child is never "no child".
pub(crate) async fn read<F, Fut>(parent: &str, fetch: F) -> Result<Vec<Marked>>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Option<Value>>>,
{
    let mut children = Vec::new();
    let mut seen = BTreeSet::new();
    let mut expected = None;
    loop {
        let offset = seen.len();
        let body = fetch(format!(
            "/api/jobs?kind=backlog-item&status=open&metadata_has={KEY}&pick={KEY},source\
             &limit={PAGE}&offset={offset}"
        ))
        .await?
        .context("the listing of marked items returned no body")?;
        let total = crate::train::list_total(&body)?;
        if expected.is_some_and(|was| was != total) {
            bail!("the listing of marked items changed during the read");
        }
        expected = Some(total);
        let page = crate::train::rows(Some(body))?;
        for row in &page {
            let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
            if id.is_empty() || !seen.insert(id.to_string()) {
                bail!("the listing of marked items repeated a row or left out its id");
            }
            children.extend(child_of(parent, row));
        }
        if seen.len() >= total {
            return Ok(children);
        }
        if page.is_empty() {
            bail!(
                "the listing of marked items answered {} of {total} rows",
                seen.len()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust_boundary::{gate_refusal, unrequired_hold_refusal};
    use serde_json::json;
    use std::cell::RefCell;

    const PARENT: &str = "2ae53ee2-0000-4000-8000-000000000001";
    const CHILD: &str = "79a3f319-0000-4000-8000-000000000002";

    fn row(id: &str, source: &str, marked: bool) -> Value {
        let mark = if marked {
            json!({ "area": "mutating-verb", "reason": "it launches runs" })
        } else {
            Value::Null
        };
        json!({ "id": id, "title": "The launcher",
                "picked": { "source": { "id": source, "kind": "backlog-item" }, (KEY): mark } })
    }

    /// Serves `pages` in order, each with the total it claims.
    async fn over(pages: Vec<Result<Option<Value>>>) -> (Result<Vec<Marked>>, Vec<String>) {
        let pages = RefCell::new(pages.into_iter());
        let asked = RefCell::new(Vec::new());
        let got = read(PARENT, |path| {
            asked.borrow_mut().push(path);
            let page = pages.borrow_mut().next().expect("no more pages");
            async move { page }
        })
        .await;
        (got, asked.into_inner())
    }

    fn page(total: usize, rows: Vec<Value>) -> Result<Option<Value>> {
        Ok(Some(json!({ "data": rows, "total": total })))
    }

    #[tokio::test]
    async fn an_open_marked_item_that_came_from_the_parent_holds_the_car() {
        let other = "11111111-0000-4000-8000-000000000003";
        let unmarked = "22222222-0000-4000-8000-000000000004";
        let (got, asked) = over(vec![
            page(
                3,
                vec![row(other, other, true), row(unmarked, PARENT, false)],
            ),
            page(3, vec![row(CHILD, PARENT, true)]),
        ])
        .await;
        let got = got.expect("both pages read");
        assert_eq!(got.iter().map(|c| &c.1).collect::<Vec<_>>(), [CHILD]);
        assert!(asked[1].ends_with("&offset=2"), "{asked:?}");
        let why = gate_refusal(None, &got).expect("an unheld gate is refused");
        for said in [CHILD, "mutating-verb", "--hold '"] {
            assert!(why.contains(said), "{said} is missing from: {why}");
        }
        assert_eq!(gate_refusal(Some("waits for its review"), &got), None);
        // Nor is that hold one no rule asked for (option A, bd331d38).
        let clear = crate::mutating_verb::Judgement::Clear;
        assert_eq!(
            unrequired_hold_refusal(Some("waits for its review"), true, &got, &clear),
            None
        );
    }

    #[tokio::test]
    async fn no_marked_child_holds_nothing() {
        let (got, _) = over(vec![page(1, vec![row(CHILD, CHILD, true)])]).await;
        assert_eq!(gate_refusal(None, &got.expect("read")), None);
        let (got, _) = over(vec![page(0, vec![])]).await;
        assert_eq!(gate_refusal(None, &got.expect("read")), None);
    }

    /// A child that was not read is not a child that is not there.
    #[tokio::test]
    async fn a_listing_not_read_whole_is_a_failure() {
        let one = || row(CHILD, CHILD, true);
        let two = || row(PARENT, CHILD, true);
        for (pages, why) in [
            (vec![Err(anyhow::anyhow!("jobs is down"))], "jobs is down"),
            (vec![Ok(None)], "no body"),
            (vec![page(2, vec![one()]), page(2, vec![])], "1 of 2"),
            (vec![page(2, vec![one()]), page(3, vec![two()])], "changed"),
            (vec![page(2, vec![one()]), page(2, vec![one()])], "repeated"),
        ] {
            let said = format!("{:#}", over(pages).await.0.expect_err(why));
            assert!(said.contains(why), "{why} is missing from: {said}");
        }
    }
}
