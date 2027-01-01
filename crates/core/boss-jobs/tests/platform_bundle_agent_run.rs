//! `infra/platform/workflows/agent-run.toml` keeps its decided shape
//! (design c87fb59b, decided 2026-09-18; car 2, backlog 39d0b528). One
//! pin file per kind file (see `platform_bundle.rs`), so a new protocol
//! touches no shared line.
//!
//! WHAT THIS PINS, AND WHY IT EXISTS
//! ---------------------------------
//! An agent's run of a protocol step is a packet: claimed at dispatch,
//! briefed with the exact prompt, building until one of several hands
//! closes it. The three terminals are reached by different hands — a
//! rule reading the gate, or a hand recording work delivered with no
//! car (`landed`), a person recording a refusal (`refused`), a clock
//! rule reading silence (`died`) — and the fork that routes them is
//! one required enum on `building`. If that field stopped being
//! required, a run could close without saying which way it went; if a
//! value lost its branch, a run could wedge open with no terminal
//! reachable. Both are pinned below, along with the one fact that
//! lives twice: the silence bound the clock rule declares is 2x the
//! `duration_hours` this file authors (CLAUDE.md 9a).
//!
//! `delivered` is the ANALYST's ending (backlog a9c6ed5b, 2026-09-19):
//! a run that ships no car has no gate to go green, so `gated` was
//! untrue of it and `died` was both untrue and a failure. Measured on
//! the tree that day: thirteen analyst blocks across six kinds, and
//! the page march alone queues roughly 94 such runs. It routes through
//! the SAME `reported` step as `gated`, because an analyst's handback
//! is the work.

use boss_jobs::agent_runs::evidence_only::{
    ACCEPTANCE_CONTRACT, EVIDENCE_RESULT, EVIDENCE_TERMINAL,
};
use boss_jobs::registry::{StepSpec, WorkflowSpec, platform_bundle_path};
use boss_jobs::seed_loader::load_workflows;
use serde_json::json;

fn bundled(kind: &str) -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == kind)
        .unwrap_or_else(|| panic!("{kind} ships in the platform bundle"))
}

fn step<'a>(spec: &'a WorkflowSpec, title: &str) -> &'a StepSpec {
    spec.steps
        .iter()
        .find(|s| s.title == title)
        .unwrap_or_else(|| panic!("agent-run has a `{title}` step"))
}

#[test]
fn newly_admitted_runs_declare_a_worker_receipt_without_changing_the_step_graph() {
    let run = bundled("agent-run");
    assert_eq!(
        step(&run, "building").metadata_defaults["worker_start_expectation"],
        json!({"schema":1,"minutes":15})
    );
    assert_eq!(step(&run, "building").ready_when, "steps.briefed.done");
    assert_eq!(step(&run, "building").duration_hours, Some(2.0));
}

/// Evaluate a bundled step's `ready_when` against a synthetic packet
/// where `building` has completed carrying `building_md` and `reported`
/// is done or not — the same context shape `registry::build_context`
/// builds at run time.
fn reaches(
    spec: &WorkflowSpec,
    title: &str,
    building_md: serde_json::Value,
    reported_done: bool,
) -> bool {
    reaches_with_report(spec, title, building_md, reported_done, json!({}))
}

/// The same, with the `reported` step's own metadata — the SECOND fork
/// in this protocol (backlog 6a5f4214): a handback the agent gave and
/// an absence the clock recorded route to different terminals.
fn reaches_with_report(
    spec: &WorkflowSpec,
    title: &str,
    building_md: serde_json::Value,
    reported_done: bool,
    reported_md: serde_json::Value,
) -> bool {
    reaches_through(spec, title, building_md, None, reported_done, reported_md)
}

/// The same, for a run handed to its gate (backlog 87d1ae40): `verdict`
/// done carrying `verdict_md`, or still waiting when `None`.
fn reaches_through(
    spec: &WorkflowSpec,
    title: &str,
    building_md: serde_json::Value,
    verdict_md: Option<serde_json::Value>,
    reported_done: bool,
    reported_md: serde_json::Value,
) -> bool {
    let payload = json!({
        "subject": { "id": "bosspipeline", "subject_kind": "custom" },
        "job": { "metadata": { "packet": "p", "step": "build" } },
        "steps": {
            "claimed": { "done": true, "metadata": {} },
            "briefed": { "done": true, "metadata": { "prompt_bytes": "1" } },
            "building": { "done": true, "metadata": building_md },
            "verdict": {
                "done": verdict_md.is_some(),
                "metadata": verdict_md.unwrap_or_else(|| json!({})),
            },
            "reported": { "done": reported_done, "metadata": reported_md },
        },
    });
    let expr = boss_expr::parse(&step(spec, title).ready_when).expect("ready_when parses");
    boss_expr::eval(
        &expr,
        &boss_expr::Context {
            payload: &payload,
            helpers: &boss_expr::NoHelpers,
        },
    )
    .expect("ready_when evaluates")
    .as_bool()
    .expect("ready_when is boolean")
}

#[test]
fn the_run_has_the_decided_steps_in_order() {
    let run = bundled("agent-run");
    let titles: Vec<&str> = run.steps.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(
        titles,
        vec![
            "claimed",
            "briefed",
            "building",
            "verdict",
            "reported",
            "landed",
            "unreported",
            "refused",
            "died",
            "evidence-recorded",
        ]
    );
    assert_eq!(step(&run, "claimed").kind, "trigger");
    assert_eq!(step(&run, "briefed").ready_when, "steps.claimed.done");
    assert_eq!(step(&run, "building").ready_when, "steps.briefed.done");
    // The report opens on the green OR on delivered work — the green
    // written on `building` (a run admitted before backlog 87d1ae40) or
    // on `verdict` (a run handed to its gate) — and the run lands on the
    // report either way.
    assert_eq!(
        step(&run, "reported").ready_when,
        "(steps.building.done AND (steps.building.metadata.result = \"gated\" OR steps.building.metadata.result = \"delivered\")) OR (steps.verdict.done AND steps.verdict.metadata.result = \"gated\")"
    );
    assert_eq!(
        step(&run, "landed").ready_when,
        "steps.reported.done AND steps.reported.metadata.handback != \"absent\""
    );
}

/// The fork is one required enum: a run cannot close without saying
/// which way it went, and every value has exactly one branch.
#[test]
fn building_says_how_it_ended_and_every_value_routes_once() {
    let run = bundled("agent-run");
    let field = step(&run, "building")
        .fields
        .iter()
        .find(|f| f.name == "result")
        .expect("building declares `result`");
    assert!(field.required);
    assert_eq!(
        field.field_type,
        "gated|delivered|handed|refused|died|evidence-only"
    );

    let outcomes: Vec<(&str, &str)> = run
        .steps
        .iter()
        .filter_map(|s| {
            s.terminal
                .as_ref()
                .map(|t| (s.title.as_str(), t.outcome.as_str()))
        })
        .collect();
    assert_eq!(
        outcomes,
        vec![
            ("landed", "landed"),
            ("unreported", "unreported"),
            ("refused", "refused"),
            ("died", "died"),
            ("evidence-recorded", "evidence-recorded"),
        ]
    );

    for value in [
        "gated",
        "delivered",
        "handed",
        "refused",
        "died",
        EVIDENCE_RESULT,
    ] {
        let md = json!({ "result": value });
        let reached: Vec<&str> = [
            "verdict",
            "reported",
            "refused",
            "died",
            "evidence-recorded",
        ]
        .into_iter()
        .filter(|t| reaches(&run, t, md.clone(), false))
        .collect();
        let want = match value {
            "gated" | "delivered" => "reported",
            "handed" => "verdict",
            EVIDENCE_RESULT => EVIDENCE_TERMINAL,
            other => other,
        };
        assert_eq!(reached, vec![want], "result = {value}");
    }
}

#[test]
fn the_evidence_terminal_declares_a_required_receipt_and_protects_both_completions() {
    let run = bundled("agent-run");
    let terminal = step(&run, EVIDENCE_TERMINAL);
    let receipt = terminal
        .fields
        .iter()
        .find(|field| field.name == "evidence_receipt")
        .expect("the terminal retains the issued evidence receipt");
    assert!(receipt.required);
    assert_eq!(receipt.field_type, "object");
    for title in ["building", EVIDENCE_TERMINAL] {
        assert_eq!(
            step(&run, title).metadata_defaults["completion_contract"],
            ACCEPTANCE_CONTRACT
        );
    }
}

/// THE BUILDER STATION FINISHES AT THE HAND-OFF (backlog 87d1ae40; David
/// 2026-11-08: "A station never needs to worry about what happens next.
/// It should just be able to finish its work and send the job on ... so
/// that resources can be reallocated"). Measured that evening: robots:opus
/// 6 of 6 held while one robot was building — five runs held a slot
/// through a 30-80 minute gate wait. A run `handed` to its gate ends
/// `building` (whose bill is the slot) and waits on `verdict`, which
/// bills nothing; the verdict is a second total fork onto the same
/// terminals, so green still lands it and red still marks it refused.
#[test]
fn a_handed_run_waits_on_its_verdict_holding_no_slot_and_the_verdict_routes_once() {
    let run = bundled("agent-run");
    let verdict = step(&run, "verdict");
    assert!(
        verdict.resources.is_none(),
        "the verdict step bills nothing: the slot left with `building` ({:?})",
        verdict.resources
    );
    assert!(
        step(&run, "building").resources.is_some(),
        "`building` still bills the run's model slot"
    );
    let field = verdict
        .fields
        .iter()
        .find(|f| f.name == "result")
        .expect("verdict declares `result`");
    assert!(field.required);
    assert_eq!(field.field_type, "gated|refused|died");
    let handed = json!({ "result": "handed" });
    for value in ["gated", "refused", "died"] {
        let reached: Vec<&str> = ["verdict", "reported", "refused", "died"]
            .into_iter()
            .filter(|t| {
                reaches_through(
                    &run,
                    t,
                    handed.clone(),
                    Some(json!({ "result": value })),
                    false,
                    json!({}),
                )
            })
            .collect();
        // `verdict` itself stays "reachable" once done; what matters is
        // the one successor its value opens.
        let want = if value == "gated" { "reported" } else { value };
        assert_eq!(reached, vec!["verdict", want], "verdict = {value}");
    }
    // A gated verdict lands on the report, exactly as a gated building.
    assert!(reaches_through(
        &run,
        "landed",
        handed.clone(),
        Some(json!({ "result": "gated" })),
        true,
        json!({}),
    ));
    // f6fefad6: while the verdict waits, `reported` is NOT open, so the
    // unreported clock has nothing to age and cannot close the run under
    // a queued or running gate — and no terminal is reachable either.
    for title in ["reported", "landed", "unreported", "refused", "died"] {
        assert!(
            !reaches_through(&run, title, handed.clone(), None, false, json!({})),
            "`{title}` must not open while a handed run waits on its verdict"
        );
    }
}

/// THE SECOND FORK, AND THE SLOT IT RELEASES (backlog 6a5f4214).
/// A run whose work is evidenced but whose agent never came back had
/// NO reachable terminal: `building` is completed, so the silence
/// clock that watches `building` correctly finds nothing, every hour,
/// forever, and the run holds one of the six concurrent slots the
/// claim door enforces. `reported` now forks: a handback the agent
/// gave lands the run, and an absence the clock recorded ends it
/// `unreported` — which is what is true. Not `died`: the work SHIPPED
/// (backlog c8703bee — successful work must not be recorded as a
/// failure), and `landed` would claim a report nobody gave.
#[test]
fn an_absent_handback_ends_the_run_unreported_and_never_landed() {
    let run = bundled("agent-run");
    let gated = json!({ "result": "gated" });
    let absent = json!({ "handback": "absent" });
    // The clock's ending: `unreported`, and NOT `landed`.
    assert!(reaches_with_report(
        &run,
        "unreported",
        gated.clone(),
        true,
        absent.clone()
    ));
    assert!(!reaches_with_report(
        &run,
        "landed",
        gated.clone(),
        true,
        absent.clone()
    ));
    // An analyst's delivered work reaches it the same way.
    assert!(reaches_with_report(
        &run,
        "unreported",
        json!({ "result": "delivered" }),
        true,
        absent
    ));
    // A handback that arrived lands, whether or not it says so, and
    // never reaches `unreported`. The agent's own report writes no
    // `handback` key at all (`boss dispatch --report`), so the absent
    // key must read as a report that came.
    for md in [json!({}), json!({ "handback": "recorded" })] {
        assert!(
            reaches_with_report(&run, "landed", gated.clone(), true, md.clone()),
            "a report on the record lands the run: {md}"
        );
        assert!(
            !reaches_with_report(&run, "unreported", gated.clone(), true, md.clone()),
            "a report on the record is not an absence: {md}"
        );
    }
    // Neither terminal is reachable while the report step is open.
    for t in ["landed", "unreported"] {
        assert!(!reaches_with_report(
            &run,
            t,
            gated.clone(),
            false,
            json!({})
        ));
    }
    assert_eq!(
        step(&run, "unreported").ready_when,
        "steps.reported.done AND steps.reported.metadata.handback = \"absent\""
    );
}

/// THE SECOND FACT THAT LIVES TWICE. The clock rule that ends a run
/// whose handback never arrived declares its bound as a rule arg, and
/// the protocol authors `reported`'s duration here; they are held
/// equal at 2x, exactly as `building` and its silence rule are.
///
/// The duration is measured, not chosen: over the 116 agent-runs that
/// had landed on 2026-09-22, the gap from `building` completing to
/// `reported` completing was a median of 2 minutes and a p90 of 49
/// minutes, with the slowest genuine handback at 1.15h — and then a
/// hole, with the next nine at 6.08h and up, every one of them a run
/// an operator noticed by hand.
#[test]
fn the_unreported_bound_is_twice_the_reports_duration() {
    let run = bundled("agent-run");
    let duration = step(&run, "reported")
        .duration_hours
        .expect("reported authors duration_hours");
    let rule_file = boss_testing::repo_root().join(
        "infra/dispatcher/rules/agent-run-ends-unreported-when-the-handback-never-arrives.toml",
    );
    let rule: toml::Value = toml::from_str(
        &std::fs::read_to_string(&rule_file).expect("the unreported clock rule is authored"),
    )
    .expect("the rule file parses");
    let action = &rule["rule"][0]["do"][0];
    assert_eq!(action["handler"].as_str(), Some("jobs.age_out_step"));
    assert_eq!(action["args"]["kind"].as_str(), Some("\"agent-run\""));
    assert_eq!(action["args"]["step"].as_str(), Some("\"reported\""));
    let hours: f64 = action["args"]["hours"]
        .as_str()
        .expect("hours is an expression string")
        .trim_matches('"')
        .parse()
        .expect("hours is a number");
    assert_eq!(hours, 2.0 * duration, "the bound is 2x the step's duration");
    assert_eq!(
        rule["rule"][0]["schedule"]["cadence"].as_str(),
        Some("hourly"),
        "jobs.age_out_step reads the tick's `_at`, which only a sub-day cadence carries"
    );
    // What it writes has to satisfy the step it completes: `summary` is
    // required at done, and `handback = absent` is the fork the
    // `unreported` terminal reads. The clock invents no account of the
    // work — it records that none arrived, and says so in the summary.
    let done = action["args"]["done_metadata"]
        .as_str()
        .expect("done_metadata is an expression string");
    assert!(done.contains(r#"\"handback\": \"absent\""#), "{done}");
    assert!(done.contains("No handback"), "{done}");
}

/// Read one authored dispatcher rule's first action args.
fn rule_args(name: &str) -> toml::Value {
    let path = boss_testing::repo_root()
        .join("infra/dispatcher/rules")
        .join(format!("{name}.toml"));
    let rule: toml::Value = toml::from_str(
        &std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{name} is authored: {e}")),
    )
    .expect("the rule file parses");
    rule["rule"][0]["do"][0]["args"].clone()
}

fn unquoted(v: &toml::Value) -> &str {
    v.as_str().expect("an expression string").trim_matches('"')
}

/// A rule arg holding a JSON object: the expression is a string
/// literal whose inner quotes are escaped, so it is read as one — the
/// value the dispatcher's evaluator hands the handler — then parsed.
fn json_arg(v: &toml::Value) -> serde_json::Value {
    let text: String = serde_json::from_str(v.as_str().expect("an expression string"))
        .expect("the arg is a quoted string literal");
    serde_json::from_str(&text).expect("the arg's value is JSON")
}

/// A REPORT SENT BEFORE THE GREEN LANDS ON THE GREEN, AND IS NEVER AN
/// ABSENCE (backlog b951c00a, 2026-09-28). Two rules read the same
/// packet key from two sides: the landing rule completes `reported`
/// from `metadata.report` as the step opens, and the clock spares a
/// run holding it rather than writing `handback = absent` — which it
/// wrote of run e737a54f with the builder's handback on the packet.
/// The key lives twice, so it is held equal here (CLAUDE.md §9a); and
/// what the landing writes has to be what the step declares, routed
/// to `landed` and never to `unreported`.
#[test]
fn a_report_on_the_packet_lands_the_run_and_is_never_aged_out() {
    let run = bundled("agent-run");
    let landing = rule_args("agent-run-lands-a-report-sent-before-green");
    let clock = rule_args("agent-run-ends-unreported-when-the-handback-never-arrives");
    assert_eq!(unquoted(&landing["kind"]), "agent-run");
    assert_eq!(unquoted(&landing["step"]), "reported");
    assert_eq!(
        unquoted(&landing["requires"]),
        unquoted(&clock["unless_job_holds"]),
        "the clock spares exactly the record the landing rule lands"
    );

    // Every field the landing fills is one `reported` declares, and the
    // required `summary` is among them — from the packet's `report`.
    let record = json_arg(&landing["record"]);
    let record = record.as_object().expect("record is a JSON object");
    let declared: Vec<&str> = step(&run, "reported")
        .fields
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    for field in record.keys() {
        assert!(
            declared.contains(&field.as_str()),
            "{field} is not declared: {declared:?}"
        );
    }
    assert_eq!(record["summary"], json!(unquoted(&landing["requires"])));

    // What it writes routes to `landed`, never to `unreported`.
    let done = json_arg(&landing["done_metadata"]);
    let handback = done["handback"]
        .as_str()
        .expect("the landing says which hand");
    let admitted = step(&run, "reported")
        .fields
        .iter()
        .find(|f| f.name == "handback")
        .expect("reported declares `handback`")
        .field_type
        .clone();
    assert!(
        admitted.split('|').any(|v| v == handback),
        "`{handback}` is a value `{admitted}` admits"
    );
    let mut md = done.clone();
    md["summary"] = json!("the agent's own words");
    let gated = json!({ "result": "gated" });
    assert!(reaches_with_report(
        &run,
        "landed",
        gated.clone(),
        true,
        md.clone()
    ));
    assert!(!reaches_with_report(&run, "unreported", gated, true, md));
}

/// A green gate alone does not land a run: the report must be on the
/// record too. No rule writes the report, so a landing without one
/// would be a summary nobody gave.
#[test]
fn landed_needs_the_gate_and_the_report() {
    let run = bundled("agent-run");
    assert!(!reaches(
        &run,
        "landed",
        json!({ "result": "gated" }),
        false
    ));
    assert!(reaches(&run, "landed", json!({ "result": "gated" }), true));
    // The analyst's ending is held to the same bar: work delivered
    // without a handback is not a landing either.
    assert!(!reaches(
        &run,
        "landed",
        json!({ "result": "delivered" }),
        false
    ));
    assert!(reaches(
        &run,
        "landed",
        json!({ "result": "delivered" }),
        true
    ));
    // And never on a refusal or a death, whatever the report says.
    assert!(!reaches(
        &run,
        "reported",
        json!({ "result": "died" }),
        false
    ));
    // The report requires a summary, and the machine's evidence keys
    // are not one.
    let summary = step(&run, "reported")
        .fields
        .iter()
        .find(|f| f.name == "summary")
        .expect("reported declares `summary`");
    assert!(summary.required);
}

/// THE FACT THAT LIVES TWICE. The clock rule that ages a silent run
/// out declares its bound as a rule arg (the packet does not carry the
/// step's duration), and the protocol authors the duration here. They
/// are held equal at 2x — the design's own words — because a bound
/// that drifted from the duration would age runs out on a number
/// nobody decided.
#[test]
fn the_silence_bound_is_twice_the_build_steps_duration() {
    let run = bundled("agent-run");
    let duration = step(&run, "building")
        .duration_hours
        .expect("building authors duration_hours");
    let rule_file = boss_testing::repo_root()
        .join("infra/dispatcher/rules/agent-run-dies-when-building-is-silent.toml");
    let rule: toml::Value = toml::from_str(
        &std::fs::read_to_string(&rule_file).expect("the died clock rule is authored"),
    )
    .expect("the rule file parses");
    let action = &rule["rule"][0]["do"][0];
    assert_eq!(action["handler"].as_str(), Some("jobs.age_out_step"));
    assert_eq!(action["args"]["kind"].as_str(), Some("\"agent-run\""));
    assert_eq!(action["args"]["step"].as_str(), Some("\"building\""));
    let hours: f64 = action["args"]["hours"]
        .as_str()
        .expect("hours is an expression string")
        .trim_matches('"')
        .parse()
        .expect("hours is a number");
    assert_eq!(hours, 2.0 * duration, "the bound is 2x the step's duration");
    assert_eq!(
        rule["rule"][0]["schedule"]["cadence"].as_str(),
        Some("hourly"),
        "jobs.age_out_step reads the tick's `_at`, which only a sub-day cadence carries"
    );
}

/// A VERDICT THAT NEVER COMES STILL ENDS THE RUN, AND A LIVE GATE IS
/// NEVER KILLED BY THAT CLOCK (backlog 87d1ae40 with f6fefad6). A handed
/// run's `building` is done, so the building clock no longer watches it;
/// a lost or refused gate would leave it waiting forever, and its item's
/// step held by its holder, unless a clock ends it. That clock is the
/// building clock aimed at `verdict`: same handler, same bound idiom (2x
/// the step's duration), and the SAME progress guard — a gate queued,
/// launched or green spares the run, because the resident supervisor
/// launches a queued gate only under its exact OPEN run and a run closed
/// under it withdrew a correct gate after 2h20m (f6fefad6). Pinned equal
/// on every arg but the step and the bound. And the run that dies there
/// frees its item's step exactly as one that died at `building` does.
#[test]
fn a_verdict_that_never_comes_is_aged_like_a_silent_build_and_spares_a_live_gate() {
    let run = bundled("agent-run");
    let building_clock = rule_args("agent-run-dies-when-building-is-silent");
    let verdict_clock = rule_args("agent-run-dies-when-its-verdict-never-comes");
    let without = |args: &toml::Value| {
        let mut a = args.as_table().cloned().unwrap_or_default();
        a.remove("step");
        a.remove("hours");
        a
    };
    assert_eq!(
        without(&verdict_clock),
        without(&building_clock),
        "the verdict clock is the building clock, guard and all"
    );
    assert_eq!(unquoted(&verdict_clock["step"]), "verdict");
    let duration = step(&run, "verdict")
        .duration_hours
        .expect("verdict authors duration_hours");
    let hours: f64 = unquoted(&verdict_clock["hours"])
        .parse()
        .expect("hours is a number");
    assert_eq!(hours, 2.0 * duration, "the bound is 2x the step's duration");
    let guard = json_arg(&verdict_clock["unless_linked_job_proves_progress"]);
    assert_eq!(guard["kind"], "gate-run");
    assert_eq!(guard["link"], "agent_run");
    assert!(
        guard.get("queued_formats").is_some(),
        "a place in the gate line is work in flight: {guard}"
    );

    let building_reclaim = rule_args("an-abandoned-step-is-reclaimed-when-its-run-died");
    let verdict_reclaim = rule_args("an-abandoned-step-is-reclaimed-when-its-verdict-died");
    let mut a = verdict_reclaim.as_table().cloned().unwrap_or_default();
    let mut b = building_reclaim.as_table().cloned().unwrap_or_default();
    assert_eq!(a.remove("run_step").as_ref().map(unquoted), Some("verdict"));
    b.remove("run_step");
    assert_eq!(
        a, b,
        "a run dead at its verdict frees its step the same way"
    );
}

/// A RUN LEFT AT `briefed` IS AGED LIKE A SILENT BUILD, AND ITS WORK IS
/// FREED LIKE ONE (backlog 130ecb26). A printed dispatch whose `briefed`
/// was refused after the prompt went out sits at `briefed` READY with
/// `building` PENDING, which the building clock — an OPEN `building`
/// only — never reached. The briefed clock is the building clock, guard
/// and bound and all, judged while `briefed` is open and aimed at the
/// `died` terminal: `building` behind an open `briefed` is refused by
/// the step PUT as out of order, while an `aborted` outcome completes
/// from any open state (fd0f92ae). Its reclaim is the building reclaim
/// reading that terminal, which is where this death writes `result`.
#[test]
fn a_run_left_at_briefed_dies_like_a_silent_build_and_frees_its_step() {
    let run = bundled("agent-run");
    let building_clock = rule_args("agent-run-dies-when-building-is-silent");
    let briefed_clock = rule_args("agent-run-dies-when-briefed-never-finishes");
    let mut a = briefed_clock.as_table().cloned().unwrap_or_default();
    let mut b = building_clock.as_table().cloned().unwrap_or_default();
    assert_eq!(a.remove("step").as_ref().map(unquoted), Some("died"));
    assert_eq!(
        a.remove("while_open").as_ref().map(unquoted),
        Some("briefed")
    );
    b.remove("step");
    assert_eq!(
        a, b,
        "the briefed clock is the building clock, bound and guard and all"
    );
    // The two steps it names are the ones this protocol has, in the
    // order the case needs: `building` waits on `briefed`, and `died`
    // is the aborted terminal the server completes from pending.
    assert_eq!(step(&run, "building").ready_when, "steps.briefed.done");
    let died = step(&run, "died");
    assert_eq!(died.metadata_defaults["outcome_kind"], "aborted");
    assert!(
        died.ready_when
            .contains("steps.building.metadata.result = \"died\""),
        "a died run reaches the same terminal by either clock: {}",
        died.ready_when
    );

    let building_reclaim = rule_args("an-abandoned-step-is-reclaimed-when-its-run-died");
    let briefed_reclaim = rule_args("an-abandoned-step-is-reclaimed-when-its-unbriefed-run-died");
    let mut a = briefed_reclaim.as_table().cloned().unwrap_or_default();
    let mut b = building_reclaim.as_table().cloned().unwrap_or_default();
    assert_eq!(a.remove("run_step").as_ref().map(unquoted), Some("died"));
    b.remove("run_step");
    assert_eq!(a, b, "a run dead at briefed frees its step the same way");
}

/// The landing rule names the run's `building` step through the edge
/// `boss gate` writes on the gate-run.
#[test]
fn the_landing_rule_follows_the_gates_agent_run_edge() {
    let rule_file =
        boss_testing::repo_root().join("infra/dispatcher/rules/agent-run-lands-on-gate-green.toml");
    let rule: toml::Value =
        toml::from_str(&std::fs::read_to_string(&rule_file).expect("the landing rule is authored"))
            .expect("the rule file parses");
    let r = &rule["rule"][0];
    assert_eq!(r["on_event"].as_str(), Some("jobs.job.closed"));
    assert_eq!(
        r["when"].as_str(),
        Some("kind = \"gate-run\" AND outcome = \"completed\"")
    );
    let action = &r["do"][0];
    assert_eq!(
        action["handler"].as_str(),
        Some("jobs.complete_linked_step")
    );
    assert_eq!(action["args"]["link"].as_str(), Some("\"agent_run\""));
    // `building` for a run admitted before backlog 87d1ae40 (it holds its
    // slot to the verdict), `verdict` for a run handed to its gate; the
    // handler completes whichever of the two is open.
    assert_eq!(
        action["args"]["steps"].as_str(),
        Some("\"building,verdict\"")
    );
    // Green is the gate-run's own terminal label for green.
    let gate = bundled("gate-run");
    assert_eq!(
        step(&gate, "green")
            .terminal
            .as_ref()
            .map(|t| t.outcome.as_str()),
        Some("completed")
    );
}

/// THE RED ENDS THE RUN BY THE SAME EDGE (backlog e5cec272). The red
/// rule follows the run exactly as the green's landing does — the same
/// handler, the same edge, the same immutable-source guard — and differs
/// in its `when` (the gate-run's `failed` terminal) and its `result`
/// (`refused`, a value `building` declares). Pinned equal on every other
/// arg, because a red rule that drifted from the green on the guard
/// would end a run the green would refuse to land (CLAUDE.md 9a).
#[test]
fn the_red_rule_follows_the_same_agent_run_edge_as_the_gates_green() {
    let rules = boss_testing::repo_root().join("infra/dispatcher/rules");
    let read = |name: &str| -> toml::Value {
        toml::from_str(
            &std::fs::read_to_string(rules.join(name))
                .unwrap_or_else(|e| panic!("{name} is authored: {e}")),
        )
        .expect("the rule file parses")
    };
    let on_red = read("agent-run-is-refused-on-gate-red.toml");
    let on_green = read("agent-run-lands-on-gate-green.toml");
    let (red, green) = (&on_red["rule"][0], &on_green["rule"][0]);
    assert_eq!(red["on_event"], green["on_event"]);
    assert_eq!(
        red["when"].as_str(),
        Some("kind = \"gate-run\" AND outcome = \"failed\"")
    );
    let (red_do, green_do) = (&red["do"][0], &green["do"][0]);
    assert_eq!(red_do["handler"], green_do["handler"]);
    let args = |d: &toml::Value| {
        let mut a = d["args"].as_table().cloned().unwrap_or_default();
        a.remove("done_metadata");
        a
    };
    assert_eq!(
        args(red_do),
        args(green_do),
        "the red and green rules follow one edge"
    );
    assert_eq!(
        red_do["args"]["done_metadata"].as_str(),
        Some(r#""{\"result\": \"refused\"}""#)
    );
    let gate = bundled("gate-run");
    assert_eq!(
        step(&gate, "failed")
            .terminal
            .as_ref()
            .map(|t| t.outcome.as_str()),
        Some("failed"),
        "`failed` is the gate-run's own terminal label for red"
    );
}

/// THE RED'S RETURN READS THE ENDING THE RED WRITES (backlog 2b927025,
/// design d32b58b7 step 3). `a-red-gate-returns-the-build-to-its-station`
/// frees the item's build on the run's own ending, and that ending is
/// authored in another file: the red rule's `steps`, its `result` and
/// its `evidence_key`. Three facts that live twice, so they are held
/// equal here (CLAUDE.md 9a) — a red rule that renamed its evidence key
/// or its result would leave every red's build held by a closed run
/// again, silently. It also follows the same run edge as the death
/// reclaims, and `refused` is a value `verdict` declares.
#[test]
fn the_red_return_reads_the_ending_the_red_rule_writes() {
    let red = rule_args("agent-run-is-refused-on-gate-red");
    let back = rule_args("a-red-gate-returns-the-build-to-its-station");
    let died = rule_args("an-abandoned-step-is-reclaimed-when-its-verdict-died");
    assert_eq!(unquoted(&back["run_step"]), "verdict");
    assert!(
        unquoted(&red["steps"])
            .split(',')
            .any(|s| s == unquoted(&back["run_step"])),
        "the red rule completes the step the return reads"
    );
    assert_eq!(
        json_arg(&red["done_metadata"])["result"].as_str(),
        Some(unquoted(&back["dead_result"])),
        "the return frees on the result the red writes"
    );
    assert_eq!(
        unquoted(&back["carry"]),
        unquoted(&red["evidence_key"]),
        "the return carries the evidence the red stamps"
    );
    for arg in ["run_kind", "link"] {
        assert_eq!(back[arg], died[arg], "`{arg}` is the reclaims' own");
    }
    assert_eq!(unquoted(&back["after_hours"]), "0");
    let run = bundled("agent-run");
    let verdict = step(&run, "verdict");
    assert!(
        verdict
            .fields
            .iter()
            .any(|f| f.name == "result" && f.field_type.split('|').any(|v| v == "refused")),
        "`refused` is a result `verdict` declares"
    );
}

/// A REFUSED RUN'S RETURN READS THE ENDING `--report` WRITES (backlog
/// dd49f300). `a-refused-run-returns-its-step-to-its-station` frees the
/// step a run ended `refused` on `building`, and carries the run's
/// `report`. Both facts are authored elsewhere: `refused` is a value of
/// `building`'s required `result`, and `report` is the packet key the
/// landing rule reads the handback from. Held equal here (CLAUDE.md
/// 9a), so a renamed key leaves no refusal carrying nothing, silently;
/// and the return follows the same run edge as the death reclaims.
#[test]
fn the_refused_return_reads_the_ending_the_report_writes() {
    let back = rule_args("a-refused-run-returns-its-step-to-its-station");
    let died = rule_args("an-abandoned-step-is-reclaimed-when-its-run-died");
    let landing = rule_args("agent-run-lands-a-report-sent-before-green");
    assert_eq!(unquoted(&back["run_step"]), "building");
    assert_eq!(unquoted(&back["dead_result"]), "refused");
    assert_eq!(unquoted(&back["after_hours"]), "0");
    assert_eq!(
        unquoted(&back["carry_run"]),
        unquoted(&landing["requires"]),
        "the return carries the packet key the report is written under"
    );
    for arg in ["run_kind", "run_step", "link"] {
        assert_eq!(
            back[arg], died[arg],
            "`{arg}` is the building reclaim's own"
        );
    }
    let run = bundled("agent-run");
    assert!(
        step(&run, "building")
            .fields
            .iter()
            .any(|f| f.name == "result" && f.field_type.split('|').any(|v| v == "refused")),
        "`refused` is a result `building` declares"
    );
}

/// A WITHDRAWN GATE ENDS ITS RUN BY THE RED'S OWN EDGE (backlog
/// 19a674cf, folded from cb4d725c). A gate withdrawn before any runner
/// pod existed judged nothing, so no green and no red will ever reach
/// the run it was handed — the run sat on `verdict` until the four-hour
/// silence clock wrote `died`, holding dispatch and re-gate meanwhile.
/// The withdrawn rule is the red's twin: equal on every arg but its
/// `done_metadata`, which writes the same `refused` (so the red's
/// return frees the build at once) and names the cause in `category`,
/// a field the `verdict` step's `task` kind declares, and
/// `unless_moved`: only a withdrawal can be a request moved to another
/// host, whose successor still owes the run its verdict (7fe00359).
#[test]
fn a_withdrawn_gate_refuses_its_run_by_the_same_edge_as_the_red() {
    let rules = boss_testing::repo_root().join("infra/dispatcher/rules");
    let read = |name: &str| -> toml::Value {
        toml::from_str(
            &std::fs::read_to_string(rules.join(name))
                .unwrap_or_else(|e| panic!("{name} is authored: {e}")),
        )
        .expect("the rule file parses")
    };
    let on_withdrawn = read("agent-run-is-refused-on-gate-withdrawn.toml");
    let on_red = read("agent-run-is-refused-on-gate-red.toml");
    let (withdrawn, red) = (&on_withdrawn["rule"][0], &on_red["rule"][0]);
    assert_eq!(
        withdrawn["name"].as_str(),
        Some("agent-run-is-refused-on-gate-withdrawn")
    );
    assert_eq!(withdrawn["on_event"], red["on_event"]);
    assert_eq!(
        withdrawn["when"].as_str(),
        Some("kind = \"gate-run\" AND outcome = \"withdrawn\"")
    );
    let (w_do, r_do) = (&withdrawn["do"][0], &red["do"][0]);
    assert_eq!(w_do["handler"], r_do["handler"]);
    let args = |d: &toml::Value| {
        let mut a = d["args"].as_table().cloned().unwrap_or_default();
        a.remove("done_metadata");
        a
    };
    let mut withdrawn_edge = args(w_do);
    assert_eq!(
        withdrawn_edge
            .remove("unless_moved")
            .as_ref()
            .and_then(toml::Value::as_str),
        Some("\"true\"")
    );
    assert_eq!(
        withdrawn_edge,
        args(r_do),
        "the withdrawn and red rules follow one edge"
    );
    let done = json_arg(&w_do["args"]["done_metadata"]);
    assert_eq!(
        done,
        json!({"result": "refused", "category": "gate-withdrawn"})
    );
    assert_eq!(
        done["result"],
        json_arg(&r_do["args"]["done_metadata"])["result"],
        "a withdrawal ends the run as the red does, so the red's return frees its build"
    );
    let gate = bundled("gate-run");
    assert_eq!(
        step(&gate, "withdrawn")
            .terminal
            .as_ref()
            .map(|t| t.outcome.as_str()),
        Some("withdrawn"),
        "`withdrawn` is the gate-run's own terminal label"
    );
    let run = bundled("agent-run");
    let verdict = step(&run, "verdict");
    let task = boss_jobs::step_registry::StepRegistry::v1();
    let kind = task
        .get(&verdict.kind)
        .expect("the verdict's kind is registered");
    assert!(
        kind.fields.iter().any(|f| f.name == "category"),
        "`category` is a field the verdict step's `{}` kind declares",
        verdict.kind
    );
}

/// THE CAR'S ARRIVAL LANDS THE RUN TOO (car 3, backlog cb78818d — car
/// 2's first loose end). Auto-park copies the gate-run's `agent_run`
/// onto the car; this rule follows it from the car's `merged` terminal
/// and completes the SAME step with the SAME result the gate-green rule
/// writes, so whichever fires second finds it done. Pinned equal to the
/// gate rule on every arg but the evidence key, because two rules that
/// drifted on `result` would route one run to two terminals.
#[test]
fn the_cars_arrival_follows_the_same_agent_run_edge_as_the_gates_green() {
    let rules = boss_testing::repo_root().join("infra/dispatcher/rules");
    let read = |name: &str| -> toml::Value {
        toml::from_str(
            &std::fs::read_to_string(rules.join(name))
                .unwrap_or_else(|e| panic!("{name} is authored: {e}")),
        )
        .expect("the rule file parses")
    };
    let on_car = read("agent-run-lands-on-car-merged.toml");
    let on_gate = read("agent-run-lands-on-gate-green.toml");
    let car = &on_car["rule"][0];
    let gate = &on_gate["rule"][0];
    assert_eq!(car["on_event"].as_str(), Some("jobs.job.closed"));
    assert_eq!(
        car["when"].as_str(),
        Some("kind = \"ship-a-change\" AND outcome = \"merged\"")
    );
    let (car_do, gate_do) = (&car["do"][0], &gate["do"][0]);
    assert_eq!(car_do["handler"], gate_do["handler"]);
    for arg in ["link", "steps", "done_metadata"] {
        assert_eq!(
            car_do["args"][arg], gate_do["args"][arg],
            "the two landing rules must agree on `{arg}`"
        );
    }
    assert_eq!(car_do["args"]["evidence_key"].as_str(), Some("\"car\""));
    assert_eq!(
        gate_do["args"]["evidence_key"].as_str(),
        Some("\"gate_run\"")
    );
    // `merged` is the car's own terminal label for arrival.
    let ship = bundled("ship-a-change");
    assert!(
        ship.steps
            .iter()
            .any(|s| s.terminal.as_ref().is_some_and(|t| t.outcome == "merged")),
        "ship-a-change has a `merged` terminal"
    );
}

/// What `boss dispatch` writes is what the schema requires, and nothing
/// a later hand adds is.
#[test]
fn the_schema_requires_the_dispatch_time_keys_only() {
    let run = bundled("agent-run");
    let required: Vec<&str> = run.metadata_schema["required"]
        .as_array()
        .expect("required is a list")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(
        required,
        vec!["packet", "step", "agent", "model", "budget_usd", "effort"]
    );
    for later in ["worktree", "host", "gate_run", "car", "spend_usd", "tokens"] {
        assert!(
            run.metadata_schema["properties"].get(later).is_some(),
            "{later} is declared"
        );
    }
}
