//! The agent-run record, exercised THROUGH the port.
//!
//! Backlog 83344e16: "an agent run leaves no record: which model ran,
//! what it cost, how long it took." These tests ask the four questions
//! that packet says nobody could answer, using the four runs measured
//! on 2026-09-10 as the fixture — so the test data is the evidence the
//! packet was filed on, not invented numbers.
//!
//! In-memory adapter, not a mock: the Pg adapter calls the same
//! `price_run`, collapses on the same `run_id`, and orders by the same
//! key, so what passes here is the contract both sides owe.

use boss_core::actor::ActorId;
use boss_core::agent::{AgentCaps, BudgetDecision};
use boss_jobs::agent_runs::{
    AGENT_RUN_RECORDED, AgentRunLog, InMemoryAgentRuns, NewAgentRun, PricingBasis, RateCardRow,
    RunFilter, RunOutcome, TokenUsage, summarize,
};
use boss_testing::assert_explicit_null;
use chrono::{DateTime, Duration, Utc};

fn card() -> Vec<RateCardRow> {
    vec![
        RateCardRow {
            model: "opus-5".into(),
            input_usd_micros_per_mtok: 5_000_000,
            output_usd_micros_per_mtok: 25_000_000,
            note: "Claude Opus 5 — $5.00/$25.00 per MTok".into(),
            blended_input_share_ppm: None,
            cache_read_usd_micros_per_mtok: None,
            cache_write_usd_micros_per_mtok: None,
            cache_write_one_hour: None,
        },
        RateCardRow {
            model: "haiku-4-5".into(),
            input_usd_micros_per_mtok: 1_000_000,
            output_usd_micros_per_mtok: 5_000_000,
            note: "Claude Haiku 4.5 — $1.00/$5.00 per MTok".into(),
            blended_input_share_ppm: None,
            cache_read_usd_micros_per_mtok: None,
            cache_write_usd_micros_per_mtok: None,
            cache_write_one_hour: None,
        },
    ]
}

fn at(s: &str) -> DateTime<Utc> {
    s.parse().expect("fixture timestamp parses")
}

#[tokio::test]
async fn lifetime_report_requires_an_applicable_rate_and_conserves_writes() {
    let mut rates = card();
    rates[0].cache_read_usd_micros_per_mtok = Some(500_000);
    rates[0].cache_write_usd_micros_per_mtok = Some(6_250_000);
    let log = InMemoryAgentRuns::new(rates);
    let actor = ActorId::agent("claude", "opus-5");
    let mut run = with_tokens(
        "feat/lifetime",
        TokenUsage::Metered {
            input: 40,
            cache_write: 30_000,
            cache_read: 1_470_000,
            output: 9_000,
        },
        0,
        1,
    );
    run.model = Some("opus-5".into());

    run.detail = serde_json::json!({"cache_write_lifetimes": {
        "five_minute_tokens": 20_000, "one_hour_tokens": 10_001,
    }});
    assert!(log.record_run(&run, &actor).await.is_err());
    assert!(log.recorded_events().await.is_empty());

    run.detail["cache_write_lifetimes"]["one_hour_tokens"] = 10_000.into();
    let recorded = log.record_run(&run, &actor).await.unwrap();
    assert_eq!(recorded.run.usd_micros, None);
    let event = log.recorded_events().await.pop().unwrap();
    assert_eq!(event.payload["detail"], recorded.run.run.detail);
    assert_explicit_null!(event.payload, "usd_micros");

    run.run_id = "lifetimes-unknown".into();
    run.detail["cache_write_lifetimes"] = serde_json::Value::Null;
    assert_eq!(
        log.record_run(&run, &actor).await.unwrap().run.usd_micros,
        None
    );

    run.run_id = "lifetimes-only-five-minute".into();
    run.detail["cache_write_lifetimes"] = serde_json::json!({
        "five_minute_tokens": 30_000, "one_hour_tokens": 0,
    });
    assert_eq!(
        log.record_run(&run, &actor).await.unwrap().run.usd_micros,
        Some(1_147_700)
    );

    run.run_id = "lifetimes-would-overflow".into();
    run.detail["cache_write_lifetimes"] = serde_json::json!({
        "five_minute_tokens": u64::MAX, "one_hour_tokens": 30_001,
    });
    assert!(log.record_run(&run, &actor).await.is_err());

    run.run_id = "lifetimes-unrepresentable-price".into();
    run.tokens = TokenUsage::Metered {
        input: 0,
        cache_write: 0,
        cache_read: 0,
        output: i64::MAX as u64 / 2,
    };
    run.detail["cache_write_lifetimes"] = serde_json::json!({
        "five_minute_tokens": 0, "one_hour_tokens": 0,
    });
    assert_eq!(
        log.record_run(&run, &actor).await.unwrap().run.usd_micros,
        None
    );
}

/// A run from a reporter that HAS the split, 9:1 input:output. No
/// coding agent on this pod is such a reporter — the split here is the
/// fixture's, not a claim about the real call mix — but a reporter that
/// measures both halves is the shape the rate card can price, so the
/// pricing tests need it. For what tonight's agents could actually
/// report, see [`measured_total_only`].
fn measured(branch: &str, total_tokens: u64, tool_calls: u32, minutes: i64) -> NewAgentRun {
    with_tokens(
        branch,
        TokenUsage::Split {
            input: total_tokens * 9 / 10,
            output: total_tokens / 10,
        },
        tool_calls,
        minutes,
    )
}

/// A run as tonight's coding agents actually reported it: ONE token
/// number, a tool-call count and a duration. This is the shape that
/// could not be filed at all until `total_tokens` existed — the schema
/// demanded a split the reporter does not have, so the only ways
/// forward were to invent one or to record nothing.
fn measured_total_only(
    branch: &str,
    total_tokens: u64,
    tool_calls: u32,
    minutes: i64,
) -> NewAgentRun {
    with_tokens(
        branch,
        TokenUsage::TotalOnly {
            total: total_tokens,
        },
        tool_calls,
        minutes,
    )
}

fn with_tokens(branch: &str, tokens: TokenUsage, tool_calls: u32, minutes: i64) -> NewAgentRun {
    let started = at("2026-09-10T01:00:00Z");
    NewAgentRun {
        run_id: format!("run-{branch}"),
        actor_id: ActorId::agent("claude", "opus-5"),
        started_at: started,
        finished_at: started + Duration::minutes(minutes),
        outcome: RunOutcome::Success,
        error: None,
        // Not stated: these fixtures are the 2026-09-10 rows, written
        // when the model rode inside the colon-form actor id. The
        // record resolves it from there (see the tests at the bottom
        // for the registered-agent shape that names it outright).
        model: None,
        tokens,
        tool_calls,
        job_id: None,
        branch: Some(branch.to_string()),
        detail: serde_json::json!({"host": "dev-pod"}),
    }
}

fn the_four() -> Vec<NewAgentRun> {
    vec![
        measured(
            "fix/the-mirrors-own-merge-is-not-foreign-work",
            142_982,
            52,
            10,
        ),
        measured("fix/a-parked-car-triages-its-item", 218_218, 91, 14),
        measured("fix/ci-images-are-pruned-by-age", 204_346, 68, 15),
        measured("feat/a-verb-answers-which-rules-are-live", 196_036, 98, 18),
    ]
}

fn filer() -> ActorId {
    ActorId::agent("claude", "opus-5[1m]")
}

#[tokio::test]
async fn recording_a_run_answers_model_cost_and_duration() {
    let log = InMemoryAgentRuns::new(card());
    let out = log
        .record_run(&measured("feat/x", 142_982, 52, 10), &filer())
        .await
        .expect("a well-formed run records");

    assert!(out.recorded);
    // The three things the packet says nothing recorded.
    assert_eq!(out.run.model(), Some("opus-5"), "which model ran");
    assert_eq!(out.run.duration_secs(), 600, "how long it took");
    assert!(out.run.usd_micros.is_some(), "what it cost");
    assert_eq!(out.run.priced_by.as_deref(), Some("opus-5"));
    // 128,683 input * $5 + 14,298 output * $25 per MTok.
    assert_eq!(out.run.usd_micros, Some(1_000_865));
    // And the two the packet also names.
    assert_eq!(out.run.run.tool_calls, 52);
    assert_eq!(
        out.run.run.branch.as_deref(),
        Some("feat/x"),
        "which car it produced"
    );
}

#[tokio::test]
async fn recording_a_run_puts_a_fact_on_the_log() {
    let log = InMemoryAgentRuns::new(card());
    log.record_run(&measured("feat/x", 1_000, 1, 1), &ActorId::human("emp-032"))
        .await
        .expect("records");

    let events = log.recorded_events().await;
    assert_eq!(events.len(), 1, "the log is the system of record");
    assert_eq!(events[0].kind, AGENT_RUN_RECORDED);
    // The filer rides as `_actor`; the run's own CPU is `actor_id`.
    assert_eq!(events[0].payload["_actor"], "emp-032");
    assert_eq!(events[0].payload["actor_id"], "claude:opus-5");
    // The payload carries the whole run, which is what the rebuilder
    // reconstructs the row from.
    assert_eq!(events[0].payload["tool_calls"], 1);
    assert_eq!(events[0].payload["usd_micros"], 7_000);
}

#[tokio::test]
async fn a_retried_report_records_the_run_once() {
    let log = InMemoryAgentRuns::new(card());
    let run = measured("feat/x", 1_000, 1, 1);

    let first = log.record_run(&run, &filer()).await.expect("records");
    let second = log.record_run(&run, &filer()).await.expect("collapses");

    assert!(first.recorded);
    assert!(!second.recorded, "the same run_id must not record twice");
    assert_eq!(second.run, first.run, "the retry sees the held record");
    assert_eq!(
        log.recorded_events().await.len(),
        1,
        "and puts no second event on the log"
    );
}

#[tokio::test]
async fn what_did_this_car_cost_to_build() {
    let log = InMemoryAgentRuns::new(card());
    for run in the_four() {
        log.record_run(&run, &filer()).await.expect("records");
    }

    let runs = log
        .list_runs(&RunFilter {
            branch: Some("fix/ci-images-are-pruned-by-age".into()),
            ..Default::default()
        })
        .await
        .expect("lists");
    assert_eq!(runs.len(), 1);

    let summary = summarize(&runs);
    assert_eq!(summary.runs, 1);
    assert_eq!(summary.tool_calls, 68);
    assert_eq!(summary.wall_secs, 900);
    assert_eq!(summary.unpriced_runs, 0);
    // 183,911 input * $5 + 20,434 output * $25 per MTok = $1.4304…
    assert_eq!(summary.usd_micros, Some(1_430_405));
    assert_eq!(summary.by_model.len(), 1);
    assert_eq!(summary.by_model[0].key, "opus-5");
}

#[tokio::test]
async fn what_did_the_whole_session_cost() {
    let log = InMemoryAgentRuns::new(card());
    for run in the_four() {
        log.record_run(&run, &filer()).await.expect("records");
    }

    let all = log.list_runs(&RunFilter::default()).await.expect("lists");
    let summary = summarize(&all);

    assert_eq!(summary.runs, 4);
    // The packet's headline number, now answerable: ~761,000 tokens.
    assert_eq!(summary.total_tokens, Some(761_578));
    assert_eq!(summary.input_tokens, Some(685_422), "every run had a split");
    assert_eq!(summary.tool_calls, 52 + 91 + 68 + 98);
    assert_eq!(summary.wall_secs, (10 + 14 + 15 + 18) * 60);
    assert!(
        summary.usd_micros.expect("all four priced") > 0,
        "a cost-per-car figure exists at all"
    );
    assert_eq!(summary.by_branch.len(), 4, "one bucket per car");
}

#[tokio::test]
async fn an_unpriced_run_is_recorded_and_the_total_refuses_to_understate() {
    let log = InMemoryAgentRuns::new(card());
    let mut unknown = measured("feat/unknown-model", 1_000, 1, 1);
    unknown.actor_id = ActorId::agent("claude", "some-future-model");

    let out = log.record_run(&unknown, &filer()).await.expect("records");
    assert!(out.recorded, "an unpriced run is still a fact");
    assert_eq!(out.run.usd_micros, None, "unpriced, not free");
    assert_eq!(
        out.run.run.tokens.input(),
        Some(900),
        "tokens are kept regardless"
    );

    log.record_run(&measured("feat/x", 1_000, 1, 1), &filer())
        .await
        .expect("records");

    let summary = summarize(&log.list_runs(&RunFilter::default()).await.expect("lists"));
    assert_eq!(summary.runs, 2);
    assert_eq!(summary.unpriced_runs, 1);
    assert_eq!(
        summary.usd_micros, None,
        "a total that skipped the unpriced run would look complete and be wrong"
    );
}

#[tokio::test]
async fn a_run_whose_actor_is_not_an_agent_is_refused() {
    let log = InMemoryAgentRuns::new(card());
    let mut run = measured("feat/x", 1_000, 1, 1);
    run.actor_id = ActorId::automation("train-conductor");

    let err = log
        .record_run(&run, &filer())
        .await
        .expect_err("an agent run must name an agent CPU")
        .to_string();
    assert!(
        err.contains("<mode>:<model>"),
        "the refusal names its fix: {err}"
    );
    assert!(
        log.recorded_events().await.is_empty(),
        "and records nothing"
    );
}

#[tokio::test]
async fn runs_list_newest_finish_first_with_a_total_order() {
    let log = InMemoryAgentRuns::new(card());
    for run in the_four() {
        log.record_run(&run, &filer()).await.expect("records");
    }

    let runs = log.list_runs(&RunFilter::default()).await.expect("lists");
    let minutes: Vec<i64> = runs.iter().map(|r| r.duration_secs() / 60).collect();
    assert_eq!(minutes, vec![18, 15, 14, 10]);

    // A limit is a window, and the window starts at the newest.
    let top = log
        .list_runs(&RunFilter {
            limit: Some(2),
            ..Default::default()
        })
        .await
        .expect("lists");
    assert_eq!(top.len(), 2);
    assert_eq!(top[0].duration_secs() / 60, 18);
}

#[tokio::test]
async fn runs_filter_by_actor_and_by_finish_time() {
    let log = InMemoryAgentRuns::new(card());
    let mut cheap = measured("feat/cheap", 1_000, 1, 1);
    cheap.actor_id = ActorId::agent("claude", "haiku-4-5");
    log.record_run(&cheap, &filer()).await.expect("records");
    log.record_run(&measured("feat/x", 1_000, 1, 30), &filer())
        .await
        .expect("records");

    let haiku = log
        .list_runs(&RunFilter {
            actor_id: Some("claude:haiku-4-5".into()),
            ..Default::default()
        })
        .await
        .expect("lists");
    assert_eq!(haiku.len(), 1);
    assert_eq!(haiku[0].model(), Some("haiku-4-5"));

    // The window a budget question asks over: runs finishing after T.
    let recent = log
        .list_runs(&RunFilter {
            since: Some(at("2026-09-10T01:05:00Z")),
            ..Default::default()
        })
        .await
        .expect("lists");
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].run.branch.as_deref(), Some("feat/x"));
}

#[tokio::test]
async fn a_packet_can_be_asked_what_its_agents_spent() {
    let log = InMemoryAgentRuns::new(card());
    let packet = uuid::Uuid::new_v4();
    let mut on_packet = measured("feat/x", 10_000, 5, 3);
    on_packet.job_id = Some(packet);
    log.record_run(&on_packet, &filer()).await.expect("records");
    log.record_run(&measured("feat/y", 10_000, 5, 3), &filer())
        .await
        .expect("records");

    let runs = log
        .list_runs(&RunFilter {
            job_id: Some(packet),
            ..Default::default()
        })
        .await
        .expect("lists");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run.job_id, Some(packet));
}

#[tokio::test]
async fn the_rate_card_is_readable_so_a_price_can_be_checked() {
    let log = InMemoryAgentRuns::new(card());
    let rows = log.rate_card().await.expect("reads");
    assert_eq!(
        rows.iter().map(|r| r.model.as_str()).collect::<Vec<_>>(),
        vec!["haiku-4-5", "opus-5"],
        "model-ordered"
    );
    assert!(
        rows.iter().all(|r| !r.note.is_empty()),
        "every price says where it came from"
    );
}

// --------------------------------------------------------------------
// Tonight's real reporters. Three of the fifteen coding-agent runs from
// 2026-09-10, with their measured figures — the whole set is filed by
// infra/agent-runs/record-runs.sh, which reads the night's observations
// from a data file rather than from a fixture.
// --------------------------------------------------------------------

#[tokio::test]
async fn a_run_that_only_knows_its_total_is_still_a_record() {
    let log = InMemoryAgentRuns::new(card());
    let out = log
        .record_run(
            // mirror-drift classifier: 142,982 tokens, 52 tool calls,
            // 631s. The figures are the harness's; there is no split.
            &measured_total_only(
                "fix/the-mirrors-own-merge-is-not-foreign-work",
                142_982,
                52,
                10,
            ),
            &filer(),
        )
        .await
        .expect("a total-only run is a well-formed run");

    assert!(out.recorded, "the run is on the record");
    assert_eq!(out.run.run.tokens.total(), Some(142_982), "what it spent");
    assert_eq!(out.run.run.tokens.input(), None, "no split was measured");
    assert_eq!(out.run.model(), Some("opus-5"), "which model ran");
    assert_eq!(out.run.duration_secs(), 600, "how long it took");
    assert_eq!(out.run.run.tool_calls, 52);
    assert_eq!(
        out.run.run.branch.as_deref(),
        Some("fix/the-mirrors-own-merge-is-not-foreign-work"),
        "which car it produced"
    );
    // And the one thing it cannot say, said as unknown rather than as
    // free. `opus-5` declares no blend on this card, so a bare total is
    // unpriced — undeclared is unpriced, never assumed (91a9bfe7).
    assert_eq!(
        out.run.usd_micros, None,
        "no declared ratio, so a total has no price"
    );
    assert_eq!(out.run.pricing_basis(), None, "no figure, no basis");
    assert_eq!(out.run.priced_by, None);

    // The fact still reached the log in full.
    let events = log.recorded_events().await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["total_tokens"], 142_982);
    // EXPLICIT nulls, not absent keys — a rebuild reads this payload back
    // and "not measured" must not arrive as "the payload forgot to say".
    // `payload[key].is_null()` is true for both (backlog 2e4c200f).
    assert_explicit_null!(events[0].payload, "input_tokens");
    assert_explicit_null!(events[0].payload, "usd_micros");
}

#[tokio::test]
async fn a_nights_worth_of_total_only_runs_rolls_up_without_inventing_a_cost() {
    let log = InMemoryAgentRuns::new(card());
    for run in [
        measured_total_only(
            "fix/the-mirrors-own-merge-is-not-foreign-work",
            142_982,
            52,
            10,
        ),
        measured_total_only("fix/a-parked-car-triages-its-item", 218_218, 91, 14),
        measured_total_only("feat/an-agent-run-leaves-a-record", 272_085, 85, 18),
    ] {
        log.record_run(&run, &filer()).await.expect("records");
    }

    let summary = summarize(&log.list_runs(&RunFilter::default()).await.expect("lists"));

    assert_eq!(summary.runs, 3);
    assert_eq!(
        summary.total_tokens,
        Some(633_285),
        "the tokens are all recorded"
    );
    assert_eq!(summary.tool_calls, 52 + 91 + 85);
    assert_eq!(summary.wall_secs, (10 + 14 + 18) * 60);
    assert_eq!(
        summary.usd_micros, None,
        "a set of total-only runs on a model that declares no blend must not answer with a \
         confident number"
    );
    assert_eq!(
        summary.pricing_basis, None,
        "no figure, nothing to describe"
    );
    assert_eq!(summary.unpriced_runs, 3);
    assert_eq!(
        summary.total_only_runs, 3,
        "and must say WHY: no split was reported, so nothing could price it"
    );
    assert_eq!(
        (summary.input_tokens, summary.output_tokens),
        (None, None),
        "summing a split nobody measured would read as complete and be wrong"
    );
    assert_eq!(summary.by_branch.len(), 3, "one bucket per car");
    assert!(
        summary
            .by_branch
            .iter()
            .all(|g| g.usd_micros.is_none() && g.total_tokens > Some(0)),
        "each car reports its tokens and declines to report a price"
    );
}

#[tokio::test]
async fn a_mixed_night_keeps_every_token_and_refuses_a_partial_bill() {
    // One reporter with a split, one without. The tokens add up; the
    // money does not pretend to.
    let log = InMemoryAgentRuns::new(card());
    log.record_run(&measured("feat/split-reporter", 1_000_000, 10, 5), &filer())
        .await
        .expect("records");
    log.record_run(
        &measured_total_only("feat/total-reporter", 142_982, 52, 10),
        &filer(),
    )
    .await
    .expect("records");

    let summary = summarize(&log.list_runs(&RunFilter::default()).await.expect("lists"));
    assert_eq!(summary.runs, 2);
    assert_eq!(summary.total_tokens, Some(1_142_982));
    assert_eq!(summary.usd_micros, None);
    assert_eq!(summary.unpriced_runs, 1);
    assert_eq!(summary.total_only_runs, 1);

    // The priced car still answers on its own, which is the point of
    // asking per-branch rather than only in aggregate.
    let one = summarize(
        &log.list_runs(&RunFilter {
            branch: Some("feat/split-reporter".into()),
            ..Default::default()
        })
        .await
        .expect("lists"),
    );
    assert_eq!(one.usd_micros, Some(7_000_000));
    assert_eq!(one.total_only_runs, 0);
}

// --------------------------------------------------------------------
// THE MODEL IS A FACT ABOUT THE RUN (design 6fda05ae, resolution
// model-on-run, decided 2026-09-15). A registered agent — one `agents`
// row, id `agent-claude` — runs different models over time, and cost is
// priced per run, so the run names its model in a column of its own.
// The agent row carries the DEFAULT for a run that does not say.
// --------------------------------------------------------------------

/// The registry's one live row, as the migration seeds it.
fn log_with_the_registry() -> InMemoryAgentRuns {
    InMemoryAgentRuns::new(card()).with_registered_agent("agent-claude", "opus-5")
}

fn registered_run(model: Option<&str>) -> NewAgentRun {
    NewAgentRun {
        actor_id: ActorId::RegisteredAgent("agent-claude".into()),
        model: model.map(str::to_string),
        ..measured("feat/registered", 1_000, 1, 1)
    }
}

#[tokio::test]
async fn a_registered_agents_run_names_the_model_it_ran_on() {
    let log = log_with_the_registry();
    let out = log
        .record_run(&registered_run(Some("haiku-4-5")), &filer())
        .await
        .expect("a run that names its model records");
    assert_eq!(
        out.run.model(),
        Some("haiku-4-5"),
        "the run's word, not the agent's default"
    );
    assert_eq!(
        out.run.priced_by.as_deref(),
        Some("haiku-4-5"),
        "priced against the run's model"
    );
    // 900 input * $1 + 100 output * $5 per MTok.
    assert_eq!(out.run.usd_micros, Some(1_400));
    // The record carries the column, so a reader never parses an actor.
    let events = log.recorded_events().await;
    assert_eq!(events[0].payload["model"], "haiku-4-5");
    assert_eq!(events[0].payload["actor_id"], "agent-claude");
}

#[tokio::test]
async fn a_registered_agents_run_that_does_not_say_takes_the_agents_default() {
    let log = log_with_the_registry();
    let out = log
        .record_run(&registered_run(None), &filer())
        .await
        .expect("the registry supplies the default");
    assert_eq!(out.run.model(), Some("opus-5"));
    assert_eq!(out.run.priced_by.as_deref(), Some("opus-5"));
    // Resolved ONCE, at record time, and written down: the event says
    // the model outright rather than leaving a rebuild to re-ask a
    // registry whose default may since have changed.
    let events = log.recorded_events().await;
    assert_eq!(events[0].payload["model"], "opus-5");
}

#[tokio::test]
async fn an_unregistered_agent_with_no_model_is_refused_and_named_both_fixes() {
    let log = InMemoryAgentRuns::new(card());
    let err = log
        .record_run(
            &NewAgentRun {
                actor_id: ActorId::RegisteredAgent("agent-nobody".into()),
                ..registered_run(None)
            },
            &filer(),
        )
        .await
        .expect_err("no model on the run and no row to default from is not a record");
    let msg = err.to_string();
    assert!(msg.contains("agent-nobody"), "{msg}");
    assert!(msg.contains("model"), "{msg}");
    assert!(
        msg.contains("agents"),
        "names the registry as the other fix: {msg}"
    );
}

#[tokio::test]
async fn a_legacy_colon_form_run_still_resolves_its_model_from_the_actor_id() {
    // Every row written before the column existed spelled the model
    // inside `claude:opus-5`; the record keeps reading that form so
    // those reporters (infra/record-agent-runs.sh) are not refused.
    let log = InMemoryAgentRuns::new(card());
    let out = log
        .record_run(&measured("feat/legacy", 1_000, 1, 1), &filer())
        .await
        .expect("records");
    assert_eq!(out.run.model(), Some("opus-5"));
    // And the resolved model is written down, so the row and the event
    // carry it as a column even for the legacy shape.
    assert_eq!(log.recorded_events().await[0].payload["model"], "opus-5");
}

#[tokio::test]
async fn the_summary_groups_a_registered_run_and_a_legacy_run_under_one_model() {
    let log = log_with_the_registry();
    log.record_run(&registered_run(None), &filer())
        .await
        .expect("records");
    log.record_run(&measured("feat/legacy", 1_000, 1, 1), &filer())
        .await
        .expect("records");
    let runs = log.list_runs(&RunFilter::default()).await.expect("lists");
    let s = summarize(&runs);
    assert_eq!(s.runs, 2);
    assert_eq!(
        s.by_model
            .iter()
            .map(|g| (g.key.as_str(), g.runs))
            .collect::<Vec<_>>(),
        vec![("opus-5", 2)],
        "one model, two spellings of the actor — one bucket"
    );
}

// --------------------------------------------------------------------
// A RUN IS ALLOWED OR DENIED AGAINST A BUDGET (backlog 7dd9f28c). The
// caps live on the agent's registry row; the record consults them
// BEFORE it writes, measures the actor's priced spend in the hour
// before the run STARTED (the admission instant, not the report's
// arrival), and writes the decision down — on the run when allowed,
// as its own event when refused — so a refusal is as visible as spend.
// --------------------------------------------------------------------

/// `agent-claude` with a $0.02/hour cap. Every `measured` fixture run is 1,000 tokens at opus-5 =
/// 7,000 micro-USD, so the cap admits two and refuses the third.
fn budgeted_log() -> InMemoryAgentRuns {
    InMemoryAgentRuns::new(card()).with_budgeted_agent(
        "agent-claude",
        "opus-5",
        AgentCaps {
            hourly_budget_usd_micros: Some(20_000),
        },
    )
}

/// A one-minute registered run starting at the given clock time on
/// 2026-09-10.
fn registered_at(run_id: &str, hh: u32, mm: u32) -> NewAgentRun {
    let started = at(&format!("2026-09-10T{hh:02}:{mm:02}:00Z"));
    NewAgentRun {
        run_id: run_id.into(),
        started_at: started,
        finished_at: started + Duration::minutes(1),
        ..registered_run(None)
    }
}

#[tokio::test]
async fn an_admitted_run_carries_what_was_left_at_admission() {
    let log = budgeted_log();
    let first = log
        .record_run(&registered_at("run-1", 1, 0), &filer())
        .await
        .expect("nothing spent yet: admitted");
    assert_eq!(
        first.run.budget,
        Some(BudgetDecision::Allow {
            remaining_usd_micros: Some(20_000)
        }),
        "no prior spend: the whole cap remains"
    );
    let second = log
        .record_run(&registered_at("run-2", 1, 30), &filer())
        .await
        .expect("7,000 of 20,000 spent: admitted");
    assert_eq!(
        second.run.budget,
        Some(BudgetDecision::Allow {
            remaining_usd_micros: Some(13_000)
        })
    );
    // The decision rides the event, so a rebuild replays it rather
    // than re-measuring against a registry whose cap may have moved.
    let events = log.recorded_events().await;
    assert_eq!(events[1].kind, AGENT_RUN_RECORDED);
    assert_eq!(events[1].payload["budget"]["kind"], "allow");
    assert_eq!(events[1].payload["budget"]["remaining_usd_micros"], 13_000);
}

/// Backlog e6b2066f: a run past the cap is RECORDED, and its row says
/// it was over — a reading, not a refusal. Until then it left no row,
/// only an `agents.run.denied` event, and once runs are priced from
/// what they consumed (about five times the old figure) that would have
/// dropped real spend from the record. David 2026-09-23: budgets give
/// protocols a cost signal; they do not limit building.
#[tokio::test]
async fn a_run_past_the_cap_is_recorded_with_a_deny_reading() {
    let log = budgeted_log();
    for (id, mm) in [("run-1", 0), ("run-2", 10), ("run-3", 20)] {
        log.record_run(&registered_at(id, 1, mm), &filer())
            .await
            .expect("under the cap");
    }
    // 21,000 spent in the hour before 01:30 against a 20,000 cap.
    let out = log
        .record_run(&registered_at("run-4", 1, 30), &filer())
        .await
        .expect("over the cap is still a record");
    assert!(out.recorded);
    let Some(BudgetDecision::Deny { reason }) = &out.run.budget else {
        panic!("the row carries the over-cap reading: {:?}", out.run.budget);
    };
    assert!(reason.contains("21000 of 20000"), "{reason}");
    assert_eq!(out.run.usd_micros, Some(7_000), "and its cost is on it");

    let runs = log.list_runs(&RunFilter::default()).await.expect("lists");
    assert_eq!(runs.len(), 4, "the over-cap run is a row like any other");
    let events = log.recorded_events().await;
    assert!(
        events.iter().all(|e| e.kind == AGENT_RUN_RECORDED),
        "nothing is refused, so nothing but records reach the log"
    );
    assert_eq!(events[3].payload["budget"]["kind"], "deny");
}

#[tokio::test]
async fn the_window_rolls_off_the_runs_start_not_the_reports_arrival() {
    let log = budgeted_log();
    for (id, mm) in [("run-1", 0), ("run-2", 10), ("run-3", 20)] {
        log.record_run(&registered_at(id, 1, mm), &filer())
            .await
            .expect("under the cap");
    }
    // Started at 02:05: run-1 (finished 01:01) is out of the hour, so
    // 14,000 is spent and the run is admitted with 6,000 left.
    let out = log
        .record_run(&registered_at("run-late", 2, 5), &filer())
        .await
        .expect("the hour has rolled");
    assert_eq!(
        out.run.budget,
        Some(BudgetDecision::Allow {
            remaining_usd_micros: Some(6_000)
        })
    );
}

#[tokio::test]
async fn an_unbudgeted_agent_is_admitted_with_nothing_to_count_down() {
    // NULL caps on the row — the registry's one live row today — are
    // "no cap declared", never a refusal: a missing number must not
    // stop the stack.
    let log = log_with_the_registry();
    let out = log
        .record_run(&registered_run(None), &filer())
        .await
        .expect("unbudgeted is admitted");
    assert_eq!(
        out.run.budget,
        Some(BudgetDecision::Allow {
            remaining_usd_micros: None
        })
    );
    let events = log.recorded_events().await;
    assert_eq!(events[0].payload["budget"]["kind"], "allow");
    assert_explicit_null!(
        events[0].payload["budget"],
        "remaining_usd_micros",
        "no cap, so no remainder — said out loud"
    );
}

#[tokio::test]
async fn a_legacy_colon_form_actor_has_no_row_and_is_unbudgeted() {
    let log = budgeted_log();
    let out = log
        .record_run(&measured("feat/legacy", 1_000, 1, 1), &filer())
        .await
        .expect("no row, no cap");
    assert_eq!(
        out.run.budget,
        Some(BudgetDecision::Allow {
            remaining_usd_micros: None
        })
    );
}

/// THE RECORDER JUDGES NO RUN CAP (backlog 3e927996). It read a run
/// that started while another was in flight as over the row's
/// `max_concurrent_runs`; that cap is retired — a robot's runs are
/// bounded by its `robots:<model>` pool alone — so the overlap reads as
/// allowed.
#[tokio::test]
async fn a_run_that_started_while_another_was_in_flight_is_not_read_as_over() {
    let log = InMemoryAgentRuns::new(card()).with_budgeted_agent(
        "agent-claude",
        "opus-5",
        AgentCaps {
            hourly_budget_usd_micros: None,
        },
    );
    // run-long: 01:00 -> 01:10.
    let long = NewAgentRun {
        finished_at: at("2026-09-10T01:10:00Z"),
        ..registered_at("run-long", 1, 0)
    };
    log.record_run(&long, &filer()).await.expect("first in");
    // run-mid started at 01:05, while run-long was in flight.
    let mid = log
        .record_run(&registered_at("run-mid", 1, 5), &filer())
        .await
        .expect("a finished run is recorded whatever it read");
    assert!(
        matches!(mid.run.budget, Some(BudgetDecision::Allow { .. })),
        "{:?}",
        mid.run.budget
    );
}

/// The gap design 91a9bfe7 closed, exercised through the port: the
/// shape every coding agent on this pod actually reports — one number —
/// recorded, PRICED at the model's declared blend, and saying through
/// the roll-up that the figure is blended and not measured. Without
/// that last part this is an estimate wearing a measurement's clothes,
/// which is the condition David attached to the whole change.
#[tokio::test]
async fn a_total_only_run_on_a_model_that_declares_a_blend_is_priced_and_says_so() {
    let log = InMemoryAgentRuns::new(vec![RateCardRow {
        model: "opus-5[1m]".into(),
        input_usd_micros_per_mtok: 5_000_000,
        output_usd_micros_per_mtok: 25_000_000,
        note: "Claude Opus 5, 1M context".into(),
        // 87.5% input, as the migration seeds it from nine measured
        // splits: a $7.50/MTok blend.
        blended_input_share_ppm: Some(875_000),
        cache_read_usd_micros_per_mtok: None,
        cache_write_usd_micros_per_mtok: None,
        cache_write_one_hour: None,
    }]);

    let mut run = measured_total_only(
        "feat/a-total-is-priced-at-a-declared-blend",
        200_000,
        40,
        12,
    );
    run.actor_id = ActorId::agent("claude", "opus-5[1m]");
    let out = log.record_run(&run, &filer()).await.expect("records");

    assert_eq!(
        out.run.usd_micros,
        Some(1_500_000),
        "200k tokens at $7.50/MTok"
    );
    assert_eq!(out.run.priced_by.as_deref(), Some("opus-5[1m]"));
    assert_eq!(out.run.pricing_basis(), Some(PricingBasis::Blended));

    let summary = summarize(&log.list_runs(&RunFilter::default()).await.expect("lists"));
    assert_eq!(summary.usd_micros, Some(1_500_000));
    assert_eq!(
        summary.pricing_basis,
        Some(PricingBasis::Blended),
        "the roll-up must carry the basis, or the figure reads as measured"
    );
    assert_eq!(summary.blended_runs, 1);
    assert_eq!(summary.unpriced_runs, 0, "the run is priced now");
    // The price reached the log too, so a rebuild replays it — and the
    // basis with it, being derived from the same two facts.
    let events = log.recorded_events().await;
    assert_eq!(events[0].payload["usd_micros"], 1_500_000);
}

// -- a row that holds no count, and the report that prices it -----------
//
// Backlog b5a3a174, measured 2026-10-08: 21 of the day's 56 rows were
// written before their run's report — 19 holding no count at all and 2
// a metered zero at $0 — and every one then REFUSED the report that
// carried the run's real usage, because the row was insert-once
// whatever it held. A row that holds no count prices nothing; it is a
// placeholder, and the first record that carries a count takes its
// place, once, saying what it replaced.

fn unreported(branch: &str) -> NewAgentRun {
    with_tokens(branch, TokenUsage::Unreported, 0, 1)
}

/// TODAY'S FAILING ORDER, at the door: the row first, the report after.
#[tokio::test]
async fn a_report_carrying_a_count_replaces_a_row_that_held_none_exactly_once() {
    let log = InMemoryAgentRuns::new(card());
    let first = log
        .record_run(&unreported("fix/x"), &filer())
        .await
        .expect("a run with no count is still a record");
    assert!(first.recorded && !first.replaced);
    assert_eq!(first.run.usd_micros, None, "no count, no price — not $0");

    let report = measured("fix/x", 142_982, 52, 10);
    let second = log.record_run(&report, &filer()).await.expect("records");
    assert!(second.recorded, "the report did its job");
    assert!(second.replaced, "and says it took a placeholder's place");
    assert_eq!(second.run.run.tokens, report.tokens);
    assert_eq!(second.run.usd_micros, Some(1_000_865));
    assert_eq!(second.run.run.tool_calls, 52);
    // THE REPLACEMENT IS ON THE RECORD: the row names what it replaced,
    // and the caller's own detail is kept beside it.
    let was = &second.run.run.detail["replaced"];
    assert_eq!(was["recorded_at"], serde_json::json!(first.run.recorded_at));
    assert_explicit_null!(was, "total_tokens", "the row it replaced held no count");
    assert_explicit_null!(was, "usd_micros", "and no price");
    assert_eq!(second.run.run.detail["host"], "dev-pod");

    // ONCE: the row holds a count now, and nothing replaces a count.
    let third = log
        .record_run(&measured("fix/x", 999_999, 1, 10), &filer())
        .await
        .expect("a second report collapses");
    assert!(!third.recorded && !third.replaced);
    assert_eq!(third.run, second.run, "the held row is unchanged");

    let held = log.list_runs(&RunFilter::default()).await.expect("lists");
    assert_eq!(held.len(), 1, "one run, one row");
    assert_eq!(held[0], second.run);

    // Two facts on the log, in order: the placeholder, then the record
    // that replaced it — a rebuild replays both and ends where this did.
    let events = log.recorded_events().await;
    assert_eq!(
        events.len(),
        2,
        "the collapsed third report recorded nothing"
    );
    assert!(events.iter().all(|e| e.kind == AGENT_RUN_RECORDED));
    assert!(events[0].payload["detail"].get("replaced").is_none());
    assert_eq!(
        events[1].payload["detail"]["replaced"]["recorded_at"],
        serde_json::json!(first.run.recorded_at)
    );
    assert_eq!(events[1].payload["usd_micros"], 1_000_865);
}

/// A metered zero is a placeholder too: two of the day's rows read
/// 0 tokens at $0 because the meter ran before the run's first turn.
#[tokio::test]
async fn a_row_holding_a_zero_count_is_replaced_by_the_first_real_count() {
    let log = InMemoryAgentRuns::new(card());
    let zero = with_tokens(
        "fix/z",
        TokenUsage::Split {
            input: 0,
            output: 0,
        },
        0,
        1,
    );
    let first = log.record_run(&zero, &filer()).await.expect("records");
    assert_eq!(first.run.usd_micros, Some(0), "the $0 this item is about");
    let second = log
        .record_run(&measured("fix/z", 142_982, 52, 10), &filer())
        .await
        .expect("records");
    assert!(second.replaced);
    assert_eq!(second.run.usd_micros, Some(1_000_865));
    assert_eq!(second.run.run.detail["replaced"]["total_tokens"], 0);
    assert_eq!(second.run.run.detail["replaced"]["usd_micros"], 0);
}

/// Only a count replaces, and only a row without one is replaced.
#[tokio::test]
async fn nothing_but_a_count_replaces_and_nothing_replaces_a_count() {
    let log = InMemoryAgentRuns::new(card());
    log.record_run(&unreported("fix/a"), &filer())
        .await
        .expect("records");
    // A second report that also carries no count is a retry.
    let again = log
        .record_run(&unreported("fix/a"), &filer())
        .await
        .expect("collapses");
    assert!(!again.recorded && !again.replaced);
    // A zero does not replace a placeholder either: it prices nothing.
    let zero = with_tokens("fix/a", TokenUsage::TotalOnly { total: 0 }, 0, 1);
    let zeroed = log.record_run(&zero, &filer()).await.expect("collapses");
    assert!(!zeroed.recorded && !zeroed.replaced);

    // A row that holds a count stands, whatever arrives after it
    // (backlog b4fd594e: correcting a recorded cost is another decision).
    log.record_run(&measured("fix/b", 100, 1, 1), &filer())
        .await
        .expect("records");
    let later = log
        .record_run(&measured("fix/b", 200, 1, 1), &filer())
        .await
        .expect("collapses");
    assert!(!later.recorded && !later.replaced);
    assert_eq!(later.run.run.tokens.total(), Some(100));
    assert_eq!(log.recorded_events().await.len(), 2);
}
