//! `boss step ask-human` (backlog bf04cfca) — driven against the stub
//! the nomination tests use, whose merge door and assignee PUT apply the
//! way the server's do, so every read-back here is a real one.

use super::*;
use crate::steps::ask_human::{
    AskHumanArgs, DEFAULT_AFTER, MAX_FIELD_BYTES, addressee, ask_human, judge, not_an_agent,
    presentation,
};

/// The agents registry the stub serves: the dispatching agent and the
/// alias it signs as. `emp-david` is not in it, which is what a person is.
fn registry() -> Value {
    json!([{ "id": "agent-claude", "aliases": ["claude@algedonic.dev"] }])
}

async fn stub_with_agents(packets: Vec<Value>, rows: Option<Value>) -> Stub {
    let mut protocol =
        json!({"kind":"ship-a-change","version":7,"status":"active","steps":[{"title":"review"}]});
    if let Some(rows) = rows {
        protocol["release_actor_rows"] = rows;
    }
    stub_with_protocol(packets, protocol).await
}

fn owned(step: Value) -> Value {
    let mut p = held_packet(step);
    p["owner_id"] = json!("emp-david");
    p
}

fn args(who: Option<&str>) -> AskHumanArgs {
    AskHumanArgs {
        packet: "bd93d2be".into(),
        step: "build".into(),
        who: who.map(str::to_string),
        ask: Some("Decide question Q1 of the design.".into()),
        ask_file: None,
        why_person: Some("It sets company policy, which is the founder's call.".into()),
        why_person_file: None,
        action: None,
        after: None,
        after_file: None,
    }
}

fn stored(s: &Stub) -> Value {
    s.packets.lock().unwrap()[0]["steps"][1].clone()
}

#[test]
fn ask_human_is_a_step_verb_that_requires_an_ask_and_a_why() {
    let command = <StepAction as clap::Subcommand>::augment_subcommands(clap::Command::new("step"));
    let base = ["step", "ask-human", "bd93d2be", "--step", "review"];
    let full = [&base[..], &["--ask", "Decide Q1", "--why-person", "policy"]].concat();
    assert!(command.clone().try_get_matches_from(full).is_ok());
    let with_who = [
        &base[..],
        &[
            "--who",
            "emp-david",
            "--ask-file",
            "a.md",
            "--why-person",
            "p",
        ],
    ]
    .concat();
    assert!(command.clone().try_get_matches_from(with_who).is_ok());
    let no_why = [&base[..], &["--ask", "Decide Q1"]].concat();
    assert!(command.clone().try_get_matches_from(no_why).is_err());
    let both = [
        &base[..],
        &["--ask", "x", "--ask-file", "a.md", "--why-person", "p"],
    ]
    .concat();
    assert!(command.try_get_matches_from(both).is_err());
}

/// THE FINISH LINE'S FIRST CLAUSE: the person's own queue holds the
/// step, carrying an ask the protocol's reader (the one My Day mirrors)
/// accepts, written in ONE merge and then the assignee alone.
#[tokio::test]
async fn an_ask_puts_the_ready_step_in_the_persons_queue_with_its_ask() {
    let s = stub_with_agents(
        vec![owned(claimed("ready", Some(HELD_RUN)))],
        Some(registry()),
    )
    .await;
    let wire = Wire::at(s.base.clone(), named()).unwrap();
    ask_human(&wire, &args(Some("emp-david"))).await.unwrap();

    let writes = s.puts.lock().unwrap().clone();
    assert_eq!(writes.len(), 2, "{writes:#?}");
    assert!(writes[0].0.ends_with("/metadata"), "{writes:#?}");
    assert_eq!(
        writes[0].1.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["human_presentation", "nomination_requested"],
        "the ask writes the presentation and the nomination record, nothing else"
    );
    assert_eq!(writes[1].1, json!({"assignee_id": "emp-david"}));

    let step = stored(&s);
    assert_eq!(step["assignee_id"], "emp-david");
    assert_eq!(step["status"], "ready", "an ask writes no status");
    let read = boss_jobs::human_presentation::HumanPresentation::read(&step["metadata"]).unwrap();
    assert_eq!(read.ask, "Decide question Q1 of the design.");
    assert_eq!(
        read.why_person,
        "It sets company policy, which is the founder's call."
    );
    assert_eq!(read.after, DEFAULT_AFTER);
    let nomination = &step["metadata"]["nomination_requested"];
    assert_eq!(nomination["assignee_id"], "emp-david");
    assert_eq!(
        nomination["by"], "claude@algedonic.dev",
        "the ask is signed by the caller, never by the person"
    );
    assert_eq!(
        step["metadata"][boss_jobs::agent_runs::EDGE_KEY],
        HELD_RUN,
        "the run edge is kept"
    );
}

#[tokio::test]
async fn a_delivered_ask_can_be_retried_without_changing_its_receipt() {
    let s = stub_with_agents(vec![owned(claimed("ready", None))], Some(registry())).await;
    let wire = Wire::at(s.base.clone(), named()).unwrap();
    let request = args(Some("emp-david"));

    ask_human(&wire, &request).await.unwrap();
    let delivered = stored(&s);
    ask_human(&wire, &request).await.unwrap();

    assert_eq!(s.puts.lock().unwrap().len(), 2, "a delivered ask is a read");
    assert_eq!(
        stored(&s),
        delivered,
        "retain the original nomination receipt"
    );
}

#[tokio::test]
async fn the_packets_owner_is_asked_when_no_one_is_named() {
    let s = stub_with_agents(vec![owned(claimed("ready", None))], Some(registry())).await;
    let wire = Wire::at(s.base.clone(), named()).unwrap();
    ask_human(&wire, &args(None)).await.unwrap();
    assert_eq!(stored(&s)["assignee_id"], "emp-david");
    assert_eq!(
        addressee(&held_packet(claimed("ready", None)), None).unwrap_err(),
        "the packet names no owner — pass --who <employee id>"
    );
    assert!(addressee(&owned(claimed("ready", None)), Some("  ")).is_err());
}

/// AN AGENT IS NOT A PERSON: by id, by alias, by a machine spelling —
/// and a registry that cannot say who is an agent refuses, before any write.
#[tokio::test]
async fn an_agent_or_an_unreadable_registry_is_refused_before_any_write() {
    for (who, rows) in [
        ("agent-claude", Some(registry())),
        ("claude@algedonic.dev", Some(registry())),
        ("agent-unlisted", Some(registry())),
        ("automation:rule:x", Some(registry())),
        // Machine spellings no registry row lists. The door once kept its
        // own three-prefix copy of "machine-shaped" and these passed it as
        // people: review e887fdc9 B1 (2026-11-28) watched `--who
        // codex:gpt-5` report success into a queue no person reads.
        ("system", Some(registry())),
        ("codex:gpt-5", Some(registry())),
        ("claude:opus-5-5", Some(registry())),
        ("operator:unidentified", Some(registry())),
        ("bootstrap", Some(registry())),
        ("direct-shop", Some(registry())),
        ("emp-david", Some(json!([]))),
        ("emp-david", None),
    ] {
        let s = stub_with_agents(vec![owned(claimed("ready", None))], rows.clone()).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = ask_human(&wire, &args(Some(who))).await.unwrap_err();
        assert!(
            s.puts.lock().unwrap().is_empty(),
            "{who} / {rows:?} wrote: {err:#}"
        );
    }
    let partial = json!({"data": registry(), "total": 3});
    assert!(
        not_an_agent(&partial, "emp-david")
            .unwrap_err()
            .contains("1 of 3")
    );
    assert!(not_an_agent(&json!({"data": registry()}), "emp-david").is_ok());
    // ONE definition of machine-shaped (CLAUDE.md §9a): whatever the jobs
    // domain calls a machine, this door refuses as an addressee.
    let whole = json!({"data": registry()});
    for who in [
        "system",
        "systemd",
        "codex:gpt-5",
        "bootstrap",
        "direct-shop",
    ] {
        assert!(boss_jobs::owner_resolution::is_automation_shaped(who));
        assert!(
            not_an_agent(&whole, who).is_err(),
            "{who} passed the door as a person"
        );
    }
}

#[tokio::test]
async fn a_step_not_ready_is_refused_before_any_write() {
    for status in ["active", "pending", "completed", "skipped"] {
        let s = stub_with_agents(vec![owned(claimed(status, None))], Some(registry())).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        assert!(ask_human(&wire, &args(Some("emp-david"))).await.is_err());
        assert!(s.puts.lock().unwrap().is_empty(), "{status}");
    }
}

/// THE PROTOCOL'S ASK STANDS: a human_only row, or a step already
/// carrying a different presentation, is refused — never overwritten.
/// The same ask again is not a change, so a re-run after a failed PUT
/// goes through.
#[test]
fn a_protocol_ask_is_never_replaced() {
    let ask = crate::steps::ask_human::Ask {
        ask: "Decide Q1".into(),
        why_person: "policy".into(),
        action: "Open the step".into(),
        after: "it moves on".into(),
    };
    let value = presentation(&ask).unwrap();
    let packet = owned(claimed("ready", None));
    let mut step = claimed("ready", None);
    assert!(judge(&packet, &step, &value).is_ok());
    step["metadata"]["human_presentation"] = value.clone();
    assert!(judge(&packet, &step, &value).is_ok(), "the same ask again");
    step["metadata"]["human_presentation"]["ask"] = json!("the row's own ask");
    assert!(
        judge(&packet, &step, &value)
            .unwrap_err()
            .contains("already carries a different ask")
    );
    let mut human = claimed("ready", None);
    human["metadata"]["human_only"] = json!(true);
    assert!(
        judge(&packet, &human, &value)
            .unwrap_err()
            .contains("human_only")
    );
}

#[test]
fn an_empty_or_oversized_field_is_refused() {
    let ask = crate::steps::ask_human::Ask {
        ask: "Decide Q1".into(),
        why_person: "policy".into(),
        action: "Open the step".into(),
        after: "it moves on".into(),
    };
    assert!(presentation(&ask).is_ok());
    let blank = crate::steps::ask_human::Ask {
        why_person: "  ".into(),
        ..ask.clone()
    };
    assert!(presentation(&blank).unwrap_err().contains("--why-person"));
    let long = crate::steps::ask_human::Ask {
        ask: "x".repeat(MAX_FIELD_BYTES + 1),
        ..ask
    };
    assert!(presentation(&long).unwrap_err().contains("bytes"));
}

#[tokio::test]
async fn a_silent_noop_is_refused_by_the_readback() {
    let s = stub_with_agents(vec![owned(claimed("ready", None))], Some(registry())).await;
    s.drop_puts.store(true, std::sync::atomic::Ordering::SeqCst);
    let wire = Wire::at(s.base.clone(), named()).unwrap();
    let err = ask_human(&wire, &args(Some("emp-david")))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("readback"), "{err:#}");
}
