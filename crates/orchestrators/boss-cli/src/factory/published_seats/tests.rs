use super::*;
use boss_jobs::agents::AgentRow;
use serde_json::json;

mod launch;

/// The launchers' test table.
fn source_table() -> String {
    let path = boss_testing::repo_root()
        .join("crates/core/boss-testing/tests/fixtures/factory-seat-table.txt");
    std::fs::read_to_string(path).expect("factory seat table fixture")
}

fn rows(table: &str) -> Vec<Vec<&str>> {
    table
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|fields| fields.first().is_some_and(|name| !name.starts_with('#')))
        .collect()
}

/// The registry id of a table row's actor: itself, or `agent-<login>` when the
/// row spells it as a login name at a domain, which is how this company's
/// agents are registered.
fn agent_id(actor: &str) -> String {
    match actor.split_once('@') {
        Some((login, _)) => format!("agent-{login}"),
        None => actor.to_owned(),
    }
}

/// The registry those actors resolve in. The launcher checks the
/// interactive twin's registered alias before starting its seat.
fn roster(table: &str) -> Vec<AgentRow> {
    let domain = rows(table)
        .iter()
        .find_map(|row| row[2].split_once('@'))
        .map_or("algedonic.dev".to_owned(), |(_, domain)| domain.to_owned());
    rows(table)
        .iter()
        .map(|row| {
            let id = agent_id(row[2]);
            let login = id.trim_start_matches("agent-");
            AgentRow {
                aliases: vec![[login, &domain].join("@")],
                display_name: id.clone(),
                id,
                default_model: "example".into(),
                model_class: None,
                factory_rotation: false,
                role: None,
                department: None,
                hourly_budget_usd_micros: None,
                max_concurrent_runs: None,
                stations: vec![],
            }
        })
        .collect()
}

/// The first revision that says what `table` says.
fn first_revision(table: &str) -> Value {
    let id = |index: usize| format!("00000000-0000-4000-8000-{:012}", index + 1);
    let seats: Vec<Value> = rows(table)
        .iter()
        .enumerate()
        .map(|(index, row)| {
            json!({
                "id": id(index),
                "name": row[0],
                "agent": agent_id(row[2]),
                "cli": row[1],
                "pause_seconds": row[4].parse::<u64>().expect("a pause"),
                "pull": if row[6] == "next" { "next" } else { "manual" },
                "interactive_twin": (row[5] != "-").then_some(row[5]),
            })
        })
        .collect();
    json!({"revision": 1, "default_seat": id(0), "seats": seats})
}

fn receipt(document: &Value) -> Value {
    json!({
        "event_id": "00000000-0000-4000-8000-0000000000ff",
        "revision": document["revision"],
        "digest": crate::factory::sha256_hex(document.to_string().as_bytes()),
        "document": document,
    })
}

/// Read against a jobs API that answers these two reads and nothing else.
async fn read_from(published: (u16, String), agents: (u16, String)) -> Result<Published> {
    use axum::{Router, routing::get};
    let answer = |(status, body): (u16, String)| {
        get(move || async move { (StatusCode::from_u16(status).unwrap(), body) })
    };
    let app = Router::new()
        .route(PUBLISHED, answer(published))
        .route("/api/agents", answer(agents));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    read(&sor_client::machine_client()?, &base).await
}

fn agents_answer(table: &str) -> (u16, String) {
    let data = roster(table);
    (200, json!({"total": data.len(), "data": data}).to_string())
}

fn printed(answer: Result<Published>) -> String {
    match answer.expect("a readable revision") {
        Published::Table(table) => table,
        Published::Nothing => panic!("the revision is published"),
    }
}

/// An equivalent published revision prints the fixture table: every column a
/// seat script reads but the actor's spelling, which a revision holds as the
/// registry id. `compare-seats` judges the same pair.
#[tokio::test]
async fn the_first_revision_prints_the_source_table() {
    let source = source_table();
    let document = first_revision(&source);
    let answer = (200, receipt(&document).to_string());
    let table = printed(read_from(answer, agents_answer(&source)).await);
    let columns = |table: &str| -> Vec<Vec<String>> {
        rows(table)
            .into_iter()
            .map(|mut row| {
                // Column 8 absent and `login` are one answer to the loop.
                if row.get(7) == Some(&"login") {
                    row.pop();
                }
                let mut row: Vec<String> = row.into_iter().map(str::to_owned).collect();
                row[2] = agent_id(&row[2]);
                row
            })
            .collect()
    };
    assert_eq!(columns(&table), columns(&source));
    assert!(
        table.starts_with("# Factory seat revision 1, digest "),
        "{table}"
    );

    let agents = roster(&source);
    let revision = FactorySeatRevision::read(&document.to_string(), &agents).unwrap();
    assert_eq!(
        crate::factory::seat_parity::compare_tsv(&source, &revision, &agents).unwrap(),
        columns(&source).len()
    );
}

/// The first row is every reader's default, so the declared default leads
/// wherever the document holds it.
#[tokio::test]
async fn the_declared_default_is_the_first_row() {
    let source = source_table();
    let mut document = first_revision(&source);
    document["default_seat"] = document["seats"][2]["id"].clone();
    let answer = (200, receipt(&document).to_string());
    let table = printed(read_from(answer, agents_answer(&source)).await);
    let names: Vec<&str> = rows(&table).iter().map(|row| row[0]).collect();
    let held: Vec<&str> = rows(&source).iter().map(|row| row[0]).collect();
    assert_eq!(names, [held[2], held[0], held[1]]);
}

/// Only the door's own sentence says that nothing is published. An API older
/// than the route answers 404 too.
#[tokio::test]
async fn nothing_published_is_the_doors_own_answer() {
    let source = source_table();
    let said = json!({"reason": SeatDraftError::Unpublished.to_string()}).to_string();
    let answer = read_from((404, said.clone()), agents_answer(&source)).await;
    assert!(matches!(answer, Ok(Published::Nothing)), "{answer:?}");
    for (status, body) in [
        (404, String::new()),
        (404, json!({"reason": "not found"}).to_string()),
        (503, said.clone()),
        (200, said),
    ] {
        let answer = read_from((status, body.clone()), agents_answer(&source)).await;
        assert!(answer.is_err(), "{status} {body}: {answer:?}");
    }
}

/// Every failed read is an error, so it prints no table, and none repeats the
/// body it was refused with.
#[tokio::test]
async fn a_failed_or_invalid_read_is_never_a_table() {
    let source = source_table();
    let good = first_revision(&source);
    let ok = |document: &Value| (200, receipt(document).to_string());
    let edited = |edit: fn(&mut Value)| {
        let mut document = good.clone();
        edit(&mut document);
        document
    };
    let no_seats = edited(|d| d["seats"] = json!([]));
    let stranger = edited(|d| d["seats"][1]["agent"] = json!("agent-stranger"));
    let slow = edited(|d| d["seats"][0]["pause_seconds"] = json!(3601));
    let extra = edited(|d| d["seats"][0]["billing"] = json!("credits"));
    let mut altered = receipt(&good);
    altered["document"]["seats"][0]["pause_seconds"] = json!(61);
    let mut renumbered = receipt(&good);
    renumbered["revision"] = json!(2);
    let private = "PRIVATE-BODY";
    let agents = agents_answer(&source);
    let mut short: Value = serde_json::from_str(&agents.1).unwrap();
    short["total"] = json!(99);
    for (label, published, agents, says) in [
        ("no seats", ok(&no_seats), agents.clone(), "default"),
        ("stranger", ok(&stranger), agents.clone(), "executor"),
        ("pause", ok(&slow), agents.clone(), "pause_seconds"),
        ("extra field", ok(&extra), agents.clone(), "invalid"),
        (
            "altered",
            (200, altered.to_string()),
            agents.clone(),
            "digest",
        ),
        (
            "renumbered",
            (200, renumbered.to_string()),
            agents.clone(),
            "number",
        ),
        ("refused", (403, private.into()), agents.clone(), "403"),
        ("invalid", (409, private.into()), agents.clone(), "409"),
        ("not JSON", (200, private.into()), agents, "JSON"),
        ("no roster", ok(&good), (503, private.into()), "503"),
        ("part roster", ok(&good), (200, short.to_string()), "roster"),
    ] {
        let error = format!(
            "{:#}",
            read_from(published, agents)
                .await
                .expect_err(&format!("{label} prints no table"))
        );
        assert!(error.contains(says), "{label}: {error}");
        assert!(!error.contains(private), "{label}: {error}");
    }
}

/// A jobs API that cannot be reached is waited for as a rollout, then is an
/// error like any other.
#[tokio::test(start_paused = true)]
async fn a_dark_api_is_an_error_after_the_roll_wait() -> Result<()> {
    let http = sor_client::machine_client()?;
    let started = tokio::time::Instant::now();
    assert!(read(&http, "http://127.0.0.1:9").await.is_err());
    assert!(started.elapsed() >= crate::train::ROLL_WAIT.window);
    Ok(())
}

#[test]
fn an_executor_id_that_would_shift_a_column_is_refused() {
    let source = source_table();
    let mut agents = roster(&source);
    for id in ["agent codex", "agent#codex", "agent\tcodex"] {
        agents[0].id = id.into();
        let mut document = first_revision(&source);
        document["seats"][0]["agent"] = json!(id);
        let revision = FactorySeatRevision::read(&document.to_string(), &agents).unwrap();
        let error = table(&revision, "d").unwrap_err().to_string();
        assert!(error.contains("table column"), "{error}");
        assert!(!error.contains(id), "{error}");
    }
}

/// A CLI without this verb exits as clap does, which must not read as
/// "nothing is published".
#[test]
fn an_older_cli_never_says_that_nothing_is_published() {
    use clap::Parser;
    assert!(crate::Cli::try_parse_from(["boss", "factory", "seats"]).is_ok());
    let unknown = crate::Cli::try_parse_from(["boss", "factory", "no-such-verb"])
        .err()
        .expect("an unknown verb is refused");
    assert!(![0, 1, unknown.exit_code()].contains(&NOT_PUBLISHED_EXIT));
}
