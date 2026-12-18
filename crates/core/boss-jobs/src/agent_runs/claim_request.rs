//! WHICH STATION PULL HOLDS THE STEP (design 928cb553 D1, backlog
//! eb0a3925 F2). A pull can commit at the station and its robot die
//! before it files a run. Sending the same request again finishes the
//! work only while the step is still held by THAT claim, and no read
//! made before the act can say so: the step can be released and claimed
//! again between the two. So a station claim leaves the request it was
//! made under on the step, in the transaction that claims it, and the
//! write that ties a run to the step expects it there under the row's
//! lock ([`tie_expectation`]).
//!
//! THE KEY LIVES AND DIES WITH THE RUN EDGE ([`super::EDGE_KEY`]). The
//! server takes the edge off a step in three places, and each asks here:
//!
//! - the claim ([`claimed_under`], for the claim route's event, the
//!   in-memory adapter and the Postgres CAS alike);
//! - the metadata merge a release goes through ([`merge_patch`]);
//! - the return of an ended run's claim, which merges and frees in one
//!   write ([`crate::step_release::ClaimReturn`], [`merge_patch`] too).
//!
//! No writer names the key: it is one of
//! [`crate::step_metadata_write::PROTOCOL_KEYS`]. A release written by a
//! CLI or handler that has never heard of it still takes it off, because
//! the server does.

use boss_core::job::{Step, StepStatus};
use serde_json::{Map, Value};

use super::EDGE_KEY;

/// The step metadata key holding the id of the station request the step
/// was claimed under. Absent on a claim made by name, and on every claim
/// made before design 928cb553.
pub const CLAIM_REQUEST_KEY: &str = "claim_request";

/// What the two step records prove about a station request's claim.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClaimRequestMatch {
    /// The original does not prove that the server stamped this request.
    OriginalUnstamped,
    /// The step still carries this request. Its caller judges the status.
    ThisRequest,
    /// The step carries another canonical request.
    AnotherRequest,
    /// The stamped original's request is absent from a readable step.
    /// Each caller still needs its own evidence before retiring the claim.
    Unstamped,
}

/// The served step cannot say whose request it holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClaimRequestReadError {
    MissingMetadata,
    InvalidRequest,
}

/// Compare the exact stamp on the server's original with the current step
/// (backlog b1b5c0aa). A missing stamp on an older or mismatched original
/// says nothing about a release. A malformed current stamp says nothing
/// about who holds the claim.
pub fn judge_claim_request(
    request: uuid::Uuid,
    original_step: &Value,
    current_step: &Value,
) -> Result<ClaimRequestMatch, ClaimRequestReadError> {
    use ClaimRequestMatch::*;

    if canonical_uuid(&original_step["metadata"][CLAIM_REQUEST_KEY]) != Some(request) {
        return Ok(OriginalUnstamped);
    }
    let metadata = current_step["metadata"]
        .as_object()
        .ok_or(ClaimRequestReadError::MissingMetadata)?;
    match metadata.get(CLAIM_REQUEST_KEY) {
        None | Some(Value::Null) => Ok(Unstamped),
        Some(value) => match canonical_uuid(value) {
            Some(held) if held == request => Ok(ThisRequest),
            Some(_) => Ok(AnotherRequest),
            None => Err(ClaimRequestReadError::InvalidRequest),
        },
    }
}

/// A journal looking at an active, now unstamped step needs a changed
/// named holder or a valid tied run distinct from both this pull's
/// planned run and the run the original claim found there.
pub fn another_named_claim(
    planned_run: uuid::Uuid,
    original_step: &Value,
    current_step: &Value,
) -> bool {
    let previous_run = original_step["metadata"]
        .get(EDGE_KEY)
        .filter(|value| !value.is_null());
    let different_run = canonical_uuid(&current_step["metadata"][EDGE_KEY]).is_some_and(|run| {
        run != planned_run
            && previous_run
                .is_none_or(|previous| canonical_uuid(previous).is_some_and(|id| id != run))
    });
    let different_holder = original_step["assignee_id"]
        .as_str()
        .filter(|holder| !holder.is_empty())
        .is_some_and(|was| {
            current_step["assignee_id"]
                .as_str()
                .is_some_and(|now| !now.is_empty() && now != was)
        });
    different_run || different_holder
}

fn canonical_uuid(value: &Value) -> Option<uuid::Uuid> {
    let written = value.as_str()?;
    let id = uuid::Uuid::parse_str(written).ok()?;
    (!id.is_nil() && id.to_string() == written).then_some(id)
}

/// Whether a claim made by NAME leaves the key on a step that carries
/// it: only the holder's idempotent re-claim of a step it holds ACTIVE
/// with a run already tied. That claim changes nothing today, and must
/// not start to: dropping a key there would move the step's shape and
/// void the stamps on it. The run edge already refuses a second tie.
fn named_claim_keeps(before: &Step) -> bool {
    before.status == StepStatus::Active
        && before
            .metadata
            .get(EDGE_KEY)
            .is_some_and(|run| !run.is_null())
}

/// Whether a claim of `before` takes the key off it: the Postgres CAS's
/// half of [`claimed_under`], which writes the same answer in SQL.
pub fn claim_drops(before: &Step, request: Option<uuid::Uuid>) -> bool {
    request.is_none() && !named_claim_keeps(before)
}

/// `metadata` as a claim of `before` leaves it. A station claim stamps
/// the request it was made under, over whatever stood there; a claim by
/// name takes the key off ([`claim_drops`]).
pub fn claimed_under(before: &Step, metadata: &Value, request: Option<uuid::Uuid>) -> Value {
    let Some(mut object) = metadata.as_object().cloned() else {
        return metadata.clone();
    };
    match request {
        Some(request) => {
            object.insert(CLAIM_REQUEST_KEY.into(), Value::String(request.to_string()));
        }
        None if claim_drops(before, request) => {
            object.remove(CLAIM_REQUEST_KEY);
        }
        None => {}
    }
    Value::Object(object)
}

/// Whether `patch` puts another run in place of the one `stored` names.
fn replaces_run(stored: &Value, patch: &Map<String, Value>) -> bool {
    patch.get(EDGE_KEY).is_some_and(|run| {
        !run.is_null()
            && stored
                .get(EDGE_KEY)
                .is_some_and(|held| !held.is_null() && held != run)
    })
}

/// The request whose original [`merge_patch`] must be handed to judge
/// `patch`: the one `stored` carries, where the write replaces a run and
/// its writer judged that very request. `None` for every other write, so
/// only a tie over a run costs the adapter a read.
pub fn original_to_judge(
    stored: &Value,
    patch: &Map<String, Value>,
    expect: Option<&Map<String, Value>>,
) -> Option<uuid::Uuid> {
    let held = stored.get(CLAIM_REQUEST_KEY)?;
    let judged = expect?.get(CLAIM_REQUEST_KEY)?;
    if held != judged || !replaces_run(stored, patch) {
        return None;
    }
    uuid::Uuid::parse_str(held.as_str()?).ok()
}

/// `patch` as the merge door lands it on `stored`: the caller's keys,
/// and the request taken off with the run edge. A patch that clears the
/// edge (`null`, which every release sends whether or not a run was ever
/// tied) or puts another run in place of the one named there ends the
/// claim the request made.
///
/// THE CLAIM'S OWN TIE ENDS NOTHING, over no run or over the finished one
/// the claim found on the step and left there (review 1ab829a7 F1). Two
/// things say a replacement is that tie: its writer judged the request
/// the step is held under (`expect`), and the run it replaces is the one
/// the claim's `original` recorded ([`original_to_judge`] names which to
/// read). THE JUDGEMENT ALONE WOULD NOT DO: any writer that has read the
/// step can send it, and a run put over the pull's own would inherit the
/// pull's request. The original is the server's, and a step once tied no
/// longer names the run in it.
///
/// A `claim_request` in the patch never lands. The door refuses one that
/// differs from the row it read, so what is left is the step sent back as
/// read, and between that read and this lock another pull may have
/// claimed it.
///
/// Judged on the row under the write's own lock, so both adapters call
/// it there.
pub fn merge_patch(
    stored: &Value,
    patch: &Map<String, Value>,
    expect: Option<&Map<String, Value>>,
    original: Option<&Value>,
) -> Map<String, Value> {
    let own_tie = || {
        original_to_judge(stored, patch, expect).is_some()
            && original.is_some_and(|original| {
                let left = &original["claimed_step"]["metadata"];
                [EDGE_KEY, CLAIM_REQUEST_KEY]
                    .iter()
                    .all(|key| left.get(*key) == stored.get(*key))
            })
    };
    let ends = patch.get(EDGE_KEY).is_some_and(Value::is_null)
        || (replaces_run(stored, patch) && !own_tie());
    let mut patch = patch.clone();
    patch.remove(CLAIM_REQUEST_KEY);
    if ends {
        patch.insert(CLAIM_REQUEST_KEY.into(), Value::Null);
    }
    patch
}

/// What the write tying a run to a PULLED step expects to find there
/// (design 928cb553 D2): the request and the run edge exactly as the
/// claim's own original recorded them, `null` for absent.
///
/// READ OFF THE ORIGINAL, NOT ASSUMED. An original made before D1, or by
/// a server that does not stamp yet, carries no request, so the tie
/// expects none. And a claim does not always leave the step without an
/// edge: a step nominated to its last holder can come free still naming
/// that holder's finished run, and the claim keeps it (backlog
/// 9562f6df). Expecting no edge at all would refuse that ordinary pull.
pub fn tie_expectation(claimed_step: &Value) -> Map<String, Value> {
    [EDGE_KEY, CLAIM_REQUEST_KEY]
        .into_iter()
        .map(|key| (key.to_string(), claimed_step["metadata"][key].clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const R1: uuid::Uuid = uuid::Uuid::from_u128(1);
    const R2: uuid::Uuid = uuid::Uuid::from_u128(2);

    fn step(status: StepStatus, metadata: Value) -> Step {
        let mut step = Step::new(boss_core::job::JobId::new(), "task", "Build it", 0);
        step.status = status;
        step.metadata = metadata;
        step
    }

    fn patch(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn a_claim_judgment_needs_the_own_original_and_a_readable_current_stamp() {
        use ClaimRequestMatch::*;
        use ClaimRequestReadError::*;

        let stamped = |request: Value| json!({"metadata": {"claim_request": request}});
        let own = stamped(json!(R1));
        let other = stamped(json!(R2));
        let no_metadata = json!({});
        assert_eq!(judge_claim_request(R1, &own, &own), Ok(ThisRequest));
        assert_eq!(judge_claim_request(R1, &own, &other), Ok(AnotherRequest));
        assert_eq!(
            judge_claim_request(R1, &other, &no_metadata),
            Ok(OriginalUnstamped)
        );
        assert_eq!(
            judge_claim_request(R1, &no_metadata, &other),
            Ok(OriginalUnstamped)
        );
        assert_eq!(
            judge_claim_request(R1, &own, &no_metadata),
            Err(MissingMetadata)
        );
        for absent in [json!({"metadata": {}}), stamped(Value::Null)] {
            assert_eq!(judge_claim_request(R1, &own, &absent), Ok(Unstamped));
        }
        for bad in [
            json!(uuid::Uuid::nil()),
            json!(37),
            json!("6AB9FC67-E4E6-4D11-A99B-C14568EA46E4"),
        ] {
            assert_eq!(
                judge_claim_request(R1, &own, &stamped(bad)),
                Err(InvalidRequest)
            );
        }
    }

    #[test]
    fn a_named_claim_requires_a_different_holder_or_a_different_valid_run() {
        let step = |assignee: &str, run: Value| json!({"assignee_id": assignee, "metadata": {"agent_run": run}});
        let own = step("agent-one", json!(R2));
        for run in [
            Value::Null,
            json!("unread"),
            json!(uuid::Uuid::nil()),
            json!(R1),
            json!(R2),
        ] {
            assert!(!another_named_claim(R1, &own, &step("agent-one", run)));
        }
        let different = step("agent-one", json!(uuid::Uuid::from_u128(3)));
        assert!(another_named_claim(R1, &own, &different));
        assert!(!another_named_claim(
            R1,
            &step("agent-one", json!("unread")),
            &different
        ));
        assert!(another_named_claim(
            R1,
            &own,
            &step("agent-two", Value::Null)
        ));
        assert!(!another_named_claim(R1, &own, &step("", Value::Null)));
    }

    #[test]
    fn a_station_claim_stamps_its_request_over_the_last_one() {
        for stood in [json!({"n": 1}), json!({"n": 1, "claim_request": R1})] {
            let before = step(StepStatus::Ready, stood);
            assert_eq!(
                claimed_under(&before, &before.metadata, Some(R2)),
                json!({"n": 1, "claim_request": R2})
            );
            assert!(!claim_drops(&before, Some(R2)));
        }
    }

    #[test]
    fn a_named_claim_takes_the_request_off_unless_it_is_the_tied_holders_reclaim() {
        let cases = [
            (StepStatus::Ready, json!({"claim_request": R1}), true),
            // Freed with its run still named: the edge may stay with the
            // same holder, the request does not.
            (
                StepStatus::Ready,
                json!({"claim_request": R1, "agent_run": "a"}),
                true,
            ),
            (StepStatus::Active, json!({"claim_request": R1}), true),
            (
                StepStatus::Active,
                json!({"claim_request": R1, "agent_run": null}),
                true,
            ),
            (
                StepStatus::Active,
                json!({"claim_request": R1, "agent_run": "a"}),
                false,
            ),
        ];
        for (status, metadata, drops) in cases {
            let before = step(status, metadata.clone());
            assert_eq!(claim_drops(&before, None), drops, "{status:?} {metadata}");
            let after = claimed_under(&before, &before.metadata, None);
            assert_eq!(
                after.get(CLAIM_REQUEST_KEY).is_none(),
                drops,
                "{status:?} {metadata}"
            );
        }
    }

    #[test]
    fn a_merge_that_clears_or_replaces_the_edge_takes_the_request_with_it() {
        let ends = |stored: Value, sent: Value| {
            merge_patch(&stored, &patch(sent), None, None).get(CLAIM_REQUEST_KEY)
                == Some(&Value::Null)
        };
        let tied = json!({"claim_request": R1, "agent_run": "a"});
        let untied = json!({"claim_request": R1});
        assert!(ends(tied.clone(), json!({"agent_run": null})));
        // Another run over the one named, by a writer that judged nothing.
        assert!(ends(tied.clone(), json!({"agent_run": "b"})));
        // A release of a claim whose robot died before its run was tied.
        assert!(ends(untied.clone(), json!({"agent_run": null})));
        // The tie itself, its re-send, and a merge of anything else.
        assert!(!ends(untied.clone(), json!({"agent_run": "a"})));
        assert!(!ends(tied.clone(), json!({"agent_run": "a"})));
        assert!(!ends(tied, json!({"note": "n"})));
        assert!(!ends(
            json!({"claim_request": R1, "agent_run": null}),
            json!({"agent_run": "a"})
        ));
    }

    /// The claim R1 made found run `left` on the step and kept it.
    #[test]
    fn only_the_claims_own_tie_over_the_run_it_left_keeps_the_request() {
        let original = |left: Value| json!({"claimed_step": {"metadata": {"claim_request": R1, "agent_run": left}}});
        let held = json!({"claim_request": R1, "agent_run": "left"});
        let tie = patch(json!({"agent_run": "new"}));
        let own = patch(json!({"claim_request": R1, "agent_run": "left"}));
        let ends =
            |stored: &Value, expect: Option<&Map<String, Value>>, original: Option<Value>| {
                merge_patch(stored, &tie, expect, original.as_ref()).get(CLAIM_REQUEST_KEY)
                    == Some(&Value::Null)
            };
        assert_eq!(original_to_judge(&held, &tie, Some(&own)), Some(R1));
        assert!(!ends(&held, Some(&own), Some(original(json!("left")))));

        // The judgement alone, as any reader of the step could send it.
        assert!(ends(&held, Some(&own), None));
        // Once the pull's run is tied, the original names another run, or
        // none where the claim left none, and no judgement passes it on.
        let tied = json!({"claim_request": R1, "agent_run": "mine"});
        let read = patch(json!({"claim_request": R1, "agent_run": "mine"}));
        for left in [json!("left"), Value::Null] {
            assert!(ends(&tied, Some(&read), Some(original(left))));
        }
        // A writer that did not judge the request, or judged another.
        for expect in [
            None,
            Some(patch(json!({"agent_run": "left"}))),
            Some(patch(json!({"claim_request": R2}))),
            Some(patch(json!({"claim_request": null}))),
        ] {
            assert_eq!(original_to_judge(&held, &tie, expect.as_ref()), None);
            assert!(ends(&held, expect.as_ref(), Some(original(json!("left")))));
        }
        // A release is one whatever its writer judged.
        let release = patch(json!({"agent_run": null}));
        assert_eq!(original_to_judge(&held, &release, Some(&own)), None);
        let freed = merge_patch(&held, &release, Some(&own), Some(&original(json!("left"))));
        assert_eq!(freed.get(CLAIM_REQUEST_KEY), Some(&Value::Null));
        // A step held under no request has nothing to keep.
        let unheld = json!({"agent_run": "left"});
        let none = patch(json!({"claim_request": null, "agent_run": "left"}));
        assert_eq!(original_to_judge(&unheld, &tie, Some(&none)), None);
    }

    /// A step sent back as it was read carries the request it was read
    /// with, which another pull may have replaced since.
    #[test]
    fn a_request_in_the_patch_never_lands() {
        let stored = json!({"claim_request": R2, "agent_run": "b"});
        let sent = patch(json!({"claim_request": R1, "agent_run": "b", "note": "n"}));
        assert_eq!(
            Value::Object(merge_patch(&stored, &sent, None, None)),
            json!({"agent_run": "b", "note": "n"})
        );
    }

    #[test]
    fn the_tie_expects_what_the_original_recorded() {
        let expect = |step: Value| Value::Object(tie_expectation(&step));
        assert_eq!(
            expect(json!({"metadata": {"claim_request": R1, "n": 1}})),
            json!({"claim_request": R1, "agent_run": null})
        );
        // Before D1, or an older server; and a legacy original whose
        // claimed step carries no metadata at all.
        for before in [json!({"metadata": {}}), json!({"id": "s"})] {
            assert_eq!(
                expect(before),
                json!({"claim_request": null, "agent_run": null})
            );
        }
        assert_eq!(
            expect(json!({"metadata": {"claim_request": R1, "agent_run": "last"}})),
            json!({"claim_request": R1, "agent_run": "last"})
        );
    }
}
