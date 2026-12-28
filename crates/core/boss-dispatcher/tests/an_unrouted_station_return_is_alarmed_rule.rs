//! The `an-unrouted-station-return-is-alarmed` rule (design ac03ddee
//! position 3, backlog aae79d4d build point 2: an outcome with no rule
//! "leaves the packet standing at the parent with a named wait and an
//! alarm, never dropped and never routed by a default").
//!
//! The named wait landed first (car 84e31fec: `held_for_parent_route` on
//! the returned terminal), and nothing read it. The pop event already
//! records the parent's decision, so the alarm is this rule and no new
//! write in the return transaction.
//!
//! Every payload below is built by `FramePopped::event`, the door the
//! return transaction records through, so a renamed field or variant
//! reds this file rather than silently retiring the alarm.

use boss_core::actor::ActorId;
use boss_core::job::{JobId, StepId};
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_dispatcher::rules::expr::{NoHelpers, Value};
use boss_dispatcher::rules::handler::{Handler, InvocationContext};
use boss_dispatcher::rules::jobs_spawn::JobsSpawn;
use boss_dispatcher::rules::registry::match_event;
use boss_jobs::alarm_items::ALARM_LANES;
use boss_jobs::events::{STATION_FRAME_POPPED, STATION_FRAME_PUSHED};
use boss_jobs::station_frames::{FrameParentRoute, FramePopped};
use boss_jobs::station_routes::ReturnRoute;
use boss_jobs::{InMemoryJobs, JobFilter, JobsRepository};
use std::sync::Arc;
use uuid::Uuid;

mod common;

const RULE: &str = "an-unrouted-station-return-is-alarmed";
const PARENT: &str = "4c5ddf6c-b8ed-4776-98d9-2f99553317c5";
const PUBLICATION: Uuid = Uuid::from_u128(0x77);
const FRAME: Uuid = Uuid::from_u128(0x7);

/// One recorded return: the topic and payload the dispatcher receives.
fn pop(destination: Option<ReturnRoute>) -> (String, serde_json::Value) {
    let event = FramePopped {
        job_id: JobId::from_uuid(Uuid::from_u128(1)),
        frame_id: FRAME,
        terminal_step_id: StepId::from_uuid(Uuid::from_u128(2)),
        outcome: "refused".into(),
        parent_route: destination.map(|destination| FrameParentRoute {
            parent: PARENT.into(),
            publication: PUBLICATION,
            version: 3,
            destination,
        }),
    }
    .event(&EventStamp::new("jobs", ActorId::Human("emp-cto".into())))
    .expect("a pop serializes");
    (event.kind.to_string(), event.payload)
}

/// The args of each spawn the rule asks for. A rule that cannot evaluate
/// a payload is SKIPPED, which would hide an alarm, so none may be.
fn spawns(topic: &str, payload: &serde_json::Value) -> Vec<Vec<(String, Value)>> {
    let outcome = match_event(&common::authored_rule(RULE), topic, payload, &NoHelpers);
    assert!(
        outcome.skipped.is_empty(),
        "the rule must evaluate, not skip: {:?}",
        outcome.skipped
    );
    outcome
        .matched
        .iter()
        .map(|hit| {
            assert_eq!(hit.invocations.len(), 1);
            assert_eq!(hit.invocations[0].handler, "jobs.spawn");
            hit.invocations[0].args.clone()
        })
        .collect()
}

#[test]
fn an_unrouted_return_files_one_critical_alarm_naming_the_outcome_and_its_parent() {
    let (topic, payload) = pop(Some(ReturnRoute::Unrouted));
    assert_eq!(topic, STATION_FRAME_POPPED);
    let fired = spawns(&topic, &payload);
    assert_eq!(fired.len(), 1, "one unrouted return, one alarm");
    let get = |name: &str| {
        fired[0]
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| panic!("arg {name} missing: {:?}", fired[0]))
    };
    let job = JobId::from_uuid(Uuid::from_u128(1)).to_string();
    let step = StepId::from_uuid(Uuid::from_u128(2)).to_string();
    for (name, expected) in [
        ("kind", "backlog-item"),
        ("priority", "critical"),
        ("subject_kind", "custom"),
        ("subject", job.as_str()),
        ("metadata.job_id", job.as_str()),
        ("metadata.step_id", step.as_str()),
        ("metadata.returned_outcome", "refused"),
        ("metadata.parent_station", PARENT),
        ("metadata.frame_id", &FRAME.to_string()),
        ("metadata.publication", &PUBLICATION.to_string()),
        // A redelivered pop must name the SAME item: the frame pops once,
        // so its id is the spawn's identity.
        ("id_from", &FRAME.to_string()),
    ] {
        assert_eq!(get(name), Value::String(expected.into()), "{name}");
    }
    assert_eq!(get("metadata.route_version"), Value::Int(3));

    // The lane is what makes it an alarm with a reader: the seat rule
    // nominates on it, and the backlog counts set it apart by it.
    let Value::String(lane) = get("metadata.input_channel") else {
        panic!("the lane is a string");
    };
    assert!(ALARM_LANES.iter().any(|alarm| alarm.label() == lane));
}

/// The rule said `urgent` until its version 2 (backlog 9ca42fe5, design
/// 67f17da0 D4). The jobs API stores the band's name as the number that
/// word migrated to, so the item waits where it did; and a pop delivered
/// to both versions is one item, which the door would refuse as a
/// different packet were the two priorities not one.
///
/// THE WHOLE ITEM IS SENT, metadata and all, through the real create door.
/// Until version 3 the rule named the outcome `outcome`, and that door
/// refuses a packet admitted with one (570e72bd), so the alarm could never
/// file (backlog 6c394e59).
#[tokio::test]
async fn the_whole_alarm_is_admitted_at_the_number_urgent_was() {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = boss_testing::RecordingEventBus::new();
    let app = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
        jobs.clone(),
        bus.clone(),
        DomainPublisher::new(bus, "jobs"),
        Arc::new(
            boss_policy_client::FakePolicyClient::builder()
                .allow(
                    "platform-admin",
                    boss_policy_client::Action::Create,
                    boss_policy_client::Resource::job(),
                    boss_policy_client::Scope::All,
                )
                .build(),
        ),
        Arc::new(boss_clock_client::WallClockClient),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (topic, payload) = pop(Some(ReturnRoute::Unrouted));
    let filed = spawns(&topic, &payload).remove(0);
    let mut version_1 = filed.clone();
    for (name, value) in &mut version_1 {
        if name == "priority" {
            *value = Value::String("urgent".into());
        }
    }
    let spawn = JobsSpawn::new(base);
    let ctx = InvocationContext {
        event_timestamp: None,
        rule_name: RULE.into(),
        triggering_event_id: "the-pop".into(),
        triggering_topic: topic,
        event_payload: payload,
    };
    for args in [&filed, &version_1, &filed] {
        spawn.invoke(args, &ctx).await.expect("the door takes it");
    }
    let (items, total) = jobs.list_jobs(&JobFilter::default(), 10, 0).await.unwrap();
    assert_eq!(total, 1);
    assert_eq!(items[0].priority.number(), 800);
    assert_eq!(items[0].metadata["returned_outcome"], "refused");
}

/// The create door refuses every packet admitted with an `outcome`, so a
/// rule that spawns one files nothing, and says so only in a dead letter.
#[test]
fn no_rule_opens_a_packet_with_an_outcome() {
    let rules = boss_testing::repo_root().join("infra/dispatcher/rules");
    let (mut read, mut wrong) = (0, Vec::new());
    for file in std::fs::read_dir(&rules).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|x| x != "toml") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        read += usize::from(text.contains("\"metadata."));
        wrong.extend(
            text.lines()
                .filter(|line| !line.trim_start().starts_with('#'))
                .filter(|line| line.contains("\"metadata.outcome\""))
                .map(|_| path.display().to_string()),
        );
    }
    assert!(
        read > 10,
        "only {read} rules with packet metadata were read"
    );
    assert!(wrong.is_empty(), "name it another key: {wrong:?}");
}

/// The returns that are NOT the stranded case: a route to a sibling, a
/// route out to the enclosing station, and a return under a parent that
/// has published no routes, whose payload carries no `parent_route` at
/// all. That last one is every return until a parent adopts routing.
#[test]
fn a_routed_return_or_a_parent_without_routes_files_nothing() {
    for (what, destination) in [
        (
            "a route to a sibling",
            Some(ReturnRoute::Child {
                station: "routed-sibling".into(),
            }),
        ),
        (
            "a route to the enclosing station",
            Some(ReturnRoute::ReturnToEnclosingStation {
                returns_as: "tested".into(),
            }),
        ),
        ("a parent with no published routes", None),
    ] {
        let (topic, payload) = pop(destination);
        assert!(spawns(&topic, &payload).is_empty(), "{what} is no alarm");
    }
}

#[test]
fn no_other_topic_wakes_it() {
    let (_, payload) = pop(Some(ReturnRoute::Unrouted));
    for topic in [STATION_FRAME_PUSHED, "jobs.step.updated", "jobs.job.closed"] {
        assert!(spawns(topic, &payload).is_empty(), "{topic}");
    }
}
