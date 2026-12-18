//! [`ServedSettle`] over fixture bodies in the shapes the doors served on
//! 2026-12-14 (request ae8e13f7's receipt, run 07e2b6f7, the ledger and
//! the load at 23:14Z), trimmed to the fields judged.

use serde_json::{Value, json};

use super::*;
use crate::build_pool_draw::tests::served;
use crate::build_pool_supervisor::PullOutcome;

const OWNER: PoolIdentity<'static> = PoolIdentity {
    account: "codex@algedonic.dev",
    agent: "agent-codex",
    pool: "robots:sol",
};

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}
fn request() -> Uuid {
    id(1)
}
fn job() -> Uuid {
    id(2)
}
fn step() -> Uuid {
    id(3)
}
fn run() -> Uuid {
    id(4)
}
fn building() -> Uuid {
    id(5)
}

fn receipt_path() -> String {
    format!("/api/stations/claims/{}", request())
}
fn job_path(job: Uuid) -> String {
    format!("/api/jobs/{job}")
}

fn claimed_step() -> Value {
    json!({"id": step(), "job_id": job(), "spec_slug": "build",
           "status": "active", "assignee_id": OWNER.agent})
}

fn receipt() -> Value {
    json!({
        "version": 2, "event_id": id(9), "request_id": request(), "actor": OWNER.agent,
        "station": {"name": "build"},
        "selected": {"job_id": job(), "step_id": step()},
        "claimed_step": claimed_step(),
        "selected_at": "2026-12-14T23:14:28.231612037Z",
    })
}

/// A run of the same packet, step and agent that cites another request's
/// receipt: the claim that took the step after this one ended.
fn later_run(run: u128, request: u128) -> Value {
    let mut cited = receipt();
    cited["request_id"] = json!(id(request));
    json!({"id": id(run), "kind": "agent-run", "status": "open",
    "opened_at": "2026-12-14T23:40:00Z",
    "metadata": {
        "packet": job(), "agent": OWNER.account, "claim_receipt": claimed_step(),
        "selected_by": {"next": {"receipt_json": cited.to_string()}},
    }})
}

/// The doors, each answering 200 with a body a test may change. The run
/// is building and charged, so the pull settles unless a test moves one.
struct Doors {
    answers: BTreeMap<String, Result<Served, String>>,
}

impl Doors {
    fn new() -> Self {
        let original = receipt();
        let mut doors = Self {
            answers: BTreeMap::new(),
        };
        doors.put(receipt_path(), &original);
        doors.put(
            job_path(job()),
            &json!({"id": job(), "kind": "backlog-item", "status": "open", "steps": [
                {"id": step(), "job_id": job(), "spec_slug": "build", "status": "active",
                 "metadata": {"agent_run": run()}},
            ]}),
        );
        doors.put(
            job_path(run()),
            &json!({"id": run(), "kind": "agent-run", "status": "open",
                "opened_at": "2026-12-14T23:14:32Z",
                "metadata": {
                    "packet": job(),
                    "agent": OWNER.account,
                    "claim_receipt": claimed_step(),
                    "selected_by": {"next": {"receipt_json": original.to_string()}},
                },
                "steps": [{"id": building(), "spec_slug": "building", "status": "active"}]}),
        );
        doors.put(
            "/api/agents".into(),
            &json!({"total": 1, "data": [
                {"id": OWNER.agent, "aliases": [OWNER.account], "model_class": "sol"}]}),
        );
        doors.put(
            "/api/claims/capacity".into(),
            &json!({"basis": "current-reservation-ledger", "complete": true, "total_claims": 1,
                "total_pools": 1, "pools": [served(OWNER.pool, "8", "1", &[])],
                "claims": [{"run": run(), "claim": {"job_id": run(), "step_id": building(),
                    "allocations": [{"pool": "host:w-1", "amount": "2.5"},
                                    {"pool": OWNER.pool, "amount": "1"}]}}]}),
        );
        doors.put(
            "/api/stations/load".into(),
            &json!({"data": [{"station": "gates", "feed": {
                "limit": 6, "count": 1, "room": 5, "may_start": true, "fed_by": ["build"],
                "runs": [{"run": run(), "station": "build"}], "depth": 0,
                "depth_read": "fixture", "unread": [], "read_at": "2026-12-14T23:14:28Z"}}]}),
        );
        doors
    }

    fn runs(&mut self, runs: &[Value]) {
        let body = json!({"total": runs.len(), "data": runs});
        self.put(runs_path(job()), &body);
    }

    fn body(&self, path: &str) -> Value {
        serde_json::from_str(&self.answers[path].as_ref().unwrap().body).unwrap()
    }

    /// The packet's run as its own door serves it is the one its list does.
    fn put(&mut self, path: String, body: &Value) {
        if path == job_path(run()) {
            self.runs(std::slice::from_ref(body));
        }
        self.answers.insert(
            path,
            Ok(Served {
                status: 200,
                body: body.to_string(),
            }),
        );
    }

    fn change(&mut self, path: &str, pointer: &str, value: Value) {
        let mut body = self.body(path);
        *body.pointer_mut(pointer).unwrap() = value;
        self.put(path.into(), &body);
    }

    fn answer(&mut self, path: &str, status: u16, body: &str) {
        self.answers.insert(
            path.into(),
            Ok(Served {
                status,
                body: body.into(),
            }),
        );
    }

    /// The run's `building` ends, and its claim leaves the ledger and the
    /// feed as the hand-off does in one act.
    fn hand_off(&mut self) {
        self.change(&job_path(run()), "/steps/0/status", json!("completed"));
        self.change("/api/claims/capacity", "/claims", json!([]));
        self.change("/api/claims/capacity", "/total_claims", json!(0));
        self.change("/api/stations/load", "/data/0/feed/runs", json!([]));
    }

    /// Judge as a caller does: GET each path asked for, in order.
    fn judge(&self) -> (Judged<'static>, Vec<String>) {
        let mut settle = ServedSettle::default();
        let mut read = Vec::new();
        loop {
            match settle.judge(OWNER, 7, request()) {
                Judged::Read(path) => {
                    assert!(!read.contains(&path), "{path} was asked for twice");
                    settle.record(path.clone(), self.answers[&path].clone());
                    read.push(path);
                }
                judged => return (judged, read),
            }
        }
    }

    fn settles_on(&self) -> PullOutcome {
        match self.judge() {
            (Judged::Settles(receipt), _) => receipt.outcome().clone(),
            (other, _) => panic!("the pull did not settle: {other:?}"),
        }
    }

    #[track_caller]
    fn stands(&self, why: &str) {
        match self.judge() {
            (Judged::Unread(said), _) => assert!(said.contains(why), "{said}"),
            (other, _) => panic!("the reservation did not stand: {other:?}"),
        }
    }
}

fn accounts_the_run(outcome: PullOutcome) -> bool {
    matches!(outcome, PullOutcome::ClaimAccounted { run: found } if found == run())
}

#[test]
fn a_building_run_charged_in_the_pool_and_the_feed_is_accounted() {
    let doors = Doors::new();
    assert!(accounts_the_run(doors.settles_on()));
    assert_eq!(
        doors.judge().1,
        [
            receipt_path(),
            job_path(job()),
            job_path(run()),
            "/api/agents".into(),
            "/api/claims/capacity".into(),
            "/api/stations/load".into(),
        ],
        "the ledger is read after the run it judges"
    );
}

/// A large original is kept by reference on the run, as run 07e2b6f7's
/// is: the reference's own hash and size must be this receipt's.
#[test]
fn a_run_citing_the_original_by_reference_is_the_same_run() {
    let encoded = serde_json::to_vec(&json!(receipt().to_string())).unwrap();
    let reference = |sha256: String| {
        json!({"$evidence": {"file_id": id(8), "sha256": sha256, "mime": "application/json",
                             "encoding": "json-v1", "size_bytes": encoded.len()}})
    };
    let mut doors = Doors::new();
    let cites = "/metadata/selected_by/next/receipt_json";
    doors.change(
        &job_path(run()),
        cites,
        reference(boss_core::evidence::sha256_hex(&encoded)),
    );
    assert!(accounts_the_run(doors.settles_on()));
    assert!(
        !doors
            .judge()
            .1
            .iter()
            .any(|path| path.starts_with(FILE_DOOR)),
        "a whole reference is judged on its own hash, with no file read"
    );
    // A reference to another receipt's whole text: its file is read in
    // case it is a manifest, and it is not.
    let mut later = receipt();
    later["request_id"] = json!(id(77));
    let other = serde_json::to_vec(&json!(later.to_string())).unwrap();
    let mut doors = Doors::new();
    doors.change(
        &job_path(run()),
        cites,
        json!({"$evidence": {"file_id": id(8), "sha256": boss_core::evidence::sha256_hex(&other),
                             "mime": "application/json", "encoding": "json-v1",
                             "size_bytes": other.len()}}),
    );
    doors.answer(&file_path(id(8)), 200, std::str::from_utf8(&other).unwrap());
    doors.stands("does not cite");
}

fn file_path(file: Uuid) -> String {
    format!("{FILE_DOOR}{file}")
}

/// The manifest `boss dispatch` keeps an original by above one file
/// (`boss-dispatch-selection-parts-v1`), as the bytes its reference names.
fn manifest_of(original: &str) -> Vec<u8> {
    use crate::selection_parts::{SELECTION_PARTS_FORMAT, SelectionPart, SelectionParts};
    serde_json::to_vec(&SelectionParts {
        format: SELECTION_PARTS_FORMAT.into(),
        size_bytes: original.len() as u64,
        sha256: boss_core::evidence::sha256_hex(original.as_bytes()),
        parts: vec![SelectionPart {
            offset: 0,
            payload_bytes: original.len() as u64,
            reference: json!({"$evidence": {"file_id": id(81), "sha256": "0".repeat(64),
                "mime": "application/octet-stream", "encoding": "bytes", "size_bytes": 1}}),
        }],
    })
    .unwrap()
}

fn cites_manifest(doors: &mut Doors, bytes: &[u8]) {
    doors.change(
        &job_path(run()),
        "/metadata/selected_by/next/receipt_json",
        json!({"$evidence": {"file_id": id(8), "sha256": boss_core::evidence::sha256_hex(bytes),
                             "mime": "application/json", "encoding": "json-v1",
                             "size_bytes": bytes.len()}}),
    );
}

/// Review 16acab45 F1: above one file, dispatch keeps the receipt as a
/// parts manifest and the run cites the manifest. The seam reads that
/// file, checks it is the bytes cited, and that the manifest's own count
/// and digest are this receipt's text. Ten builder runs on record cite one.
#[test]
fn a_run_citing_the_original_by_a_parts_manifest_is_the_same_run() {
    let bytes = manifest_of(&receipt().to_string());
    let mut doors = Doors::new();
    cites_manifest(&mut doors, &bytes);
    doors.answer(&file_path(id(8)), 200, std::str::from_utf8(&bytes).unwrap());
    assert!(accounts_the_run(doors.settles_on()));
    assert_eq!(
        doors.judge().1[..4],
        [
            receipt_path(),
            job_path(job()),
            job_path(run()),
            file_path(id(8))
        ],
        "the manifest is read once the run cites it"
    );

    // A manifest of another receipt is another run's citation.
    let mut later = receipt();
    later["request_id"] = json!(id(77));
    let other = manifest_of(&later.to_string());
    let mut doors = Doors::new();
    cites_manifest(&mut doors, &other);
    doors.answer(&file_path(id(8)), 200, std::str::from_utf8(&other).unwrap());
    doors.stands("does not cite");

    // Bytes that are not the ones cited, or no bytes at all, prove
    // nothing either way: the reservation stands on the read.
    let mut doors = Doors::new();
    cites_manifest(&mut doors, &bytes);
    doors.answer(&file_path(id(8)), 200, std::str::from_utf8(&other).unwrap());
    doors.stands("are not the bytes run");
    for (status, body) in [(404, "file not found"), (410, "gone"), (503, "store dark")] {
        doors.answer(&file_path(id(8)), status, body);
        doors.stands(&format!("{status}: {body}"));
    }
}

/// fb2ae493: an open run whose building was handed off is accounted by
/// its end, not by being open, and the feed is not asked to count it.
#[test]
fn a_handed_off_or_closed_run_with_no_charge_left_has_ended() {
    let mut handed = Doors::new();
    handed.hand_off();
    assert!(accounts_the_run(handed.settles_on()));
    assert!(!handed.judge().1.contains(&"/api/stations/load".to_string()));

    let mut closed = Doors::new();
    closed.hand_off();
    for status in ["closed", "cancelled"] {
        closed.change(&job_path(run()), "/status", json!(status));
        assert!(accounts_the_run(closed.settles_on()), "{status}");
    }
}

/// Review 16acab45 F2: either half of "ended" alone, each with the other
/// half still open: a cancelled run whose `building` is still active, and
/// an open run whose `building` was skipped. No charge is left for either.
#[test]
fn a_cancelled_run_or_a_skipped_building_with_no_charge_left_has_ended() {
    let cleared = || {
        let mut doors = Doors::new();
        doors.change("/api/claims/capacity", "/claims", json!([]));
        doors.change("/api/claims/capacity", "/total_claims", json!(0));
        doors
    };
    let mut cancelled = cleared();
    cancelled.change(&job_path(run()), "/status", json!("cancelled"));
    assert!(accounts_the_run(cancelled.settles_on()));
    let mut skipped = cleared();
    skipped.change(&job_path(run()), "/steps/0/status", json!("skipped"));
    assert!(accounts_the_run(skipped.settles_on()));
    // The control: with neither, the same cleared ledger is no end.
    cleared().stands("no one charge");
}

#[test]
fn an_ended_run_still_charged_keeps_the_reservation() {
    let mut doors = Doors::new();
    doors.change(&job_path(run()), "/status", json!("closed"));
    doors.stands("still holds");
    let mut doors = Doors::new();
    doors.change(&job_path(run()), "/steps/0/status", json!("completed"));
    doors.stands("still holds");
}

#[test]
fn an_open_run_neither_charged_nor_ended_keeps_the_reservation() {
    let ledger = "/api/claims/capacity";
    let mut doors = Doors::new();
    doors.change(ledger, "/claims", json!([]));
    doors.change(ledger, "/total_claims", json!(0));
    doors.stands("no one charge");
    let mut doors = Doors::new();
    doors.change(
        ledger,
        "/claims/0/claim/allocations/1/pool",
        json!("robots:opus"),
    );
    doors.stands("no one charge");
    let mut doors = Doors::new();
    doors.change(ledger, "/claims/0/claim/step_id", json!(id(99)));
    doors.stands("no one charge");
    let mut doors = Doors::new();
    doors.change("/api/stations/load", "/data/0/feed/runs", json!([]));
    doors.stands("does not count");
    let mut doors = Doors::new();
    doors.change("/api/stations/load", "/data/0/feed/runs", Value::Null);
    doors.stands("does not count");
}

/// Item 2ae53ee2, evidence_20261216T0000Z: the charge is looked for in
/// the pool the agent draws now. Charged in the one it left, or with that
/// pool unknown, a run still building keeps the reservation; its end
/// needs no pool.
#[test]
fn a_charge_is_accounted_in_the_pool_the_agent_draws() {
    const OWN: &str = "account:openai:codex-1";
    let ledger = "/api/claims/capacity";
    let mut doors = Doors::new();
    let own = served(OWN, "3", "1", &[OWNER.agent]);
    doors.change(ledger, "/pools/0", own.clone());
    doors.stands(&format!("no one charge of its building in {OWN}"));
    doors.change(ledger, "/claims/0/claim/allocations/1/pool", json!(OWN));
    assert!(accounts_the_run(doors.settles_on()));

    doors.change(ledger, "/pools", json!([own, own]));
    doors.change(ledger, "/total_pools", json!(2));
    doors.stands("claimant-has-two-accounts");
    doors.change(ledger, "/pools/1/pool", Value::Null);
    doors.stands("whose account");
    doors.hand_off();
    assert!(accounts_the_run(doors.settles_on()));
}

/// An absent row ends a run only in a ledger that says it is whole.
#[test]
fn a_partial_ledger_proves_no_end() {
    for (pointer, value) in [
        ("/complete", json!(false)),
        ("/basis", json!("projection")),
        ("/total_claims", json!(1)),
    ] {
        let mut doors = Doors::new();
        doors.hand_off();
        doors.change("/api/claims/capacity", pointer, value);
        doors.stands("not a complete reservation ledger");
    }
}

#[test]
fn a_run_naming_another_step_or_packet_accounts_nothing() {
    for pointer in [
        "/metadata/claim_receipt/id",
        "/metadata/claim_receipt/job_id",
    ] {
        let mut doors = Doors::new();
        doors.change(&job_path(run()), pointer, json!(id(99)));
        doors.stands("claimed another step");
    }
}

/// A later pull that claimed the same step again is another acquisition:
/// its run names the same job, step and agent, and cites its own receipt.
#[test]
fn a_later_claim_of_the_same_step_accounts_nothing_for_this_request() {
    let mut later = receipt();
    later["request_id"] = json!(id(77));
    for cites in [json!(later.to_string()), Value::Null] {
        let mut doors = Doors::new();
        doors.change(
            &job_path(run()),
            "/metadata/selected_by/next/receipt_json",
            cites,
        );
        doors.stands("does not cite");
    }
}

#[test]
fn a_run_by_another_agent_accounts_nothing() {
    for agent in ["claude@algedonic.dev", "agent-claude"] {
        let mut doors = Doors::new();
        doors.change(&job_path(run()), "/metadata/agent", json!(agent));
        doors.stands("runs as");
    }
    // An account no registry row ties to the actor, and one two rows do.
    let mut doors = Doors::new();
    doors.change("/api/agents", "/data/0/aliases", json!([]));
    doors.stands("runs as");
    let mut doors = Doors::new();
    doors.put(
        "/api/agents".into(),
        &json!({"total": 2, "data": [
            {"id": OWNER.agent, "aliases": [OWNER.account]},
            {"id": "agent-other", "aliases": [OWNER.account]}]}),
    );
    doors.stands("ambiguous");
    let mut doors = Doors::new();
    doors.change("/api/agents", "/total", json!(2));
    doors.stands("not the whole registry");
}

#[test]
fn a_packet_that_does_not_serve_the_claimed_step_accounts_nothing() {
    let mut doors = Doors::new();
    doors.change(&job_path(job()), "/steps", json!([]));
    doors.stands("serves no step");
}

/// Item 181ae630: run 84c70707 ended and packet 0d9a9b86's build step no
/// longer names it, as most native pulls at the build station end. The run
/// still cites the original, so the pull settles on it from that side: with
/// no edge, with an unreadable one, and with a later claim's.
#[test]
fn a_claimed_step_that_lost_its_run_edge_settles_on_the_run_that_cites_it() {
    for metadata in [
        json!({}),
        json!({"agent_run": ""}),
        json!({"agent_run": Uuid::nil()}),
        json!({"agent_run": id(44)}),
    ] {
        let mut doors = Doors::new();
        doors.hand_off();
        let later = later_run(44, 77);
        doors.put(job_path(id(44)), &later);
        let ours = doors.body(&job_path(run()));
        doors.runs(&[later, ours]);
        doors.change(&job_path(job()), "/steps/0/status", json!("completed"));
        doors.change(&job_path(job()), "/steps/0/metadata", metadata.clone());
        assert!(accounts_the_run(doors.settles_on()), "{metadata}");
        let read = doors.judge().1;
        assert!(read.contains(&runs_path(job())), "{metadata}");
        // Charge and end are judged on the run found as on the run named.
        doors.change(&job_path(run()), "/steps/0/status", json!("active"));
        doors.stands("no one charge");
    }
}

/// The search reads a run's file only when no run cites the text, and never
/// one opened before the original was selected.
#[test]
fn a_lost_run_citing_a_parts_manifest_is_found_by_its_file() {
    let bytes = manifest_of(&receipt().to_string());
    let mut doors = Doors::new();
    cites_manifest(&mut doors, &bytes);
    doors.answer(&file_path(id(8)), 200, std::str::from_utf8(&bytes).unwrap());
    let mut earlier = later_run(43, 76);
    earlier["opened_at"] = json!("2026-12-14T22:00:00Z");
    earlier["metadata"]["selected_by"]["next"]["receipt_json"] = json!({"$evidence": {
        "file_id": id(88), "sha256": "0".repeat(64), "mime": "application/json",
        "encoding": "json-v1", "size_bytes": 9}});
    let ours = doors.body(&job_path(run()));
    doors.runs(&[earlier.clone(), ours.clone()]);
    doors.change(&job_path(job()), "/steps/0/metadata", json!({}));
    assert!(accounts_the_run(doors.settles_on()));
    assert!(!doors.judge().1.contains(&file_path(id(88))));

    // One opened since cannot be ruled out unread: the reservation stands
    // on its file, and so does one that does not say when it was opened.
    for opened in [json!("2026-12-14T23:15:00Z"), Value::Null] {
        earlier["opened_at"] = opened;
        doors.runs(&[earlier.clone(), ours.clone()]);
        doors.answer(&file_path(id(88)), 503, "store dark");
        doors.stands("503: store dark");
    }
}

#[test]
fn a_run_search_that_is_not_the_packets_whole_list_accounts_nothing() {
    let edgeless = || {
        let mut doors = Doors::new();
        doors.change(&job_path(job()), "/steps/0/metadata", json!({}));
        doors
    };
    let mut doors = edgeless();
    doors.change(&runs_path(job()), "/total", json!(2));
    doors.stands("not all of them");
    // A server that ignored the filter serves another packet's runs.
    for (pointer, value) in [
        ("/data/0/metadata/packet", json!(id(99))),
        ("/data/0/kind", json!("backlog-item")),
    ] {
        let mut doors = edgeless();
        doors.change(&runs_path(job()), pointer, value);
        doors.stands("serves");
    }
    // Two runs citing one receipt name no one run.
    let mut doors = edgeless();
    let ours = doors.body(&job_path(run()));
    let mut twin = ours.clone();
    twin["id"] = json!(id(45));
    doors.runs(&[ours, twin]);
    doors.stands("all cite this receipt");
}

/// No run of the packet cites this receipt: its robot may have died before
/// it filed one, or the claim was given back and taken again (item
/// eb0a3925 F2). The two read alike, so the reservation stands.
#[test]
fn a_claim_no_run_of_the_packet_cites_accounts_nothing() {
    for runs in [vec![], vec![later_run(44, 77)]] {
        for status in ["active", "ready", "completed"] {
            let mut doors = Doors::new();
            doors.change(&job_path(job()), "/steps/0/status", json!(status));
            doors.change(&job_path(job()), "/steps/0/metadata", json!({}));
            doors.runs(&runs);
            doors.stands("no run of packet");
        }
    }
}

fn stamped_pull_with_no_run(current_metadata: Value) -> Doors {
    let mut doors = Doors::new();
    let mut original = receipt();
    original["claimed_step"]["metadata"] = json!({"claim_request": request()});
    doors.put(receipt_path(), &original);
    doors.change(&job_path(job()), "/steps/0/metadata", current_metadata);
    doors.runs(&[later_run(44, 77)]);
    doors
}

#[test]
fn a_stamped_claim_still_held_can_send_only_its_saved_request() {
    let doors = stamped_pull_with_no_run(json!({"claim_request": request()}));
    let (judged, read) = doors.judge();
    assert_eq!(read, [receipt_path(), job_path(job()), runs_path(job())]);
    assert!(matches!(judged, Judged::ClaimStillHeld), "{judged:?}");
}

#[test]
fn a_stamped_claim_still_on_an_inactive_step_holds_the_reservation() {
    for status in ["ready", "completed", "skipped"] {
        let mut doors = stamped_pull_with_no_run(json!({"claim_request": request()}));
        doors.change(&job_path(job()), "/steps/0/status", json!(status));
        doors.stands("still carries the request but is not active");
    }
}

#[test]
fn an_invalid_request_stamp_holds_the_reservation() {
    let doors = stamped_pull_with_no_run(json!({"claim_request": "unreadable"}));
    doors.stands("the claimed step serves an invalid claim request");
}

#[test]
fn a_given_back_claim_requires_the_whole_run_list() {
    for metadata in [json!({}), json!({"claim_request": id(77)})] {
        let mut doors = stamped_pull_with_no_run(metadata);
        let (judged, read) = doors.judge();
        assert_eq!(read, [receipt_path(), job_path(job()), runs_path(job())]);
        assert!(
            matches!(judged, Judged::ClaimGivenBack(ref receipt)
            if matches!(receipt.outcome(), PullOutcome::ClaimGivenBack)),
            "{judged:?}"
        );
        doors.change(&runs_path(job()), "/total", json!(2));
        doors.stands("not all of them");
    }
}

/// Every door of the search itself, as of the walk above it.
#[test]
fn a_refused_or_unreadable_run_search_keeps_the_reservation() {
    let mut doors = Doors::new();
    doors.change(&job_path(job()), "/steps/0/metadata", json!({}));
    for (status, body) in [(403, "outside read scope"), (503, "database unreachable")] {
        doors.answer(&runs_path(job()), status, body);
        doors.stands(body);
    }
}

/// A wrong target answers instead of erroring: the packet read must be
/// the packet asked for, and the run an agent-run.
#[test]
fn a_body_that_is_not_the_record_asked_for_accounts_nothing() {
    for path in [job_path(job()), job_path(run())] {
        let mut doors = Doors::new();
        doors.change(&path, "/id", json!(id(99)));
        doors.stands("is not the packet asked for");
    }
    let mut doors = Doors::new();
    doors.change(&job_path(run()), "/kind", json!("backlog-item"));
    doors.stands("is not an agent-run");
}

#[test]
fn a_refused_or_unreadable_read_at_any_stage_keeps_the_reservation() {
    let paths = Doors::new().judge().1;
    assert_eq!(paths.len(), 6, "every stage is tried");
    for path in paths {
        let mut doors = Doors::new();
        doors.answer(&path, 403, "outside current read scope");
        doors.stands("403: outside current read scope");
        doors.answer(&path, 503, "database unreachable");
        doors.stands("503");
        doors.answer(&path, 200, "<html>");
        doors.stands(&path);
        doors
            .answers
            .insert(path.clone(), Err("no route to host".into()));
        doors.stands("no route to host");
    }
}

#[test]
fn only_the_receipt_doors_own_404_is_no_selection() {
    let door = receipt_path();
    let mut doors = Doors::new();
    doors.answer(
        &door,
        404,
        &json!({"request_id": request(), "receipt": null}).to_string(),
    );
    let (judged, read) = doors.judge();
    assert!(matches!(judged, Judged::NoSelection), "{judged:?}");
    assert_eq!(read, [receipt_path()]);
    for body in [
        String::new(),
        json!({"request_id": request()}).to_string(),
        json!({"request_id": id(99), "receipt": null}).to_string(),
    ] {
        doors.answer(&door, 404, &body);
        doors.stands("404");
    }
}

#[test]
fn a_receipt_for_another_request_station_or_agent_settles_nothing() {
    for (pointer, value, why) in [
        ("/request_id", json!(id(99)), "another request"),
        ("/station/name", json!("review"), "InvalidSelection"),
        ("/actor", json!("agent-claude"), "WrongOwner"),
    ] {
        let mut doors = Doors::new();
        doors.change(&receipt_path(), pointer, value);
        doors.stands(why);
        assert_eq!(doors.judge().1, [receipt_path()]);
    }
}

/// ecc45bb1 Q1: the station's own Empty original settles to Empty at the
/// time the station wrote, with no further read.
#[test]
fn an_empty_receipt_settles_to_empty_on_its_own() {
    let mut doors = Doors::new();
    doors.put(
        receipt_path(),
        &json!({"version": 2, "event_id": id(9), "request_id": request(),
                "actor": OWNER.agent, "station": {"name": "build"},
                "outcome": "empty", "check_at": "2026-12-14T23:30:00Z"}),
    );
    let PullOutcome::Empty { check_at } = doors.settles_on() else {
        panic!("an Empty original settles to Empty");
    };
    assert_eq!(check_at.to_rfc3339(), "2026-12-14T23:30:00+00:00");
    assert_eq!(doors.judge().1, [receipt_path()]);
}

fn refused_receipt() -> Value {
    let mut refused = receipt();
    let mut step = claimed_step();
    step["status"] = json!("ready");
    refused.as_object_mut().unwrap().remove("claimed_step");
    refused["refused_step"] = step;
    refused["outcome"] = json!("resource-refused");
    refused["refusal"] = json!({"pool": "robots:sol"});
    refused["station"]["empty_recheck_minutes"] = json!(5);
    refused
}

#[test]
fn a_resource_refused_receipt_settles_to_refused_on_its_own() {
    let mut doors = Doors::new();
    doors.put(receipt_path(), &refused_receipt());
    let PullOutcome::Refused(refusal) = doors.settles_on() else {
        panic!("a resource refusal settles to Refused");
    };
    assert_eq!(refusal.resource, "robots:sol");
    assert_eq!(refusal.event, id(9));
    assert_eq!(
        refusal.check_at.to_rfc3339(),
        "2026-12-14T23:19:28.231612037+00:00",
        "the station's interval after the refusal it wrote"
    );
    assert_eq!(doors.judge().1, [receipt_path()]);
}

/// Review 55494083 F2: the refusal reads, and what it lacks is the
/// station row's interval, so the hold names that.
#[test]
fn a_refusal_whose_station_states_no_interval_says_which_number_is_missing() {
    for absent in [true, false] {
        let mut refused = refused_receipt();
        let station = refused["station"].as_object_mut().unwrap();
        station.insert("empty_recheck_minutes".into(), json!(null));
        if absent {
            station.remove("empty_recheck_minutes");
        }
        let mut doors = Doors::new();
        doors.put(receipt_path(), &refused);
        doors.stands("no empty_recheck_minutes");
    }
}

/// The seam itself: an unfinished pass is Unread to the runner, never an
/// absence that would re-send the pull.
#[test]
fn the_seam_answers_unread_until_every_read_is_in() {
    let mut settle = ServedSettle::default();
    assert!(matches!(
        settle.receipt(OWNER, 7, request(), None),
        Answer::Unread(why) if why.contains("was not read")
    ));
    for (path, answer) in Doors::new().answers {
        settle.record(path, answer);
    }
    assert!(matches!(
        settle.receipt(OWNER, 7, request(), None),
        Answer::Receipt(_)
    ));
}

/// Review 52a25443: a pass that judges several requests reads the ledger
/// after the run of EACH. The first request's ledger was read before the
/// second's run, so it can show no end of it.
#[test]
fn another_request_is_judged_on_reads_of_its_own() {
    let doors = Doors::new();
    let mut pass = ServedSettle::default();
    let read_all = |pass: &mut ServedSettle| {
        let mut read = Vec::new();
        while let Judged::Read(path) = pass.judge(OWNER, 7, request()) {
            pass.record(path.clone(), doors.answers[&path].clone());
            read.push(path);
        }
        read
    };
    let first = read_all(&mut pass);
    assert!(pass.asked("/api/claims/capacity"));
    assert!(read_all(&mut pass).is_empty(), "one request reads once");

    let Judged::Read(path) = pass.judge(OWNER, 8, id(11)) else {
        panic!("another request's receipt is not read yet");
    };
    assert_eq!(path, format!("/api/stations/claims/{}", id(11)));
    assert!(!pass.asked("/api/claims/capacity"));
    assert_eq!(read_all(&mut pass), first, "and back again");
}

/// Review 52a25443: only a `json-v1` reference can be a manifest. The
/// same bytes under the `bytes` encoding are cited as a file, whatever
/// they happen to parse as, and are never read.
#[test]
fn a_manifest_cited_under_another_encoding_is_no_citation() {
    let bytes = manifest_of(&receipt().to_string());
    let mut doors = Doors::new();
    cites_manifest(&mut doors, &bytes);
    doors.answer(&file_path(id(8)), 200, std::str::from_utf8(&bytes).unwrap());
    doors.change(
        &job_path(run()),
        "/metadata/selected_by/next/receipt_json/$evidence/encoding",
        json!("bytes"),
    );
    doors.stands("does not cite");
    assert!(!doors.judge().1.contains(&file_path(id(8))));
}
