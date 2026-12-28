//! THE READER OF A RESIDENT GATE PLACE (backlog 22c142af): what it
//! survives ([`Contact`]) and what it tells the caller who is waiting.
//!
//! It only reads. The resident supervisor owns the place and writes on
//! the packet why it stands where it stands, so the reader prints that
//! record rather than reading the 900 KB yard status every thirty seconds.
use super::*;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(30);

pub(super) async fn observe(http: &crate::machine_http::MachineClient, packet: &str) -> Result<()> {
    let say = |line: &str| eprintln!("boss gate: {line}");
    observe_on(
        &Doors::live(http)?,
        packet,
        POLL,
        super::super::ABSENCE_TOLERANCE,
        &say,
    )
    .await
}

/// PURE: where this resident gate stands, in the supervisor's own words.
fn standing(md: &Value, now: chrono::DateTime<chrono::Utc>) -> String {
    if model::native_observed(md) {
        return format!(
            "launched: its gate Job was created {}",
            md[model::OBSERVATION]["created_at"]
                .as_str()
                .unwrap_or("at an unrecorded time")
        );
    }
    // The resident refuses a client's renewal by design, so the stamp a
    // reader would judge a waiter by stays at its queue time. Three people
    // read that as a dead waiter on 2026-10-20 (4f242fd9).
    const RESIDENT: &str = "no client holds a resident place, so its heartbeat_at is the queue \
                            stamp and never moves";
    let stands = super::super::retained_line(md, now)
        .or_else(|| md.get(boss_jobs::yard::QUEUE_PLACE).and_then(place_line))
        .unwrap_or_else(|| {
            if md.get(model::INTENT).is_some() {
                "its launch intent is recorded and no native Job is observed yet".to_owned()
            } else {
                "no place recorded yet; the supervisor writes one on its next pass".to_owned()
            }
        });
    format!("waiting: {stands} ({RESIDENT})")
}

/// PURE: the place the supervisor wrote (`supervisor::place_writes`). The
/// counts are absent from one an older conductor wrote, and unsaid then.
fn place_line(place: &Value) -> Option<String> {
    let mut line = place.get("reason").and_then(Value::as_str)?.to_owned();
    if let (Some(running), Some(capacity)) = (
        place.get("running").and_then(Value::as_u64),
        place.get("capacity").and_then(Value::as_u64),
    ) {
        line.push_str(&format!("; {running} gates running, capacity {capacity}"));
    }
    if let Some(oldest) = place.get("oldest_accepted_at").and_then(Value::as_str) {
        line.push_str(&format!("; oldest request in line accepted {oldest}"));
    }
    Some(line)
}

/// PURE: the move that withdrew the settled gate-run `row`, when the
/// verdict its caller waits for is the successor's to give (backlog
/// 7fe00359). `None` for every other verdict, and for a move that ended
/// with no successor submitted.
fn moved_on(packet: &str, row: &Value) -> Result<Option<boss_jobs::gate_move::HostMove>> {
    let moved = boss_jobs::gate_move::departed_as(Uuid::parse_str(packet)?, &row["metadata"])
        .map_err(anyhow::Error::msg)?;
    Ok(moved.filter(|moved| !boss_jobs::gate_move::ended_unsent(moved, row)))
}

async fn read_pass(doors: &Doors<'_>, packet: &str) -> Result<(Value, Option<Receipt>)> {
    let row = read_on(doors, packet).await?;
    let receipt = if row.pointer("/metadata/gate_submission").is_some() {
        Some(submission::original_on(doors, packet).await?.1)
    } else {
        None
    };
    Ok((row, receipt))
}

fn receiptless_ownership(row: &Value, packet: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    super::super::unsubmitted_filing_line(row, packet, now).unwrap_or_else(|| {
        format!("{packet} has no recorded durable submission. Ownership is unknown.")
    })
}

async fn observe_on(
    doors: &Doors<'_>,
    packet: &str,
    poll: Duration,
    tolerance: Duration,
    say: &(dyn Fn(&str) + Sync),
) -> Result<()> {
    let mut packet = packet.to_owned();
    let mut contact = super::super::contact::Contact::new(&packet, tolerance);
    loop {
        let began = Instant::now();
        let Some((row, receipt)) = contact.judge(began, read_pass(doors, &packet).await)? else {
            tokio::time::sleep(poll).await;
            continue;
        };
        if let Some(verdict) = own_verdict(&packet, &row)? {
            if let Some(moved) = moved_on(&packet, &row)? {
                say(&format!(
                    "{packet} moved from {} to {} and keeps its place in line; now waiting on \
                     gate-run {}",
                    moved.from_node, moved.to_node, moved.to
                ));
                packet = moved.to.to_string();
                contact = super::super::contact::Contact::new(&packet, tolerance);
                continue;
            }
            println!("{}", verdict_line(&verdict, &packet, &row));
            if verdict != "green" {
                bail!(
                    "gate verdict: {verdict}; {}",
                    red_verdict_detail(&row).unwrap_or_default()
                );
            }
            return Ok(());
        }
        let now = boss_clock_client::wall_now();
        match receipt {
            Some(receipt) => {
                let md = row.get("metadata").context("gate lost metadata")?;
                say(&format!(
                    "resident owns {packet}; accepted {} by {}; {}",
                    receipt.applied_at,
                    receipt.actor,
                    standing(md, now)
                ));
            }
            None => say(&receiptless_ownership(&row, &packet, now)),
        }
        tokio::time::sleep(poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PACKET: &str = "b5be4885-0000-4000-8000-000000000001";
    const OUTAGE: &str = "storage failure: failed to lookup address information: Name or service \
                          not known";

    fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
        s.parse().unwrap()
    }

    /// A jobs API that answers call `n` with `answers[n]`, the last one
    /// thereafter: a status and a body.
    async fn stub(answers: Vec<(u16, String)>) -> (String, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let app = axum::Router::new().fallback(move || {
            let n = seen.fetch_add(1, Ordering::SeqCst);
            let (status, body) = answers[n.min(answers.len() - 1)].clone();
            async move {
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    body.into_response(),
                )
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, calls)
    }

    fn row(verdict: Option<&str>) -> (u16, String) {
        let metadata = verdict.map_or(json!({}), |v| json!({"verdict": v}));
        (
            200,
            json!({"id": PACKET, "metadata": {"branch": "fix/x"},
                "steps": [{"spec_slug": "record-verdict", "metadata": metadata}]})
            .to_string(),
        )
    }

    async fn watch(base: &str, tolerance: Duration) -> Result<()> {
        let http =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())?;
        let doors = Doors {
            http: &http,
            jobs_base: base.to_owned(),
            content_base: base.to_owned(),
            caller: Some(identity::Caller {
                id: "agent-test".into(),
                source: identity::Source::Env,
            }),
            native_args: vec![],
            create_program: None,
        };
        tokio::time::timeout(
            Duration::from_secs(20),
            observe_on(
                &doors,
                PACKET,
                Duration::from_millis(5),
                tolerance,
                &|_: &str| {},
            ),
        )
        .await
        .expect("the wait is bounded")
    }

    /// THE INCIDENT (2026-10-19): one 500 whose body is the API's own
    /// database lookup failing, then the packet, then its green.
    #[tokio::test]
    async fn a_wait_outlives_a_jobs_api_500_and_reads_the_verdict() {
        let (base, calls) = stub(vec![
            (500, OUTAGE.into()),
            (503, "the agents registry could not answer".into()),
            row(None),
            (502, "bad gateway".into()),
            row(Some("green")),
        ])
        .await;
        watch(&base, Duration::from_secs(180)).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 5, "every poll read once");
    }

    /// The same outage, never ending: lost contact, and never a verdict.
    #[tokio::test]
    async fn an_outage_past_the_tolerance_is_lost_contact() {
        let (base, _) = stub(vec![(500, OUTAGE.into())]).await;
        let error = watch(&base, Duration::from_millis(50)).await.unwrap_err();
        assert_eq!(
            super::super::super::lost_contact_exit(&error),
            Some(75),
            "{error:#}"
        );
        assert!(format!("{error:#}").contains(PACKET), "{error:#}");
    }

    /// A red is still a red (exit 1), and a refusal still ends the wait.
    #[tokio::test]
    async fn a_red_and_a_refusal_are_not_lost_contact() {
        for (answer, said) in [
            (row(Some("red")), "gate verdict: red"),
            ((403, "outside your scope".into()), "403 Forbidden"),
        ] {
            let (base, calls) = stub(vec![answer]).await;
            let error = watch(&base, Duration::from_secs(180)).await.unwrap_err();
            assert_eq!(super::super::super::lost_contact_exit(&error), None);
            assert!(format!("{error:#}").contains(said), "{error:#}");
            assert_eq!(calls.load(Ordering::SeqCst), 1, "ended at once");
        }
    }

    /// THE WAIT GOES ON AT THE SUCCESSOR (backlog 7fe00359): the original's
    /// withdrawal is not the answer its caller waits for. One whose move
    /// ended with no successor submitted is.
    #[tokio::test]
    async fn a_wait_follows_a_moved_request_to_its_successor() {
        use boss_jobs::gate_move;
        let from = Uuid::parse_str(PACKET).unwrap();
        let to = gate_move::successor_of(from).to_string();
        let moved = json!({"contract_version": 1, "from": from, "from_node": "w-1",
            "to": to, "to_node": "w-4", "accepted_at": "2026-12-28T00:00:00Z"});
        let withdrawn = |unsent: Option<&str>| {
            let mut receipt = json!({"verdict": "withdrawn", gate_move::MOVED_TO: moved});
            if let Some(why) = unsent {
                receipt[gate_move::NOT_SUBMITTED] = json!(why);
            }
            let claim = json!({"verdict_receipt": {gate_move::MOVED_TO: moved}});
            let key = "gate_orphan_claim";
            let body = json!({"id": PACKET, "metadata": {"branch": "fix/x", key: claim,
                    boss_jobs::metadata_immutability::KEY: {key: claim}},
                "steps": [{"spec_slug": "record-verdict", "status": "completed",
                    "metadata": {"verdict": "withdrawn", "receipt": receipt.to_string()}}]});
            (200, body.to_string())
        };
        let next = |verdict: Option<&str>| {
            let (status, body) = row(verdict);
            (status, body.replace(PACKET, &to))
        };
        let answers = vec![withdrawn(None), next(None), next(Some("green"))];
        let (base, calls) = stub(answers).await;
        watch(&base, Duration::from_secs(180)).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3, "each packet read in turn");

        let (base, calls) = stub(vec![withdrawn(Some("its run ended"))]).await;
        let error = watch(&base, Duration::from_secs(180)).await.unwrap_err();
        assert!(format!("{error:#}").contains("withdrawn"), "{error:#}");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "ended at once");
    }

    fn submitted(extra: Value) -> Value {
        let mut md = json!({
            "gate_submission": {"contract_version": 1},
            "queued_at": "2026-10-20T20:33:00Z",
            "queue_heartbeat_at": "2026-10-20T20:33:00Z",
        });
        let fields = md.as_object_mut().unwrap();
        fields.extend(extra.as_object().unwrap().clone());
        md
    }

    #[test]
    fn a_stale_filing_reports_an_expired_owner_and_the_supported_doors() {
        let row = json!({"status": "open", "opened_at": "2000-01-01T00:00:00Z",
            "metadata": {boss_jobs::gate_admission::FILING_PENDING: true}});
        let said = receiptless_ownership(&row, PACKET, at("2000-01-01T00:05:01Z"));
        assert!(said.contains("expired"), "{said}");
        assert!(said.contains("settle"), "{said}");
        assert!(
            said.contains(&format!("boss gate --withdraw {PACKET} --reason")),
            "{said}"
        );
        assert!(!said.contains("submission is pending"), "{said}");
    }

    #[test]
    fn a_filing_marker_distinguishes_pending_submission_from_unknown_ownership() {
        let now = at("2000-01-01T00:05:00Z");
        let filed = json!({"status": "open", "opened_at": "2000-01-01T00:00:00Z",
            "metadata": {boss_jobs::gate_admission::FILING_PENDING: true}});
        assert!(receiptless_ownership(&filed, PACKET, now).contains("submission is pending"));
        assert!(receiptless_ownership(&json!({}), PACKET, now).contains("Ownership is unknown"));
    }

    /// A waiter names its place, the running count against the bound and
    /// the oldest request in line (80f63289).
    #[test]
    fn a_waiting_place_names_its_position_the_capacity_and_the_oldest_request() {
        let now = at("2026-10-20T21:33:00Z");
        let reason = "position 2: behind 1 gate ahead in line; a first gate, by age";
        let md = submitted(json!({ boss_jobs::yard::QUEUE_PLACE: {
            "position": 2, "reason": reason, "running": 3, "capacity": 3,
            "oldest_accepted_at": "2026-10-20T20:00:00Z"}}));
        let said = standing(&md, now);
        for want in [
            reason,
            "3 gates running, capacity 3",
            "oldest request in line accepted 2026-10-20T20:00:00Z",
        ] {
            assert!(said.contains(want), "{want:?} missing: {said}");
        }
        // A place an older conductor wrote has no counts and invents none.
        let old = submitted(json!({ boss_jobs::yard::QUEUE_PLACE: {
            "position": 2, "reason": reason}}));
        let said = standing(&old, now);
        assert!(
            said.contains(reason) && !said.contains("capacity"),
            "{said}"
        );
        // No place yet is said, never a guessed number.
        let said = standing(&submitted(json!({})), now);
        assert!(said.contains("no place recorded yet"), "{said}");
    }

    /// A request the supervisor holds back says why and for how long
    /// (649a41fc): eight such gates sat eight days with the reason readable
    /// only in a cadence firing.
    #[test]
    fn a_held_back_request_says_why_and_for_how_long() {
        let md = submitted(json!({ crate::gate::QUEUE_RETAINED: {
            "reason": "content store answered 409", "since": "2026-10-20T20:33:30Z"}}));
        let said = standing(&md, at("2026-10-20T23:40:00Z"));
        assert!(
            said.contains("RETAINED since 2026-10-20T20:33:30Z (3h): content store answered 409"),
            "{said}"
        );
    }

    /// The frozen queue stamp reads as a dead waiter, so every waiting
    /// line says what it is (4f242fd9); a launched gate says it launched.
    #[test]
    fn a_waiting_place_labels_its_frozen_heartbeat_resident() {
        for md in [
            submitted(json!({})),
            submitted(json!({ crate::gate::QUEUE_RETAINED: {
                "reason": "held", "since": "2026-10-20T20:33:30Z"}})),
        ] {
            let said = standing(&md, at("2026-10-20T21:33:00Z"));
            assert!(
                said.contains("its heartbeat_at is the queue stamp and never moves"),
                "{said}"
            );
        }
        let mut launched = submitted(json!({
            model::INTENT: {"sha256": "aa"},
            model::OBSERVATION: {"uid": "u", "request_sha256": "aa",
                "created_at": "2026-10-20T21:00:00Z"},
        }));
        // An observation nothing binds is not a launch.
        let said = standing(&launched, at("2026-10-20T21:33:00Z"));
        assert!(!said.contains("launched"), "{said}");
        launched
            .as_object_mut()
            .unwrap()
            .remove(boss_jobs::gate_reservation::SUBMISSION);
        launched[boss_jobs::metadata_immutability::KEY] = json!({
            model::INTENT: launched[model::INTENT],
            model::OBSERVATION: launched[model::OBSERVATION],
        });
        assert!(model::native_observed(&launched));
        let said = standing(&launched, at("2026-10-20T21:33:00Z"));
        assert_eq!(
            said,
            "launched: its gate Job was created 2026-10-20T21:00:00Z"
        );
    }
}
