use super::*;

const PACKET: &str = "318bd6d1-bebd-4afd-a773-f7b73eb35fa3";
const KEY: &str = "david_order_20261231T010000Z";

fn at(text: &str) -> DateTime<Utc> {
    instant(&json!(text)).unwrap()
}

fn now() -> DateTime<Utc> {
    at("2026-12-31T02:00:00Z")
}

fn value() -> Value {
    json!({"at": "2026-12-31T01:00:00Z", "by": "David", "seat": "codex-factory", "act": "stop",
           "text": "stop codex-factory"})
}

fn judged(key: &str, value: &Value) -> Result<Order> {
    Order::judge(PACKET, key, value, ("codex-factory", "stop"), now())
}

fn order() -> Order {
    judged(KEY, &value()).unwrap()
}

#[test]
fn an_order_is_judged_by_its_fields_and_never_by_its_prose() {
    assert_eq!(order().reference, format!("{PACKET}/{KEY}"));
    let with = |field: &str, new: Value| {
        let mut value = value();
        value[field] = new;
        value
    };
    for (key, value) in [
        ("coordinator_order_add_1", value()),
        // A note about David is not an order from David.
        ("david_direct_queue_latest", value()),
        (KEY, Value::Null),
        (KEY, json!("David: stop codex-factory now")),
        (KEY, with("seat", json!("claude-factory"))),
        (KEY, with("act", json!("start"))),
        (KEY, with("at", Value::Null)),
        (KEY, with("at", json!("2026-12-31T02:00:01Z"))),
    ] {
        let refused = judged(key, &value).unwrap_err().to_string();
        assert!(refused.starts_with("REFUSED"), "{key} {value}: {refused}");
    }
}

fn act(order: &str, at: &str) -> Value {
    json!({"order": order, "at": at})
}

#[test]
fn only_a_last_act_given_after_the_order_sends_the_reader_to_the_log() {
    let order = order();
    assert!(!order.needs_the_log(&Value::Null).unwrap());
    assert!(
        !order
            .needs_the_log(&act("x/david_y", "2026-12-31T00:59:59Z"))
            .unwrap()
    );
    assert!(
        order
            .needs_the_log(&act("x/david_y", "2026-12-31T01:30:00Z"))
            .unwrap()
    );
    assert!(order.needs_the_log(&act("x/david_y", "no time")).unwrap());
    // Its own order is used whatever time the act carries.
    let used = act(&order.reference, "2026-12-30T00:00:00Z");
    assert!(order.needs_the_log(&used).is_err());
}

#[test]
fn a_log_that_does_not_reach_back_to_the_order_is_unread() {
    let order = order();
    let events = |n: usize, oldest: &str, used: Option<usize>| -> Vec<Value> {
        (0..n)
            .map(|i| {
                let who = if used == Some(i) {
                    &order.reference
                } else {
                    "x/david_y"
                };
                json!({"at": if i == 0 { oldest } else { "2026-12-31T01:40:00Z" },
                       "payload": {"metadata": {"seat_act": act(who, "2026-12-31T01:30:00Z")}}})
            })
            .collect()
    };
    let read = |events: &[Value]| order.unused_in("s", events);
    let late = "2026-12-31T01:20:00Z";
    assert!(read(&events(3, late, None)).is_ok(), "a short log is whole");
    assert!(read(&events(EVENT_WINDOW, "2026-12-31T01:00:00Z", None)).is_ok());
    assert!(read(&events(EVENT_WINDOW, late, None)).is_err());
    assert!(read(&[]).is_err());
    assert!(
        read(&events(3, late, Some(1))).is_err(),
        "a later act hid it"
    );
}

#[test]
fn a_running_loop_must_have_said_that_it_reads_its_switch() {
    let beat = |at: Option<&str>, reads: Option<bool>| {
        let mut turn = json!({"seat": "codex-factory", "turn": 7, "phase": "start", "at": at});
        if let Some(reads) = reads {
            turn["reads_switch"] = json!(reads);
        }
        Observed::Read(Beat::read(&turn, "codex-factory").unwrap())
    };
    let judge = |beat: &Observed<Beat>| reads_its_switch("codex-factory", beat, now(), 5_400);
    let live = Some("2026-12-31T00:30:00Z");
    assert!(judge(&beat(live, Some(true))).is_ok());
    // The loop started at 00:30:00.
    for (beat, says) in [
        (beat(live, None), "does not read its switch"),
        (beat(live, Some(false)), "does not read its switch"),
        (
            beat(Some("2026-12-31T00:29:50Z"), Some(true)),
            "no beat since it started",
        ),
        (beat(None, Some(true)), "no beat since it started"),
        (Observed::Missing, "local beat is none"),
        (
            Observed::Unread("dark".into()),
            "local beat is unread (dark)",
        ),
    ] {
        let refused = judge(&beat).unwrap_err().to_string();
        assert!(
            refused.contains(says) && refused.contains("1h 30m"),
            "{refused}"
        );
    }
}

#[tokio::test]
async fn this_process_runs_under_itself_and_its_parent_and_not_under_its_child() {
    assert!(runs_under(std::process::id()).await.unwrap());
    assert!(
        runs_under(std::os::unix::process::parent_id())
            .await
            .unwrap()
    );
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let below = runs_under(child.id()).await;
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!below.unwrap());
}

#[test]
fn a_switch_is_written_whole_and_never_over_another() {
    let home = boss_testing::scratch_dir("seat-stop-switch");
    let path = seat_list::switch_path(&home, "codex-factory");
    write_switch(&path, &json!({"by": "first"})).unwrap();
    assert!(write_switch(&path, &json!({"by": "second"})).is_err());
    let held: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(held["by"], "first");
    let names = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
    assert_eq!(names, 1, "a draft was left behind");
}

/// CLAUDE.md 9a: the times this verb prints are the loop's own bounds.
#[test]
fn the_printed_bounds_are_the_loops() {
    let source =
        std::fs::read_to_string(boss_testing::repo_root().join("infra/dev/factory-loop.sh"))
            .unwrap();
    assert!(source.contains(&format!(
        "turn_timeout=${{FACTORY_TURN_TIMEOUT:-{TURN_SECONDS}}}\n"
    )));
    let rungs = source
        .lines()
        .find_map(|line| line.strip_prefix("backoff=(")?.strip_suffix(')'))
        .unwrap();
    let longest = rungs.split(' ').map(|s| s.parse::<u64>().unwrap()).max();
    assert_eq!(longest, Some(LONGEST_WAIT_SECONDS));
}
