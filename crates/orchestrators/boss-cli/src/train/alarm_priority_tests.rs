//! The conductor's urgent alarms name the band, and are stored where they
//! always were (backlog 9ca42fe5, design 67f17da0 D4).
//!
//! `critical` is what `urgent` migrated to, so the change of word moves no
//! packet. Each body here is POSTed to the REAL jobs router and the number
//! is read off the packet it stored, not off the word it sent: a body the
//! door refuses, or stores elsewhere, fails.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::job::tests::filing_meets_admission::{serve, wire};
use boss_jobs::JobsRepository;

fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

/// Every body the conductor files at the band `critical`, but the
/// launch-slot alarm, which is built inside its own filing and asserted
/// there (`diagnostic_adapter`).
fn critical_bodies() -> Vec<(&'static str, Value)> {
    let now = at("2026-12-25T20:15:00Z");
    let owner = "agent-claude";
    let hold = crate::gate_hold::standing(&[crate::gate_hold::hold_row(
        "95401d82-aaaa",
        "2026-12-25T18:00:00Z",
        "2026-12-25T19:30:00Z",
    )])
    .unwrap();
    let car = json!({"id": "51ad323d-c65d-44d2-b93d-38c776687eae",
        "metadata": {"branch": "fix/x", "skip_reason": "a conflict in one file"}});
    let red = super::RedTrainAlert {
        title: "Red train abcd1234 — CI failed: CI / web".into(),
        failing: vec!["CI / web".into()],
        refused: false,
        gate_error: None,
        logs: vec![],
        facts: None,
    };
    vec![
        (
            "a gates hold past its bound",
            crate::gate_hold::overdue_alarm_body(&hold, now, owner),
        ),
        (
            "a car left behind",
            super::left_behind_alarm_body(&car, 3, now, owner),
        ),
        (
            "a merge main lost",
            super::merge_lost_item_body(
                "c94d5d39-34ad-4247-83de-eeee3f81534c",
                "http://forge/boss/pulls/687",
                "c85941b423bc",
                "d785c087e868511af8047651bdb1762bbf931beb",
                "2026-12-25T19:20:00Z",
                "2026-12-25T19:21:00Z",
                &["car dec3136a rides again".into()],
                owner,
            ),
        ),
        (
            "a red train",
            super::red_train_alert_body("abcd1234-0000-0000-0000-000000000000", &red, owner),
        ),
        (
            "a boarding that stalled",
            super::stranded::no_departure_alarm_body("no train departed", owner, now),
        ),
        (
            "an overdue convergence",
            super::convergence_overdue_alarm_body(
                "abcdef12-0000-0000-0000-000000000000",
                "5c6ca038",
                50,
                "nothing",
                30,
                owner,
            ),
        ),
        (
            "a red main gate",
            boss_jobs::full_gate_on_main::red_item_body(
                "95401d82-0000-4000-8000-000000000001",
                "aaaaaaaaaaaa",
                &["test".into()],
                None,
                &[],
                &[],
                owner,
            ),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn each_critical_alarm_names_its_band_and_is_stored_at_800() {
    for (what, body) in critical_bodies() {
        assert_eq!(body["priority"], "critical", "{what}");
        let (base, jobs) = serve().await;
        wire(base)
            .call(reqwest::Method::POST, "/api/jobs", Some(body))
            .await
            .unwrap_or_else(|e| panic!("{what} is not filed: {e:#}"));
        let (rows, _) = jobs
            .list_jobs(&boss_jobs::JobFilter::default(), 10, 0)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "{what}");
        assert_eq!(rows[0].priority.number(), 800, "{what}");
    }
}
