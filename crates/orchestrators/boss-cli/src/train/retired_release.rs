//! A retired car releases its branch — the retire half of car 2 of
//! design 777016f1 (backlog 652ae864).
//!
//! WHY. The arrival sweep (`sweep.rs`) deletes a car's branch when the
//! train that carried it arrives, and nothing else deletes one. A car
//! retired by `boss car retire --carried-by` closes `landed-twin`
//! without riding a train, so no arrival ever visits it, and its branch
//! stays on the forge for good. Measured 2026-11-20 on origin/main
//! 9fecf85e: 22 landed-twin branches stood, beside 36 of merged cars
//! (September residue; the arrival sweep keeps up now) — and 24 of
//! abandoned and disproved cars, which this pass deliberately does not
//! touch.
//!
//! WHAT PROVES A RELEASE. The same two halves the arrival sweep needs,
//! read off the car's own record and never off a name or an age:
//!   - the CONTENT landed: `boss car retire` writes `retired_head` only
//!     when the machine proved every commit of that head on the forge's
//!     main by itself (`car_retire::machine_proven`). A retirement an
//!     operator ACCEPTED (`--accept-replay`, `--accept-net-diff`) records
//!     none, so its branch is kept: the judgement says the work landed,
//!     and the branch is the only copy of the car's own version of the
//!     files that differ. A car retired before this car records none
//!     either; those go to the one-time sweep, under its own evidence;
//!   - the branch holds ONLY that content: the forge's head equals
//!     `retired_head` (`sweep_guard`), so a commit pushed after the
//!     retirement keeps the branch.
//!
//! WHAT REFUSES ONE (trust boundary, backlog 652ae864). Any branch an
//! OPEN packet names keeps the branch: an open car (its `branch`, every
//! `rerail_origins` entry), an open or held gate-run, an open pr-train, an
//! open agent-run building on it. The claim is read as every string under
//! a `branch` key anywhere in those packets, steps included — wider than
//! any one reader's notion of where a branch lives, because an over-read
//! claim keeps a branch and an under-read one loses work. `main` and the
//! mirror's `publish/` heads are never candidates. An empty open-car read
//! refuses the whole pass: a denied read answers `total: 0`, and the
//! claim set is the one thing this pass must not under-read. For the
//! same reason (review 78505d75) every claim read is `full=true` and a
//! slim row refuses, and each kind is read whole or not at all
//! (`read_claim_census`): a page short of its own total refuses.

use super::*;
use crate::car_retire::RETIRED_HEAD;

/// The record of what this pass did with a retired car's branch, stamped
/// on the car. Present = decided; the pass never visits that car again.
pub(crate) const BRANCH_RELEASE: &str = "branch_release";

/// The outcome a retired-as-carried car closes with.
const LANDED_TWIN: &str = "landed-twin";

/// The mirror's publish heads (orient's PUBLISHED line) are claimed by
/// publish-to-github packets and are never a car's to release.
const PUBLISH_PREFIX: &str = "publish/";

/// The retired cars whose branch this pass may consider, each with the
/// head its retirement proved: closed `landed-twin`, `retired_head`
/// recorded, a named branch that is not `main` or a publish head, and no
/// `branch_release` stamp yet. Only the car's OWN branch — a rerail
/// original was never judged by the retirement, so it is not released by
/// it. Pure.
pub(crate) fn release_candidates(closed_twins: &[Value]) -> Vec<CarBranch> {
    let text = |car: &Value, key: &str| {
        car.get("metadata")
            .and_then(|m| m.get(key))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    closed_twins
        .iter()
        .filter(|car| car.get("status").and_then(Value::as_str) == Some("closed"))
        .filter(|car| text(car, "outcome").as_deref() == Some(LANDED_TWIN))
        .filter(|car| {
            car.get("metadata")
                .and_then(|m| m.get(BRANCH_RELEASE))
                .is_none_or(Value::is_null)
        })
        .filter_map(|car| {
            let id = car
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            let branch =
                text(car, "branch").filter(|b| b != "main" && !b.starts_with(PUBLISH_PREFIX))?;
            let head = text(car, RETIRED_HEAD)?;
            Some(CarBranch {
                branch,
                car: id.to_string(),
                head: Some(head),
                rerail_origin: false,
            })
        })
        .collect()
}

/// Every string under a `branch` (or `*_branch`) key, anywhere in `v`.
fn branches_named(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, child) in m {
                if (k == "branch" || k.ends_with("_branch"))
                    && let Some(b) = child.as_str().filter(|b| !b.is_empty())
                {
                    out.insert(b.to_string());
                }
                branches_named(child, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|child| branches_named(child, out)),
        _ => {}
    }
}

/// Every branch an open packet names, or the refusal. `open_cars` are
/// the open ship-a-change rows; `open_others` the open gate-runs,
/// pr-trains and agent-runs. The whole packet is read — metadata and
/// steps — so a branch recorded where no reader looked yet still claims.
///
/// A SLIM row refuses (review 78505d75, finding 2): a list read that
/// does not ask `full=true` comes back with each step's `metadata`
/// dropped and the step marked `slim` (`listed_steps`, boss-jobs
/// http/jobs.rs), and a stripped step cannot say which branch it names.
/// The reads ask `full=true`; this is the check that they got it, so a
/// reader that goes slim later refuses instead of under-claiming. Pure.
pub(crate) fn release_claims(
    open_cars: &[Value],
    open_others: &[Value],
) -> Result<BTreeSet<String>, String> {
    if open_cars.is_empty() {
        return Err(
            "the open-car read returned no open car — a denied read answers total: 0, so an \
             empty claim set is not evidence that nothing claims a branch; releasing nothing"
                .into(),
        );
    }
    let mut claims = BTreeSet::new();
    for packet in open_cars.iter().chain(open_others) {
        let slim = packet
            .get("steps")
            .and_then(Value::as_array)
            .is_some_and(|steps| {
                steps
                    .iter()
                    .any(|s| s.get(boss_core::job::SLIM_STEP_MARKER).is_some())
            });
        if slim {
            return Err(format!(
                "packet {} came back slim — its steps' metadata was not read, so the branches \
                 they name are unknown; releasing nothing",
                packet.get("id").and_then(Value::as_str).unwrap_or("?")
            ));
        }
        branches_named(packet, &mut claims);
    }
    Ok(claims)
}

/// One kind's rows for the claim census: every row its `total` counts,
/// or the refusal (review 78505d75, finding 1).
///
/// WHY NOT `list_all_pages`. That reader stops on an empty page and
/// keeps what it gathered, which a board can afford — a car left off
/// boards next pass. Here a row left off is a claim left off, and a
/// claim left off is a branch deleted, so a short read is a refusal:
/// a page that comes back empty while `total` says more, a `total`
/// that moves between pages (rows shift past the offset, and one can
/// be skipped), more rows than the total, a row with no id, or a row
/// served twice. Each refusal names `what` and the counts. Terminates:
/// every page either adds a row or refuses, and the total is fixed by
/// the first page.
pub(crate) async fn read_claim_census<F, Fut>(what: &str, fetch: F) -> Result<Vec<Value>>
where
    F: Fn(usize) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let mut out: Vec<Value> = Vec::new();
    let mut ids = BTreeSet::new();
    let mut expected: Option<usize> = None;
    loop {
        let offset = out.len();
        let body = fetch(offset)
            .await?
            .ok_or_else(|| anyhow!("the {what} census read at offset {offset} had no body"))?;
        let total = list_total(&body)?;
        if let Some(first) = expected.filter(|t| *t != total) {
            bail!(
                "the {what} census total moved from {first} to {total} between pages, so a row \
                 may have shifted past the offset unread"
            );
        }
        expected = Some(total);
        let page = rows(Some(body))?;
        let empty = page.is_empty();
        for row in &page {
            let id = row
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("the {what} census holds a row with no id"))?;
            if !ids.insert(id.to_string()) {
                bail!("the {what} census served {id} twice");
            }
        }
        out.extend(page);
        match out.len().cmp(&total) {
            std::cmp::Ordering::Equal => return Ok(out),
            std::cmp::Ordering::Greater => bail!(
                "the {what} census read {} rows against a total of {total}",
                out.len()
            ),
            std::cmp::Ordering::Less if empty => bail!(
                "the {what} census read {} of {total} rows: the page at offset {offset} came \
                 back empty, and an unread row may name a branch",
                out.len()
            ),
            std::cmp::Ordering::Less => {}
        }
    }
}

/// The stamp a decided branch earns on its car.
pub(crate) fn release_record(b: &CarBranch, outcome: &str) -> Value {
    json!({
        "branch": b.branch,
        "head": b.head,
        "outcome": outcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "1111111111111111111111111111111111111111";

    fn twin(id: &str, branch: &str, md: Value) -> Value {
        let mut metadata = json!({
            "branch": branch,
            "outcome": "landed-twin",
            "carried_by": "fix/the-carrier",
            RETIRED_HEAD: HEAD,
        });
        if let (Some(m), Some(extra)) = (metadata.as_object_mut(), md.as_object()) {
            for (k, v) in extra {
                m.insert(k.clone(), v.clone());
            }
        }
        json!({"id": id, "kind": "ship-a-change", "status": "closed", "metadata": metadata})
    }

    fn names(bs: &[CarBranch]) -> Vec<String> {
        bs.iter().map(|b| b.branch.clone()).collect()
    }

    #[test]
    fn a_proven_landed_twin_is_a_candidate_at_its_retired_head() {
        let got = release_candidates(&[twin("car-a", "fix/a", json!({}))]);
        assert_eq!(
            got,
            vec![CarBranch {
                branch: "fix/a".into(),
                car: "car-a".into(),
                head: Some(HEAD.into()),
                rerail_origin: false,
            }]
        );
    }

    /// The `sweep.rs` pins keep abandoned and disproved cars' branches
    /// (an_abandoned_car_keeps_its_branch): their commits live nowhere
    /// else. A merged car is the arrival sweep's, not this pass's.
    #[test]
    fn only_a_landed_twin_is_released_never_abandoned_disproved_or_merged() {
        let cars: Vec<Value> = ["abandoned", "disproved", "merged"]
            .iter()
            .map(|o| {
                twin(
                    &format!("car-{o}"),
                    &format!("fix/{o}"),
                    json!({"outcome": o}),
                )
            })
            .collect();
        assert!(names(&release_candidates(&cars)).is_empty());
    }

    /// A retirement an operator accepted records no head, and neither
    /// does one made before this car: no proven head, no release.
    #[test]
    fn a_twin_without_a_proven_head_keeps_its_branch() {
        let none = twin("car-n", "fix/n", json!({RETIRED_HEAD: null}));
        let blank = twin("car-b", "fix/b", json!({RETIRED_HEAD: ""}));
        assert!(release_candidates(&[none, blank]).is_empty());
    }

    #[test]
    fn an_open_or_already_decided_twin_is_not_a_candidate() {
        let mut open = twin("car-o", "fix/o", json!({}));
        open["status"] = json!("open");
        let stamped = twin(
            "car-s",
            "fix/s",
            json!({BRANCH_RELEASE: {"branch": "fix/s", "outcome": "deleted"}}),
        );
        assert!(release_candidates(&[open, stamped]).is_empty());
    }

    #[test]
    fn main_a_publish_head_an_unnamed_branch_or_an_idless_car_is_never_a_candidate() {
        let cars = vec![
            twin("car-m", "main", json!({})),
            twin("car-p", "publish/2026-11-20", json!({})),
            twin("car-u", "", json!({})),
            twin("", "fix/no-id", json!({})),
        ];
        assert!(release_candidates(&cars).is_empty());
    }

    /// A rerail original was never judged by the retirement.
    #[test]
    fn a_twins_rerail_original_is_not_released_with_it() {
        let car = twin(
            "car-r",
            "fix/r-rerail",
            json!({"rerail_origins": [{"branch": "fix/r", "head": HEAD}]}),
        );
        assert_eq!(names(&release_candidates(&[car])), vec!["fix/r-rerail"]);
    }

    // -- the claim census: the trust boundary --------------------------------

    fn open(kind: &str, md: Value) -> Value {
        json!({"id": format!("{kind}-1"), "kind": kind, "status": "open", "metadata": md})
    }

    /// THE TRUST BOUNDARY, pinned: a branch an open car names — as its
    /// branch or as a rerail original — an open or held gate-run, an
    /// open pr-train, or an open agent-run building on it is CLAIMED.
    #[test]
    fn every_branch_an_open_car_gate_run_train_or_run_names_is_claimed() {
        let cars = vec![open(
            "ship-a-change",
            json!({"branch": "fix/car", "rerail_origins": [{"branch": "fix/car-orig", "head": HEAD}]}),
        )];
        let mut run = open("agent-run", json!({}));
        run["steps"] = json!([{"spec_slug": "building",
            "metadata": {"car": {"branch": "fix/run-car"}, "gate_run": {"branch": "fix/run-gate"}}}]);
        let others = vec![
            open("gate-run", json!({"branch": "fix/gating"})),
            open(
                "gate-run",
                json!({"branch": "fix/held", "hold": "waits on review"}),
            ),
            open(
                "gate-run",
                json!({"submission": {"source": {"branch": "fix/resident"}}}),
            ),
            open("pr-train", json!({"branch": "train/20261120-2110"})),
            run,
            open(
                "agent-run",
                json!({"repair": {"car": "c", "branch": "fix/repair"}}),
            ),
        ];
        let claims = release_claims(&cars, &others).unwrap();
        for b in [
            "fix/car",
            "fix/car-orig",
            "fix/gating",
            "fix/held",
            "fix/resident",
            "train/20261120-2110",
            "fix/run-car",
            "fix/run-gate",
            "fix/repair",
        ] {
            assert!(
                claims.contains(b),
                "{b} is named by an open packet: {claims:?}"
            );
        }
    }

    /// A denied read answers `total: 0`, and an empty claim set would
    /// let every candidate go. No open car seen is a refusal, never "no
    /// claims".
    #[test]
    fn an_empty_open_car_read_refuses_rather_than_reading_as_no_claims() {
        let others = vec![open("gate-run", json!({"branch": "fix/gating"}))];
        let refused = release_claims(&[], &others).unwrap_err();
        assert!(refused.contains("no open car"), "{refused}");
    }

    /// REVIEW 78505d75, FINDING 2, at the pure layer: a row whose steps
    /// the server slimmed (`metadata` dropped, the step marked `slim`)
    /// cannot say which branches its steps name, so the census refuses
    /// rather than read the stripped row as claiming nothing.
    #[test]
    fn a_slim_row_refuses_the_census_rather_than_claiming_nothing() {
        let cars = vec![open("ship-a-change", json!({"branch": "fix/car"}))];
        let mut gate = open("gate-run", json!({}));
        gate["steps"] = json!([{"spec_slug": "gate", "slim": true}]);
        let refused = release_claims(&cars, &[gate]).unwrap_err();
        assert!(refused.contains("gate-run-1"), "{refused}");
        assert!(refused.contains("slim"), "{refused}");
    }

    // -- the census read: every row its total counts ------------------------

    /// A paged reader over `pages`: each call answers the next body in
    /// turn and records the offset it was asked for.
    async fn census_of(pages: Vec<Value>) -> (Result<Vec<Value>>, Vec<usize>) {
        let pages = std::cell::RefCell::new(pages.into_iter());
        let asked = std::cell::RefCell::new(Vec::new());
        let got = read_claim_census("open ship-a-change", |offset| {
            asked.borrow_mut().push(offset);
            let body = pages.borrow_mut().next();
            async move { anyhow::Ok(body) }
        })
        .await;
        (got, asked.into_inner())
    }

    fn page(ids: &[&str], total: usize) -> Value {
        let data: Vec<Value> = ids.iter().map(|id| json!({"id": id})).collect();
        json!({"data": data, "total": total})
    }

    /// The review's reproduction: page one says total 2 and serves one
    /// car; the page at offset 1 says total 2 and serves nothing. The
    /// unread car may be the claimant, so the census refuses, naming
    /// how many rows it read against the total.
    #[tokio::test]
    async fn an_empty_page_short_of_the_total_refuses_the_census() {
        let (got, asked) = census_of(vec![page(&["c1"], 2), page(&[], 2)]).await;
        let e = format!("{:#}", got.unwrap_err());
        assert!(
            e.contains("open ship-a-change") && e.contains("1 of 2"),
            "{e}"
        );
        assert_eq!(asked, vec![0, 1]);
    }

    /// Rows moving between pages shift the offsets, so a row can be
    /// skipped: a total that changes mid-read refuses, and so does a row
    /// served twice.
    #[tokio::test]
    async fn a_total_that_moves_or_a_repeated_row_refuses_the_census() {
        let (moved, _) = census_of(vec![page(&["c1"], 2), page(&["c2", "c3"], 3)]).await;
        assert!(format!("{:#}", moved.unwrap_err()).contains("total"));
        let (twice, _) = census_of(vec![page(&["c1"], 2), page(&["c1"], 2)]).await;
        assert!(format!("{:#}", twice.unwrap_err()).contains("c1"));
    }

    /// A census that reads every row its total counts is the census.
    #[tokio::test]
    async fn a_complete_census_reads_every_row_across_pages() {
        let (got, asked) = census_of(vec![page(&["c1", "c2"], 3), page(&["c3"], 3)]).await;
        let ids: Vec<Value> = got.unwrap().into_iter().map(|r| r["id"].clone()).collect();
        assert_eq!(ids, vec![json!("c1"), json!("c2"), json!("c3")]);
        assert_eq!(asked, vec![0, 2]);
        let (empty, _) = census_of(vec![page(&[], 0)]).await;
        assert!(empty.unwrap().is_empty(), "total 0 read whole is complete");
    }

    #[test]
    fn the_record_names_the_branch_the_head_and_what_was_observed() {
        let b = &release_candidates(&[twin("car-a", "fix/a", json!({}))])[0];
        assert_eq!(
            release_record(b, "deleted"),
            json!({"branch": "fix/a", "head": HEAD, "outcome": "deleted"})
        );
    }
}
