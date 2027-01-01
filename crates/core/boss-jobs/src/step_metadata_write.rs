//! THE TWO STEP-METADATA DOORS, AS PURE RULES (backlog e39a9d2a).
//!
//! A step's metadata had two writers: the step PUT, which overlaid its
//! body onto the stored step and so REPLACED `metadata` wholesale, and
//! the merge door, `PATCH /api/jobs/{id}/steps/{step_id}/metadata`,
//! which lands keys one at a time and deletes a key sent as `null`.
//!
//! The PUT now refuses ANY body that carries `metadata`
//! ([`put_carries_metadata`]), so a body's keys have one way in, the
//! merge door; the merge door answers a re-send that changes
//! nothing on a terminal step with success ([`patch_is_noop`]). Both
//! rules are here, pure, so the handlers do only the I/O and the test
//! doubles that answer the way the real API does (the boss-cli stub,
//! the dispatcher mocks) can call the same function rather than
//! retyping it (CLAUDE.md §9a).

use serde_json::{Map, Value};

/// The hint the step PUT's metadata refusal carries — ONE copy, the
/// same shape as [`crate::corrections::TERMINAL_STEP_HINT`]: the door
/// that works, named, because the caller is by definition trying to
/// change some keys and leave the rest alone.
///
/// It named a second road until Stage 2 of design 93d2bddb ended
/// (backlog e39a9d2a): "or read the step and send every stored key
/// back". That read-merge-write was the form every writer in the tree
/// used, and every one raced a concurrent key; each has moved to the
/// merge door, so the road is closed and the hint no longer offers it.
pub const METADATA_BODY_HINT: &str = "a step PUT does not write metadata. Send the keys you \
     change through the step merge door, PATCH /api/jobs/{id}/steps/{step_id}/metadata, \
     where a key sent as null is deleted and every key you leave out is kept; then PUT the \
     status alone. A PUT without a metadata key is never judged by this rule.";

/// PURE: does this step PUT body carry `metadata` — the one thing the
/// PUT refuses (design 93d2bddb's decided end state)? A key present
/// with ANY value counts, `null` included: the PUT stored a null
/// wholesale, which is a clear the merge door does key by key.
pub fn put_carries_metadata(body: &Value) -> bool {
    body.get("metadata").is_some()
}

/// The `error` the step PUT answers, with 409, when the row moved
/// between the handler's read and its write
/// ([`crate::port::JobsError::StepChanged`], backlog e381689d) — words
/// for a person. The compare has judged EVERY column since backlog
/// 6ec22d71 (a claim moves status and holder and no metadata), so the
/// text names the row, not its metadata (backlog 428332da).
pub const STEP_CHANGED_ERROR: &str = "step changed while this write was computed — the row is \
     no longer what the write read, so writing it would erase the other write";

/// The `code` the same 409 carries beside [`STEP_CHANGED_ERROR`] — the
/// machine's name for the one refusal a caller answers by sending the
/// same request again, since nothing was written. A caller recognises
/// the refusal by THIS, never by the words (backlog 2aa2b19e): the
/// words were copied byte-for-byte into the gate runner, the ops
/// runner and two test harnesses, five copies held equal by nothing, so
/// rewording them for a person meant editing a shell script's match.
/// The shell copies of this code are held to it by boss-testing's
/// `the_step_race_is_matched_by_its_code`, which names a drifting file.
pub const STEP_CHANGED_CODE: &str = "step_changed";

/// DELETE AFTER ONE RELEASE (the review of car 24eb9471). The words the
/// same 409 carried before it had a code, and nothing else — the ONE
/// place they are defined. While a jobs API that predates the code can
/// still be what a caller reaches (a runner or CLI rolled out ahead of
/// the server), those exact words are the race too, so [`is_step_race`]
/// and the two shell runners accept them for one release. The runners'
/// copies are held to this by boss-testing's
/// `the_step_race_is_matched_by_its_code`; delete all three together.
pub const STEP_CHANGED_ERROR_BEFORE_THE_CODE: &str = "step changed while this write was \
     computed — its metadata is no longer what the write read, so writing it would erase the \
     other write";

/// PURE: is this 409 body the step race — the refusal a caller answers
/// by sending the same status-only request again? Its `code` is
/// [`STEP_CHANGED_CODE`]; or, for one release, its `error` is exactly
/// [`STEP_CHANGED_ERROR_BEFORE_THE_CODE`]. Never the current words.
pub fn is_step_race(body: &Value) -> bool {
    body.get("code").and_then(Value::as_str) == Some(STEP_CHANGED_CODE)
        || body.get("error").and_then(Value::as_str) == Some(STEP_CHANGED_ERROR_BEFORE_THE_CODE)
}

/// Metadata keys the PROTOCOL writes and no step writer may (backlog
/// b433bdf3). `outcome_kind` is materialised from the spec's
/// `metadata_defaults`, and the step PUT reads the stored value to let
/// an `aborted` terminal complete past its blockers — so a writer that
/// could set it on an ordinary terminal, through either door, and then
/// PUT a bare completion walked round the blocker gate; one that could
/// delete it turned a real abort into a gated step.
///
/// `audience` is materialised from the spec's `audience` (who the step
/// is for), and it is claim-for authority: the executor an `individual`
/// audience names may start the step for someone else (design
/// 611fbffd). The claim door reads that from the pinned protocol, not
/// from this key — but a writer that could rewrite it would still make
/// every reader of the step's metadata (the queue, the brief, the page)
/// state a declaration the protocol never made (the adversarial review
/// of car 611fbffd, 2026-09-26: PATCH `{"audience":{"individual":<self>}}`
/// answered 204).
///
/// `written_by` names the one machine actor whose record the step
/// believes ([`crate::written_by`], backlog aa816dd4). A writer that
/// could delete it could then write the record it guards, so it is
/// frozen as the protocol materialised it. `written_by_alone` beside it
/// says no person writes that record either, and is frozen with it.
///
/// `signer_is_not_filer` bars the packet's filer from the signature
/// ([`crate::filer_never_signs`], design 71f1113a Q1). A filer who could
/// delete it could then sign, so it is frozen the same way.
///
/// `records_before_claim` lists the records a step's starter writes
/// before anyone holds it ([`crate::records_before_claim`], backlog
/// e6b05dd6). A writer that could delete it could then write such a
/// record after the claim, so it is frozen the same way. Its companion
/// `records_before_claim_closed_at` is written by the claim CAS alone,
/// the first time the step is claimed: a writer that could delete it
/// could reopen the step to those records after a release (re-review
/// 211cbae4 B1), and one that could add it could close them on a step
/// nobody claimed.
///
/// `held_for_parent_route` links a route wait to the pop that observed
/// it. Its writer is the return transaction (aae79d4d).
///
/// `measured_at_admission` is written by the frame planner. The tag duty
/// uses that finding at completion (631e65d8).
///
/// `claim_request` names the station pull that holds the step. Its
/// writers are the claim and the merge that ends it
/// ([`crate::agent_runs::claim_request`], design 928cb553 D1): a writer
/// that could set it could pass another pull's claim off as its own.
///
/// `verdict_marked` is the mark a review verdict leaves on its car's
/// review step ([`crate::detached_verdict::MARK`], backlog d13c6642). A
/// step release lands only while it still reads as it was judged, so a
/// writer that could put the old value back could take a verdict off the
/// car in silence (review 943bf29a F4). Its one writer is the job metadata
/// door that recorded the verdict, straight to the store.
///
/// `fulfilled_by` names the protocol a hand-off step is answered by. A
/// launch, a verdict and the loss of a gate find a Testing frame's `test`
/// step by it ([`crate::testing_frame`]), so a writer that could clear it
/// sent the launch round the station (review 98ef341b F1).
///
/// The step's agent block is the protocol's as well, and its keys are
/// [`crate::agent_spec::KEYS`], read from there by
/// [`protocol_keys_changed`] rather than copied here.
pub const PROTOCOL_KEYS: &[&str] = &[
    crate::qualified_slice::CONTRACT_KEY,
    crate::qualified_slice::RECORD_KEY,
    "outcome_kind",
    "audience",
    crate::eligibility::WORKFLOW_KEY,
    crate::written_by::KEY,
    crate::written_by::ALONE,
    crate::filer_never_signs::KEY,
    crate::credential_executor::KEY,
    crate::records_before_claim::KEY,
    crate::records_before_claim::CLAIMED_KEY,
    crate::station_returns::HELD_FOR_PARENT_ROUTE,
    crate::station_frames::MEASURED_AT_ADMISSION,
    crate::agent_runs::claim_request::CLAIM_REQUEST_KEY,
    crate::detached_verdict::MARK,
    crate::station_tree::FULFILLED_BY_KEY,
];

/// The hint a refused protocol key carries, on both doors.
pub const PROTOCOL_KEYS_HINT: &str = "these metadata keys belong to the pinned protocol or \
     its reserved source writer, and ordinary writers may not set, change or delete them. Send the stored value back \
     unchanged, or leave the key out of a merge.";

/// PURE: the [`PROTOCOL_KEYS`] and agent block keys whose value in
/// `after` (the row as the write would leave it) differs from `stored` —
/// added, changed or removed. Empty for an unchanged re-send.
///
/// WHY THE AGENT BLOCK (backlog da0ee45e). `agent_profile` reading
/// `reviewer` is what bars a car's latest editor from its review on a
/// row that declares no `eligibility` ([`crate::eligibility::is_review`]).
/// Measured through the router on Postgres, 2026-12-14: that editor's
/// claim answered 403, its PATCH `{"agent_profile":"builder"}` answered
/// 204, and the same claim then answered 200. The whole block is frozen,
/// because [`crate::agent_spec::projected`] reads its keys together and
/// only the registry's materialisation writes them.
pub fn protocol_keys_changed(stored: &Value, after: &Value) -> Vec<&'static str> {
    PROTOCOL_KEYS
        .iter()
        .chain(&crate::agent_spec::KEYS)
        .copied()
        .filter(|k| stored.get(k) != after.get(k))
        .collect()
}

/// The step fields a PUT body may not move, in the order it reports
/// them (backlog b433bdf3). Each is the step's place in its protocol:
/// `kind` chooses the kind bundle's required fields and the assurance
/// floor; `spec_slug` names the step to every predicate and rule;
/// `sort_order` is the index a completed step is paired back to its
/// spec by, and so chooses the terminal that closes the packet;
/// `blocked_by` is what the blocker gate reads; `fields` is the
/// required-at-done contract. A read-merge-write sends each back as it
/// stands and is not judged.
///
/// `assurance_required` is the weakest stamp the step accepts — the
/// Workflow may raise it, never a writer (36352452: `null` lowered a
/// Presence step in memory, while the Pg UPDATE, which never names the
/// column, answered 204 over a write that did not land).
/// `step_plugin_version` is the plugin bundle the step was pinned to
/// when it was written, and drifted between the adapters the same way.
pub fn reshaped_fields(
    stored: &boss_core::job::Step,
    after: &boss_core::job::Step,
) -> Vec<&'static str> {
    [
        ("kind", stored.kind != after.kind),
        ("spec_slug", stored.spec_slug != after.spec_slug),
        ("sort_order", stored.sort_order != after.sort_order),
        ("blocked_by", stored.blocked_by != after.blocked_by),
        ("fields", stored.fields != after.fields),
        (
            "assurance_required",
            stored.assurance_required != after.assurance_required,
        ),
        (
            "step_plugin_version",
            stored.step_plugin_version != after.step_plugin_version,
        ),
    ]
    .into_iter()
    .filter_map(|(name, moved)| moved.then_some(name))
    .collect()
}

/// The hint the step PUT's reshape refusal carries.
pub const RESHAPED_FIELDS_HINT: &str = "a step's kind, slug, index, blocker edges, \
     required-at-done fields, assurance requirement and plugin version are its place in the \
     protocol the packet was admitted under, and a step PUT does not move them. Send them back as read, or leave them out. A packet moves \
     between protocol versions only through `boss job convert <packet> [--to vN]`, which \
     records the move.";

/// PURE: would merging `patch` into `stored` leave it exactly as it is?
/// Every key already holds the value sent, and every key sent as `null`
/// (a delete) is already absent. The merge door's idempotent re-send
/// test: the writers moved onto it (e39a9d2a) re-send on a redelivery
/// or a retry, and the PUT they replaced answered an unchanged re-send
/// to a terminal step with success — so the door they moved to must too.
pub fn patch_is_noop(stored: &Value, patch: &Map<String, Value>) -> bool {
    let stored = stored.as_object();
    patch
        .iter()
        .all(|(k, v)| match (v, stored.and_then(|s| s.get(k))) {
            (Value::Null, held) => held.is_none(),
            (v, held) => held == Some(v),
        })
}

/// PURE: does `stored` still read as `expect` on every key `expect`
/// names? A `null` expected value is "absent, or null". The precondition
/// a write computed from a read of a few keys carries into the adapter,
/// which judges it under the row's lock in the write's own transaction
/// ([`crate::port::JobsRepository::merge_step_metadata_guarded_at`]): the
/// release door lifts the hold it judged or nothing (review 792b871a N1).
/// Narrower than the row version on purpose — an unrelated key written
/// since the read changes nothing the write rests on.
pub fn metadata_still_reads(stored: &Value, expect: &Map<String, Value>) -> bool {
    let stored = stored.as_object();
    expect.iter().all(|(k, v)| {
        let held = stored.and_then(|s| s.get(k)).unwrap_or(&Value::Null);
        held == v
    })
}

/// The header a step-metadata merge carries its WRITER'S judgement in
/// (backlog cd1f68c6): a JSON object of the keys the writer read and
/// decided on, each as it read them (`null` = absent), which the merge
/// door joins to its own precondition ([`join_expectations`]) and the
/// adapter judges under the write's row lock ([`metadata_still_reads`]).
/// A row that no longer reads so is the step race — 409
/// [`STEP_CHANGED_CODE`] — and nothing is written. A merge without it is
/// judged exactly as before.
///
/// WHY A HEADER AND NOT A BODY KEY. The body is the patch, every
/// top-level key of it a metadata key, so a reserved key there would be
/// a key no writer could ever set — and a jobs API that predates this
/// rule would STORE it on the step. An unknown header is ignored by an
/// old server, which leaves the write exactly as unjudged as it was.
///
/// Measured on origin/main a2fa9b091 (Codex review 5d605949 R1, and the
/// strike-release repair run c76fff92): the wire PATCH passed no
/// precondition at all, so every client that judged a review hold on
/// one read and wrote it many calls later — `boss rerail --finish` and
/// the auto-park refresh carrying a hold to the new head, the strike
/// release lifting a red-train hold — could erase or rebind a hold
/// written in between. Only the release door, in-process, could ask.
pub const EXPECT_HEADER: &str = "x-boss-expect-metadata";

/// PURE: `expect` as the [`EXPECT_HEADER`] value — its JSON, with every
/// character a header may not carry escaped as `\uXXXX`. A hold reason
/// is prose and carries em-dashes; a header value is visible ASCII, and
/// a proxy is free to mangle anything else. JSON's own escape is the
/// one both ends already read, so the value parses back to the same
/// object ([`expectation_from_header`]).
pub fn expectation_header(expect: &Map<String, Value>) -> String {
    use std::fmt::Write as _;
    let json = Value::Object(expect.clone()).to_string();
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() && c != '\u{7f}' {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                let _ = write!(out, "\\u{unit:04x}");
            }
        }
    }
    out
}

/// PURE: the judged keys an [`EXPECT_HEADER`] carries, or why it cannot
/// be read. A malformed precondition is refused, never dropped: a
/// writer that asked to be judged and was not is the race this header
/// exists to close.
pub fn expectation_from_header(raw: &[u8]) -> Result<Map<String, Value>, String> {
    let text = std::str::from_utf8(raw).map_err(|_| {
        format!("{EXPECT_HEADER} is not UTF-8, so the judgement it carries cannot be read")
    })?;
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(expect)) => Ok(expect),
        Ok(_) => Err(format!(
            "{EXPECT_HEADER} must be a JSON object of the metadata keys the write judged, each \
             as it was read (null = absent)"
        )),
        Err(e) => Err(format!("{EXPECT_HEADER} is not JSON: {e}")),
    }
}

/// PURE: the ONE precondition a merge carries when two parties judged
/// the row — the door's own (the release door's, or the server's read
/// of a hold-clearing write's reservation) and the writer's, from
/// [`EXPECT_HEADER`]. Their union; or, when they name one key with two
/// values, `Err` with that key: no row reads both ways, so the row has
/// already moved since the writer judged it, which is the step race
/// before the write reaches the lock. The writer's judgement never
/// REPLACES the door's — it can only narrow which rows the write lands
/// on, so no caller can talk its way past a check the door makes.
pub fn join_expectations(
    door: Option<Map<String, Value>>,
    judged: Option<Map<String, Value>>,
) -> Result<Option<Map<String, Value>>, String> {
    let Some(judged) = judged else {
        return Ok(door);
    };
    let mut joined = door.unwrap_or_default();
    for (key, value) in judged {
        match joined.get(&key) {
            Some(held) if held != &value => return Err(key),
            _ => {
                joined.insert(key, value);
            }
        }
    }
    Ok(Some(joined))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn slice_qualification_is_reserved_even_before_a_writer_is_enabled() {
        for key in [
            "claim_contract",
            "slice_qualification",
            "claim_request",
            "verdict_marked",
        ] {
            let stored = json!({key: {"generation": 1}});
            assert_eq!(protocol_keys_changed(&json!({}), &stored), vec![key]);
            assert_eq!(protocol_keys_changed(&stored, &json!({})), vec![key]);
            assert!(protocol_keys_changed(&stored, &stored).is_empty());
        }
    }

    #[test]
    fn parent_route_wait_evidence_is_owned_by_the_return_transaction() {
        let stored = json!({"held_for_parent_route": {"station": "parent", "outcome": "done"}});
        let unrelated_note = json!({"note": "reviewed"});
        assert!(protocol_keys_changed(&json!({}), &unrelated_note).is_empty());
        assert!(protocol_keys_changed(&stored, &stored).is_empty());
        assert_eq!(
            protocol_keys_changed(&json!({}), &stored),
            ["held_for_parent_route"]
        );
        assert_eq!(
            protocol_keys_changed(&stored, &unrelated_note),
            ["held_for_parent_route"]
        );
    }

    #[test]
    fn admission_measurement_is_owned_by_the_frame_planner() {
        assert!(PROTOCOL_KEYS.contains(&"measured_at_admission"));
    }

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    /// The header round-trips a hold reason's prose as visible ASCII
    /// (backlog cd1f68c6): every value `http` will put on a header, and
    /// the same object on the far side.
    #[test]
    fn a_judgement_rides_a_header_as_ascii_and_reads_back_whole() {
        let expect = obj(json!({
            "hold": "conductor re-judge at 29943365 — waits for a review 🚦 of this head\u{7f}",
            "hold_sha": "29943365",
            "releaser": null,
        }));
        let header = expectation_header(&expect);
        assert!(
            header.bytes().all(|b| (0x20..0x7f).contains(&b)),
            "visible ASCII only: {header}"
        );
        assert_eq!(expectation_from_header(header.as_bytes()), Ok(expect));
        assert!(expectation_from_header(b"[1]").is_err(), "an array");
        assert!(expectation_from_header(b"{not json").is_err());
        assert!(expectation_from_header(&[0xff, 0xfe]).is_err(), "not UTF-8");
    }

    /// The writer's judgement narrows the door's and never replaces it:
    /// a key both name with two values is the race, already lost.
    #[test]
    fn a_writers_judgement_joins_the_doors_and_cannot_replace_it() {
        let door = obj(json!({"hold": "x", "releaser": null}));
        let judged = obj(json!({"hold": "x", "hold_sha": "h1"}));
        assert_eq!(
            join_expectations(Some(door.clone()), Some(judged)),
            Ok(Some(obj(
                json!({"hold": "x", "releaser": null, "hold_sha": "h1"})
            )))
        );
        assert_eq!(
            join_expectations(Some(door.clone()), Some(obj(json!({"hold": "y"})))),
            Err("hold".to_string())
        );
        assert_eq!(join_expectations(Some(door.clone()), None), Ok(Some(door)));
        assert_eq!(join_expectations(None, None), Ok(None));
        assert_eq!(
            join_expectations(None, Some(obj(json!({"hold_sha": "h1"})))),
            Ok(Some(obj(json!({"hold_sha": "h1"}))))
        );
    }

    #[test]
    fn a_precondition_reads_only_the_keys_it_names_and_null_as_absent() {
        let stored = json!({"hold": "x", "hold_sha": "h1", "note": "anything", "gone": null});
        let as_read = obj(json!({"hold": "x", "hold_sha": "h1", "never": null, "gone": null}));
        assert!(metadata_still_reads(&stored, &as_read));
        for moved in [
            json!({"hold": "y"}),
            json!({"hold_sha": "h2"}),
            json!({"hold": null}),
            json!({"never": "now"}),
        ] {
            assert!(
                !metadata_still_reads(&stored, &obj(moved.clone())),
                "{moved}"
            );
        }
        assert!(metadata_still_reads(
            &json!(null),
            &obj(json!({"hold": null}))
        ));
    }

    #[test]
    fn any_metadata_key_is_carried_whatever_its_value() {
        for md in [json!({}), json!({"a": 1}), Value::Null, json!("x")] {
            assert!(
                put_carries_metadata(&json!({"status": "completed", "metadata": md})),
                "{md}"
            );
        }
    }

    #[test]
    fn a_status_only_body_carries_none() {
        assert!(!put_carries_metadata(&json!({"status": "completed"})));
        assert!(!put_carries_metadata(&json!({})));
        assert!(!put_carries_metadata(&Value::Null));
    }

    #[test]
    fn a_patch_whose_keys_already_hold_its_values_is_a_noop() {
        let stored = json!({"verdict": "green", "receipt": {"sha": "abc"}});
        assert!(patch_is_noop(&stored, &obj(json!({"verdict": "green"}))));
        assert!(patch_is_noop(
            &stored,
            &obj(json!({"receipt": {"sha": "abc"}}))
        ));
        assert!(patch_is_noop(&stored, &obj(json!({"absent": null}))));
        assert!(patch_is_noop(&stored, &Map::new()));
    }

    #[test]
    fn a_patch_that_changes_adds_or_deletes_a_key_is_not() {
        let stored = json!({"verdict": "green", "gone": null});
        assert!(!patch_is_noop(&stored, &obj(json!({"verdict": "red"}))));
        assert!(!patch_is_noop(&stored, &obj(json!({"new": 1}))));
        assert!(!patch_is_noop(&stored, &obj(json!({"verdict": null}))));
        // A stored null is still a stored KEY; a null patch deletes it.
        assert!(!patch_is_noop(&stored, &obj(json!({"gone": null}))));
    }

    #[test]
    fn a_protocol_key_added_changed_or_removed_is_named_and_a_resend_is_not() {
        let stored = json!({"outcome_kind": "completed", "note": 1});
        assert!(protocol_keys_changed(&stored, &stored).is_empty());
        assert!(protocol_keys_changed(&stored, &json!({"outcome_kind": "completed"})).is_empty());
        assert_eq!(
            protocol_keys_changed(&stored, &json!({"outcome_kind": "aborted"})),
            vec!["outcome_kind"]
        );
        assert_eq!(
            protocol_keys_changed(&stored, &json!({})),
            vec!["outcome_kind"]
        );
        assert_eq!(
            protocol_keys_changed(&json!({}), &json!({"outcome_kind": "aborted"})),
            vec!["outcome_kind"]
        );
        assert!(protocol_keys_changed(&Value::Null, &json!({"other": 1})).is_empty());
    }

    /// The step's audience is the protocol's (the review of car
    /// 611fbffd): written in, rewritten or removed, it is named; sent
    /// back as stored, it is not.
    #[test]
    fn the_audience_is_a_protocol_key() {
        let stored = json!({"audience": {"role": "platform-admin"}});
        assert!(protocol_keys_changed(&stored, &stored).is_empty());
        assert_eq!(
            protocol_keys_changed(&stored, &json!({"audience": {"individual": "emp-tech"}})),
            vec!["audience"]
        );
        assert_eq!(protocol_keys_changed(&stored, &json!({})), vec!["audience"]);
        assert_eq!(
            protocol_keys_changed(&json!({}), &json!({"audience": {"individual": "emp-tech"}})),
            vec!["audience"]
        );
    }

    /// The step's agent block is the protocol's (backlog da0ee45e): each
    /// of its keys is named when written in, rewritten or removed.
    #[test]
    fn every_agent_block_key_is_a_protocol_key() {
        for key in crate::agent_spec::KEYS {
            let stored = json!({key: "as projected"});
            assert!(protocol_keys_changed(&stored, &stored).is_empty());
            assert_eq!(
                protocol_keys_changed(&stored, &json!({key: "rewritten"})),
                vec![key]
            );
            assert_eq!(protocol_keys_changed(&stored, &json!({})), vec![key]);
            assert_eq!(protocol_keys_changed(&json!({}), &stored), vec![key]);
        }
    }

    #[test]
    fn a_step_sent_back_as_read_moves_nothing_and_each_move_is_named() {
        let job = boss_core::job::JobId::new();
        let stored = boss_core::job::Step::new(job, "task", "Work", 0);
        assert!(reshaped_fields(&stored, &stored.clone()).is_empty());
        let mut after = stored.clone();
        after.title = "Retitled".into();
        after.status = boss_core::job::StepStatus::Active;
        assert!(
            reshaped_fields(&stored, &after).is_empty(),
            "title and status are not the protocol's"
        );
        after.kind = "outcome".into();
        after.sort_order = 2;
        after.blocked_by = vec![boss_core::job::StepId::new()];
        after.spec_slug = Some("done".into());
        after.fields = vec![];
        let mut with_fields = stored.clone();
        with_fields.fields = vec![boss_core::job::StepField {
            required: true,
            filled_by: Default::default(),
            ..boss_core::job::StepField::new("evidence", "string")
        }];
        assert_eq!(
            reshaped_fields(&with_fields, &after),
            vec!["kind", "spec_slug", "sort_order", "blocked_by", "fields"]
        );
    }

    /// 36352452: the assurance requirement and the plugin version were
    /// taken from the body — stored in memory, dropped by Pg — so `null`
    /// lowered a Presence step in one adapter and 204'd over nothing in
    /// the other. Each is named when it moves, lowered or raised.
    #[test]
    fn the_assurance_requirement_and_plugin_version_are_named_when_moved() {
        let job = boss_core::job::JobId::new();
        let mut stored = boss_core::job::Step::new(job, "task", "Approve", 1);
        stored.assurance_required = Some(boss_core::job::Assurance::Presence);
        stored.step_plugin_version = 3;
        assert!(reshaped_fields(&stored, &stored.clone()).is_empty());

        let mut lowered = stored.clone();
        lowered.assurance_required = None;
        assert_eq!(
            reshaped_fields(&stored, &lowered),
            vec!["assurance_required"]
        );
        let mut raised = lowered.clone();
        raised.assurance_required = Some(boss_core::job::Assurance::Presence);
        assert_eq!(
            reshaped_fields(&lowered, &raised),
            vec!["assurance_required"]
        );
        let mut repinned = stored.clone();
        repinned.step_plugin_version = 4;
        assert_eq!(
            reshaped_fields(&stored, &repinned),
            vec!["step_plugin_version"]
        );
        assert!(RESHAPED_FIELDS_HINT.contains("assurance requirement"));
    }

    /// The race is named by its code, or for one release by the words a
    /// server from before the code sent — never by the current words,
    /// which are a person's (backlog 2aa2b19e, review of car 24eb9471).
    #[test]
    fn the_step_race_is_its_code_or_the_old_words_never_the_new() {
        assert!(is_step_race(
            &json!({"error": "anything", "code": STEP_CHANGED_CODE})
        ));
        assert!(is_step_race(
            &json!({"error": STEP_CHANGED_ERROR_BEFORE_THE_CODE})
        ));
        assert!(!is_step_race(&json!({"error": STEP_CHANGED_ERROR})));
        assert!(!is_step_race(
            &json!({"error": "step has unresolved blockers", "code": "blocked"})
        ));
        assert!(!is_step_race(&Value::Null));
        assert_ne!(STEP_CHANGED_ERROR, STEP_CHANGED_ERROR_BEFORE_THE_CODE);
    }

    #[test]
    fn the_hint_names_the_merge_door_and_offers_no_second_road() {
        assert!(METADATA_BODY_HINT.contains("PATCH /api/jobs/{id}/steps/{step_id}/metadata"));
        assert!(METADATA_BODY_HINT.contains("sent as null is deleted"));
        assert!(METADATA_BODY_HINT.contains("PUT the status alone"));
        assert!(!METADATA_BODY_HINT.contains("read-merge-write"));
    }
}
