//! `GET /api/yard/status` is polled by live surfaces, so it carries the
//! yard and not the evidence one of its readings was judged from
//! (backlog e150d1aa).
//!
//! Measured 2026-12-01 through `boss-api`: 995,932 bytes in 14.9, 41.2
//! and 18.5 s. The history rows behind `gate_queue_supervision
//! .last_successful` were 1,013,222 characters of it re-serialized; the
//! rest of the payload is 31 KB. What this pins:
//!
//! 1. The default answer keeps the winning record and says which pages
//!    were read and how many rows each held, without the rows.
//! 2. `?supervision_reads=true` carries every row, as it did.
//! 3. The map, which shares the yard's pass, reads no history page.
//! 4. The answer says where its own milliseconds went.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_jobs::cadence::{
    CadenceError, CadenceRepository, CadenceRuleRow, FiringOutcome, InMemoryCadence, LastFiring,
    NewFiring,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

/// The in-memory cadence, counting the history pages asked of it.
struct Counted {
    inner: InMemoryCadence,
    pages: AtomicUsize,
}

#[async_trait::async_trait]
impl CadenceRepository for Counted {
    async fn active_rules(&self) -> Result<Vec<CadenceRuleRow>, CadenceError> {
        self.inner.active_rules().await
    }
    async fn last_firing(&self, rule: &str) -> Result<Option<LastFiring>, CadenceError> {
        self.inner.last_firing(rule).await
    }
    async fn claim_firing(&self, new: &NewFiring) -> Result<bool, CadenceError> {
        self.inner.claim_firing(new).await
    }
    async fn record_outcome(&self, id: &str, outcome: &FiringOutcome) -> Result<(), CadenceError> {
        self.inner.record_outcome(id, outcome).await
    }
    async fn firing_history(
        &self,
        rule: &str,
        key: Option<&str>,
        before: Option<(DateTime<Utc>, String)>,
        limit: usize,
    ) -> Result<Vec<NewFiring>, CadenceError> {
        self.pages.fetch_add(1, Ordering::SeqCst);
        self.inner.firing_history(rule, key, before, limit).await
    }
}

fn now() -> DateTime<Utc> {
    "2026-12-01T22:00:00Z".parse().unwrap()
}

/// Sixty firings of one reconcile rule, two kilobytes each, every one
/// qualified: the shape that filled the live payload.
async fn app() -> (axum::Router, Arc<Counted>) {
    let rule = serde_json::from_value(
        json!({"name":"train-reconcile","verb":"reconcile","basis":"wall","every_minutes":5}),
    )
    .unwrap();
    let cadence = Arc::new(Counted {
        inner: InMemoryCadence::new(vec![rule]),
        pages: AtomicUsize::new(0),
    });
    for i in 0..60_i64 {
        let at = now() - Duration::minutes(i + 1);
        cadence
            .claim_firing(&NewFiring {
                firing_id: format!("firing-{i:02}"),
                rule_name: "train-reconcile".into(),
                verb: "reconcile".into(),
                basis: "wall".into(),
                fired_at: at,
                detail: json!({"rc":0,"text":"x".repeat(2048),"observations":{"gate_queue":{
                    "contract_version":1,"state":"completed","source_build":"b","error":null,
                    "observed_at":at.to_rfc3339(),"report":{"retained":[]}}}}),
            })
            .await
            .unwrap();
    }
    let bus = boss_testing::RecordingEventBus::new();
    let mut state = boss_jobs::http::JobsApiState::minimal(
        Arc::new(boss_jobs::InMemoryJobs::new()),
        bus.clone(),
        boss_core::publisher::DomainPublisher::new(bus, "jobs"),
        Arc::new(boss_policy_client::PermissivePolicyClient),
        Arc::new(boss_clock_client::FixedClockClient::new(
            boss_clock_client::ClockNow {
                now: now(),
                simulated: false,
                epoch_start: None,
                epoch_end: None,
                paused: false,
                restart_in_progress: false,
                warp_factor: None,
            },
        )),
    );
    state.cadence = Some(cadence.clone());
    (boss_jobs::http::router(state), cadence)
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, usize, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header(
                    "x-boss-user",
                    json!({"id":"agent-test","role":"platform-admin","access_tier":"operator"})
                        .to_string(),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, bytes.len(), body)
}

#[tokio::test]
async fn the_default_answer_keeps_the_record_and_counts_the_rows_it_leaves_out() {
    let (app, _) = app().await;
    let (status, size, body) = get(&app, "/api/yard/status").await;
    assert_eq!(status, StatusCode::OK);
    let supervision = &body["gate_queue_supervision"];
    assert_eq!(supervision["state"], "completed", "{supervision}");
    let last = &supervision["last_successful"];
    assert_eq!(last["state"], "observed");
    assert_eq!(last["record"]["firing_id"], "firing-00");
    // The one field the web reads of it.
    assert!(
        last["record"]["detail"]["observations"]["gate_queue"]["observed_at"].is_string(),
        "{last}"
    );
    assert!(
        last.get("reads").is_none(),
        "no rows travel unasked: {size} bytes"
    );
    assert_eq!(
        last["pages"],
        json!([{"rule":"train-reconcile","before":null,"rows":50}]),
        "left out is stated, never an empty page"
    );
    assert!(size < 50_000, "the answer is {size} bytes");
}

#[tokio::test]
async fn the_whole_evidence_is_one_parameter_away() {
    let (app, _) = app().await;
    let (status, size, body) = get(&app, "/api/yard/status?supervision_reads=true").await;
    assert_eq!(status, StatusCode::OK);
    let last = &body["gate_queue_supervision"]["last_successful"];
    assert_eq!(
        last["reads"][0]["rows"].as_array().map(Vec::len),
        Some(50),
        "{size} bytes"
    );
    assert!(last.get("pages").is_none());
    assert!(
        size > 100_000,
        "fifty 2 KB rows travelled: the bound above is this text left out ({size} bytes)"
    );
    // A misspelt value is refused rather than read as the other answer.
    let (status, ..) = get(&app, "/api/yard/status?supervision_reads=yes").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_map_reads_no_history_page() {
    let (app, cadence) = app().await;
    let (status, _, body) = get(&app, "/api/yard/regions?window=24h").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        cadence.pages.load(Ordering::SeqCst),
        0,
        "nothing on the map is judged from a history page"
    );
    get(&app, "/api/yard/status").await;
    assert_eq!(
        cadence.pages.load(Ordering::SeqCst),
        1,
        "control: the status asks, through the counter this test reads"
    );
}

#[tokio::test]
async fn the_answer_says_where_its_milliseconds_went() {
    let (app, _) = app().await;
    let (_, _, body) = get(&app, "/api/yard/status").await;
    let read_ms = body["read_ms"].as_object().expect("read_ms");
    for phase in [
        "trains",
        "cars",
        "dock",
        "cadence",
        "held_runs",
        "held_run_steps",
        "gate_run_lists",
        "gate_run_steps",
        "arrived_and_converges",
        "acceptances",
        "build",
        "supervision",
        "release_decisions",
        "total",
    ] {
        assert!(
            read_ms.get(phase).is_some_and(Value::is_u64),
            "{phase} is not timed: {read_ms:?}"
        );
    }
}
