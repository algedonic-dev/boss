//! `boss seat stop` and `boss seat start` against a stub API, a stub tmux, a
//! stub launcher and a real process standing in for the seat's loop (design
//! d7d6420a D2 to D4, Q1). Each case reads what was written: the seat's
//! switch, and the packet it is recorded on.

use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::Method;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{Value, json};
use sha2::Digest;

const SEAT: &str = "codex-factory";
const SESSION: &str = "05b08868-0c1f-4aef-b453-dd5b765fa481";
const PACKET: &str = "318bd6d1-bebd-4afd-a773-f7b73eb35fa3";
const RUN: &str = "a28fd6f3-6e84-44e9-a1a6-c5fbe35bf92c";
const KEY: &str = "david_order_20261231T010000Z";
const START_KEY: &str = "david_order_20261231T013000Z";
/// The seat with no interactive twin, which carries the drain.
const DRAIN: &str = "claude-factory";

struct Api {
    session: Value,
    /// Every `seat_act` written, in order.
    acts: Vec<Value>,
    /// Refuse the write of this outcome.
    dark_at: Option<&'static str>,
    /// Where agent-claude, the caller, is seated.
    caller_at: &'static str,
}

struct Pod {
    home: PathBuf,
    base: String,
    api: Arc<Mutex<Api>>,
    seat_loop: Child,
}

impl Drop for Pod {
    fn drop(&mut self) {
        let _ = self.seat_loop.kill();
        let _ = self.seat_loop.wait();
    }
}

async fn answer(State(api): State<Arc<Mutex<Api>>>, req: Request) -> Response {
    let list = |rows: Vec<Value>| Json(json!({"total": rows.len(), "data": rows})).into_response();
    let (path, query) = (
        req.uri().path().to_owned(),
        req.uri().query().unwrap_or("").to_owned(),
    );
    if req.method() == Method::PATCH {
        assert_eq!(path, format!("/api/jobs/{SESSION}/metadata"));
        let body = axum::body::to_bytes(req.into_body(), 1 << 20)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&body).unwrap();
        let act = sent["seat_act"].clone();
        let mut api = api.lock().unwrap();
        if api.dark_at.is_some_and(|dark| act["outcome"] == dark) {
            return axum::http::StatusCode::FORBIDDEN.into_response();
        }
        api.session["metadata"]["seat_act"] = act.clone();
        api.acts.push(act);
        return Json(json!({})).into_response();
    }
    assert_eq!(req.method(), Method::GET, "{path}");
    let session = api.lock().unwrap().session.clone();
    let caller_at = api.lock().unwrap().caller_at;
    if path == "/api/factory-seats/published" {
        let document = json!({"revision": 2, "default_seat": "b42ac695-bd52-4187-a5f5-5d98ffcbbba4",
            "seats": [{"agent": "agent-codex", "cli": "codex", "name": SEAT, "pause_seconds": 60,
                       "id": "b42ac695-bd52-4187-a5f5-5d98ffcbbba4", "interactive_twin": "codex",
                       "pull": "manual"},
                      {"agent": "agent-claude", "cli": "claude", "name": DRAIN, "pause_seconds": 600,
                       "id": "d9d9afbf-9c61-402a-9ee7-c650a9076e3c", "interactive_twin": null,
                       "pull": "manual"}]});
        let digest = hex::encode(sha2::Sha256::digest(document.to_string()));
        return Json(json!({"revision": 2, "digest": digest, "document": document}))
            .into_response();
    }
    match path.as_str() {
        "/api/agents" => list(vec![
            json!({"id": "agent-codex", "aliases": ["codex@algedonic.dev"],
            "default_model": "gpt-6.1-sol", "department": "it", "display_name": "Codex",
            "factory_rotation": true, "hourly_budget_usd_micros": null, "max_concurrent_runs": 6,
            "model_class": "gpt", "role": "platform-admin", "stations": ["engineering"]}),
            json!({"id": "agent-claude", "aliases": [], "default_model": "claude-opus-5-6",
            "department": "it", "display_name": "Claude", "factory_rotation": true,
            "hourly_budget_usd_micros": null, "max_concurrent_runs": 3, "model_class": "claude",
            "role": "platform-admin", "stations": [caller_at]}),
        ]),
        "/api/jobs" if query.contains("kind=work-session") => list(vec![session]),
        "/api/jobs" if query.contains("agent-codex") => {
            assert!(
                query.contains("kind=agent-run") && query.contains("status=open"),
                "{query}"
            );
            list(vec![
                json!({"id": RUN, "metadata": {"agent": "agent-codex"}}),
            ])
        }
        "/api/jobs" => list(vec![]),
        p if p == format!("/api/jobs/{SESSION}") => Json(session).into_response(),
        // A short id answers with the whole packet, as the door does.
        "/api/jobs/318bd6d1" => Json(json!({"id": PACKET, "metadata": {
            KEY: {"at": "2026-12-31T01:00:00Z", "seat": SEAT, "act": "stop"},
            START_KEY: {"at": "2026-12-31T01:30:00Z", "seat": SEAT, "act": "start"}}}))
        .into_response(),
        _ => panic!("unexpected read {path}?{query}"),
    }
}

impl Pod {
    /// A pod whose seat runs, on a loop that reads its switch.
    async fn new(name: &str) -> Self {
        let home = boss_testing::scratch_dir(&format!("seat-stop-{name}"));
        let api = Arc::new(Mutex::new(Api {
            session: json!({"id": SESSION, "status": "open", "opened_at": "2026-12-30T05:55:15Z",
                "metadata": {"actor": "agent-codex",
                             "factory_turn": {"seat": SEAT, "turn": 7, "phase": "start"}}}),
            acts: Vec::new(),
            dark_at: None,
            caller_at: "algedonic",
        }));
        let app = Router::new().fallback(answer).with_state(Arc::clone(&api));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::create_dir_all(home.join("token")).unwrap();
        std::fs::write(home.join("token/current"), "synthetic-seat-stop-fixture").unwrap();
        let pod = Self {
            home,
            base,
            api,
            seat_loop: Command::new("sleep").arg("120").spawn().unwrap(),
        };
        pod.beat(json!(true));
        pod.pane(pod.seat_loop.id());
        pod
    }

    fn beat(&self, reads_switch: Value) {
        let state = self.home.join(".local/state/boss");
        std::fs::create_dir_all(&state).unwrap();
        let beat = json!({"factory_turn": {"seat": SEAT, "turn": 7, "phase": "start",
            "at": chrono::Utc::now().to_rfc3339(), "reads_switch": reads_switch}});
        std::fs::write(state.join("factory-loop.log.beat.json"), beat.to_string()).unwrap();
    }

    /// Like the live tmux to a client outside it, this one writes a control
    /// character in the format as `_`.
    fn pane(&self, pid: u32) {
        let root = self.home.display();
        boss_testing::write_exec(
            &self.home.join("bin/tmux"),
            &format!(
                "#!/bin/bash\ncase $1 in\nlist-sessions) echo {SEAT};;\nlist-panes)\n  \
                 line=${{5//'#{{pane_dead}}'/0}}; line=${{line//'#{{pane_pid}}'/{pid}}}\n  \
                 line=${{line//'#{{pane_start_command}}'/{root}/boss/infra/dev/factory-loop.sh}}\n  \
                 printf '%s\\n' \"${{line//[[:cntrl:]]/_}}\";;\n*) exit 99;;\nesac\n"
            ),
        );
    }

    fn down(&self) {
        boss_testing::write_exec(
            &self.home.join("bin/tmux"),
            "#!/bin/bash\n[ \"$1\" = list-sessions ] && echo dev\n",
        );
    }

    async fn boss(&self, args: &[&str]) -> (bool, String) {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_boss"))
            .current_dir(&self.home)
            .env_clear()
            .env("PATH", format!("{}/bin:/usr/bin:/bin", self.home.display()))
            .env("HOME", &self.home)
            .env("BOSS_DEV_ROOT", &self.home)
            .env("BOSS_JOBS_URL", &self.base)
            .env("BOSS_ACTOR", "agent-claude")
            .env("BOSS_MACHINE_TOKEN_DIR", self.home.join("token"))
            .env("BOSS_MACHINE_TOKEN_HOSTS", "127.0.0.1")
            .env("BOSS_SOR_ENV", self.home.join("absent-sor.env"))
            .args(args)
            .output()
            .await
            .unwrap();
        let said = [out.stdout, out.stderr].map(|s| String::from_utf8_lossy(&s).into_owned());
        (out.status.success(), said.concat())
    }

    async fn stop(&self) -> (bool, String) {
        let order = format!("318bd6d1/{KEY}");
        self.boss(&[
            "seat",
            "stop",
            SEAT,
            "--order",
            &order,
            "--why",
            "the login is out",
        ])
        .await
    }

    /// A launcher that keeps its arguments and whether the switch stood, and
    /// answers `line`.
    fn launcher(&self, line: &str) {
        let dir = self.home.join("boss/infra/dev");
        std::fs::create_dir_all(&dir).unwrap();
        let (log, off) = (self.home.join("launched"), self.switch_path());
        let launcher = boss_testing::repo_root().join("infra/dev/dev-session.sh");
        boss_testing::write_exec(
            &dir.join("dev-session.sh"),
            &format!(
                "#!/bin/bash\nif [ \"$#:${{1:-}}:${{2:-}}\" = '2:--detached:--seat-start-check' ]; then\n\
                 exec /bin/bash '{}' \"$@\"\nfi\n\
                 echo \"$* $([ -e '{}' ] && echo off || echo wanted)\" >>'{}'\n\
                 echo '{line}'\n",
                launcher.display(),
                off.display(),
                log.display()
            ),
        );
    }

    fn launches(&self) -> String {
        std::fs::read_to_string(self.home.join("launched")).unwrap_or_default()
    }

    async fn start(&self, seat: &str, order: Option<&str>) -> (bool, String) {
        let order = order.map(|key| format!("318bd6d1/{key}"));
        let mut args = vec!["seat", "start", seat, "--why", "the login is back"];
        args.extend(order.iter().flat_map(|order| ["--order", order.as_str()]));
        self.boss(&args).await
    }

    async fn not_started(&self, seat: &str, order: Option<&str>, says: &str) {
        let switch = self.switch();
        let (ok, said) = self.start(seat, order).await;
        assert!(!ok && said.contains(says), "wanted {says:?}: {said}");
        assert_eq!(self.launches(), "", "{said}");
        assert_eq!(self.switch(), switch, "{said}");
        assert_eq!(self.outcomes(), Vec::<String>::new(), "{said}");
    }

    fn switch_path(&self) -> PathBuf {
        self.home.join(".config/boss/seat-off").join(SEAT)
    }

    fn switch_off(&self) -> Value {
        let switch = json!({"at": "2026-12-31T01:10:00Z", "by": "agent-claude", "why": "tired"});
        std::fs::create_dir_all(self.switch_path().parent().unwrap()).unwrap();
        std::fs::write(self.switch_path(), switch.to_string()).unwrap();
        switch
    }

    fn switch(&self) -> Option<Value> {
        let bytes = std::fs::read(self.switch_path()).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    fn outcomes(&self) -> Vec<String> {
        let api = self.api.lock().unwrap();
        let text = |act: &Value| act["outcome"].as_str().unwrap().to_owned();
        api.acts.iter().map(text).collect()
    }

    async fn refused(&self, says: &str) {
        let (ok, said) = self.stop().await;
        assert!(!ok && said.contains(says), "wanted {says:?}: {said}");
        assert_eq!(self.switch(), None, "{said}");
        assert_eq!(self.outcomes(), Vec::<String>::new(), "{said}");
    }
}

#[tokio::test]
async fn a_running_seat_is_asked_to_stop_and_the_act_is_recorded_before_and_after() {
    let mut pod = Pod::new("running").await;
    let (ok, said) = pod.stop().await;
    assert!(ok, "{said}");
    assert!(said.contains("codex-factory requested"), "{said}");
    assert!(
        said.contains("7200 s, then the wait after it, 60 s"),
        "{said}"
    );
    assert!(said.contains(RUN), "{said}");
    let reference = format!("{PACKET}/{KEY}");
    let switch = pod.switch().expect("the switch the loop reads");
    assert_eq!(switch["by"], "agent-claude");
    assert_eq!(switch["why"], "the login is out");
    assert_eq!(switch["order"], reference);
    assert_eq!(pod.outcomes(), ["writing", "requested"]);
    let act = pod.api.lock().unwrap().acts[1].clone();
    assert_eq!(act["order"], reference);
    assert_eq!(act["runs_held"], json!([RUN]));
    assert_eq!(act["saw"]["state"], "running");
    assert_eq!(act["seat"], SEAT);
    assert_eq!(act["act"], "stop");
    // No signal: the loop is still there, and the list says what it waits for.
    assert!(pod.seat_loop.try_wait().unwrap().is_none());
    let (_, listed) = pod.boss(&["seat", "list"]).await;
    assert!(
        listed.contains("  stopping  running, between-turns"),
        "{listed}"
    );
}

#[tokio::test]
async fn a_seat_that_is_down_is_switched_off_at_once() {
    let pod = Pod::new("down").await;
    pod.down();
    let (ok, said) = pod.stop().await;
    assert!(ok && said.contains("codex-factory off"), "{said}");
    assert!(pod.switch().is_some());
    assert_eq!(pod.outcomes(), ["writing", "off"]);
}

/// The control for each refusal is the first test: the same pod, stopped.
#[tokio::test]
async fn what_a_switch_would_not_stop_is_refused_with_nothing_written() {
    let pod = Pod::new("refused").await;
    pod.beat(Value::Null);
    pod.refused("does not read its switch").await;
    pod.beat(json!(true));
    // The caller's own parent is the seat's loop.
    pod.pane(std::process::id());
    pod.refused("nobody stops the seat they run in").await;
    pod.pane(pod.seat_loop.id());
    pod.api.lock().unwrap().session["metadata"]["seat_act"] =
        json!({"order": format!("{PACKET}/{KEY}"), "at": "2026-12-31T01:10:00Z"});
    pod.refused("An order is used once").await;
}

/// An act that cannot be recorded first is not done.
#[tokio::test]
async fn a_dark_record_stops_the_act_and_a_lost_outcome_is_said() {
    let pod = Pod::new("dark").await;
    pod.api.lock().unwrap().dark_at = Some("writing");
    pod.refused("the switch was not written").await;
    pod.api.lock().unwrap().dark_at = Some("requested");
    let (ok, said) = pod.stop().await;
    assert!(!ok && said.contains("the switch IS written"), "{said}");
    assert!(pod.switch().is_some());
    assert_eq!(pod.outcomes(), ["writing"]);
}

const STARTED: &str = "seat codex-factory: started codex-factory 42";

#[tokio::test]
async fn an_old_launcher_refuses_before_the_switch_or_order_is_touched() {
    let pod = Pod::new("start-old-launcher").await;
    pod.down();
    pod.api.lock().unwrap().caller_at = "engineering";
    pod.switch_off();
    let dir = pod.home.join("boss/infra/dev");
    std::fs::create_dir_all(&dir).unwrap();
    boss_testing::write_exec(
        &dir.join("dev-session.sh"),
        "#!/bin/bash\nprintf '%s\\n' 'seat-specific launch is unavailable' >&2\nexit 64\n",
    );
    pod.not_started(SEAT, Some(START_KEY), "does not support starting one seat")
        .await;
    pod.launcher(STARTED);
    let (ok, said) = pod.start(SEAT, Some(START_KEY)).await;
    assert!(ok, "the same order is still available: {said}");
}

#[tokio::test]
async fn the_company_seat_starts_a_seat_that_is_down_with_no_order() {
    let pod = Pod::new("start").await;
    pod.down();
    pod.launcher(STARTED);
    let (ok, said) = pod.start(SEAT, None).await;
    assert!(ok && said.contains("codex-factory started"), "{said}");
    assert_eq!(pod.launches(), "--detached --only codex-factory wanted\n");
    assert_eq!(pod.outcomes(), ["writing", "started"]);
    let act = pod.api.lock().unwrap().acts[1].clone();
    assert_eq!(act["act"], "start");
    assert_eq!(act["by"], "agent-claude");
    assert_eq!(act["order"], Value::Null);
    assert_eq!(act["said"], STARTED);
    assert_eq!(act["saw"]["state"], "down");
}

/// The control for each refusal is the test above: the same pod, started.
#[tokio::test]
async fn a_start_nobody_may_make_launches_nothing_and_writes_nothing() {
    let pod = Pod::new("start-refused").await;
    pod.launcher(STARTED);
    pod.not_started(SEAT, None, "already running").await;
    pod.down();
    pod.api.lock().unwrap().caller_at = "engineering";
    pod.not_started(SEAT, None, "is not the agent seated at algedonic")
        .await;
    pod.api.lock().unwrap().caller_at = "algedonic";
    pod.switch_off();
    pod.not_started(SEAT, None, "is switched off by agent-claude")
        .await;
    // An order to stop the seat is no order to start it.
    pod.not_started(SEAT, Some(KEY), "does not order this act")
        .await;
    pod.not_started(DRAIN, None, "drain-seat").await;
    std::fs::write(pod.home.join("drain-seat"), "conductor\n").unwrap();
    pod.not_started(DRAIN, None, "left the drain in tmux `dev`")
        .await;
    std::fs::write(pod.home.join("drain-seat"), "claude-factory\n").unwrap();
    pod.not_started(DRAIN, None, "the seat that carries the drain")
        .await;
    pod.api.lock().unwrap().dark_at = Some("writing");
    pod.not_started(SEAT, Some(START_KEY), "nothing was started")
        .await;
}

#[tokio::test]
async fn an_ordered_start_clears_the_switch_only_when_the_seat_started() {
    let pod = Pod::new("start-off").await;
    pod.down();
    // Seated below the company: the order is what allows it.
    pod.api.lock().unwrap().caller_at = "engineering";
    let switch = pod.switch_off();
    pod.launcher("seat codex-factory: not started - codex is not logged in for this seat");
    let (ok, said) = pod.start(SEAT, Some(START_KEY)).await;
    assert!(!ok && said.contains("not logged in"), "{said}");
    assert_eq!(pod.switch(), Some(switch.clone()), "{said}");
    assert_eq!(pod.outcomes(), ["writing", "not_started"]);

    // That act used the order.
    let (ok, said) = pod.start(SEAT, Some(START_KEY)).await;
    assert!(!ok && said.contains("An order is used once"), "{said}");

    pod.api.lock().unwrap().session["metadata"]["seat_act"] = Value::Null;
    pod.launcher(STARTED);
    let (ok, said) = pod.start(SEAT, Some(START_KEY)).await;
    assert!(ok, "{said}");
    assert_eq!(pod.switch(), None);
    // The boot saw no switch either time, so it judged the seat itself.
    assert_eq!(
        pod.launches(),
        "--detached --only codex-factory wanted\n".repeat(2)
    );
    let act = pod.api.lock().unwrap().acts.last().unwrap().clone();
    assert_eq!(act["order"], format!("{PACKET}/{START_KEY}"));
    assert_eq!(act["cleared_switch"], switch.to_string());
}
