use std::path::Path;

use anyhow::{Context, Result, bail};
use boss_jobs::rule_lineage::OperatingRuleLineage;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::steps::Wire;

pub(crate) mod drift;
pub(crate) mod seat_limit;

fn show_path(name: &str, before: Option<i32>) -> String {
    let name = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC);
    match before {
        Some(version) => format!("/api/rules/{name}?before={version}"),
        None => format!("/api/rules/{name}"),
    }
}

pub(crate) async fn show(name: &str, before: Option<i32>) -> Result<()> {
    let lineage = read_lineage(&Wire::live()?, name, before).await?;
    println!("{}", serde_json::to_string_pretty(&lineage)?);
    Ok(())
}

async fn read_lineage(
    wire: &Wire,
    name: &str,
    before: Option<i32>,
) -> Result<OperatingRuleLineage> {
    let reading = wire
        .call(Method::GET, &show_path(name, before), None)
        .await?
        .context("operating-rule lineage response is missing")?;
    serde_json::from_value(reading).context("invalid operating-rule lineage response")
}

pub(crate) fn positive_version(value: &str) -> Result<i32, String> {
    value
        .strip_prefix(['v', 'V'])
        .unwrap_or(value)
        .parse::<i32>()
        .ok()
        .filter(|version| *version > 0)
        .ok_or_else(|| format!("expected a positive version such as v3, got {value:?}"))
}

fn write_path(name: &str, action: &str) -> Result<String> {
    // The URL parser treats even percent-encoded dot segments as navigation.
    if name.trim().is_empty() || matches!(name, "." | "..") {
        bail!("invalid operating rule name {name:?}");
    }
    Ok(format!("{}/{action}", show_path(name, None)))
}

pub(crate) async fn publish(name: &str, path: &Path, dry_run: bool) -> Result<()> {
    println!("{}", publish_on(&Wire::live()?, name, path, dry_run).await?);
    Ok(())
}

#[derive(Deserialize)]
struct Validation {
    ok: bool,
    problems: Vec<String>,
}

async fn publish_on(wire: &Wire, name: &str, path: &Path, dry_run: bool) -> Result<String> {
    let text = tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("reading {}", path.display()))?;
    let table: toml::Table =
        toml::from_str(&text).with_context(|| format!("parsing {} as TOML", path.display()))?;
    let row = serde_json::to_value(table)?;
    if row["name"].as_str() != Some(name) {
        bail!("{} must declare name = {name:?}", path.display());
    }
    if dry_run {
        let reply = wire
            .call(Method::POST, "/api/rules/_validate", Some(row))
            .await?
            .context("operating-rule validation response is missing")?;
        let validation: Validation =
            serde_json::from_value(reply).context("invalid operating-rule validation response")?;
        if !validation.ok || !validation.problems.is_empty() {
            bail!(
                "operating-rule validation failed: {}",
                validation.problems.join("\n")
            );
        }
        return Ok(format!(
            "boss rule: {name} passes the validator (dry run). Version, hold and identity are checked at publish."
        ));
    }

    // The write door makes the policy, held-kind and version decisions.
    let version = row["version"]
        .as_i64()
        .with_context(|| format!("{} must declare an integer version", path.display()))?;
    let path = write_path(name, "publish")?;
    write_on(wire, &path, row, name, version).await?;
    Ok(format!("boss rule: published {name} v{version}"))
}

pub(crate) async fn revert(
    name: &str,
    to: i32,
    over: i32,
    why: Option<String>,
    why_file: Option<&Path>,
) -> Result<()> {
    println!(
        "{}",
        revert_on(&Wire::live()?, name, to, over, why, why_file).await?
    );
    Ok(())
}

async fn revert_on(
    wire: &Wire,
    name: &str,
    to: i32,
    over: i32,
    why: Option<String>,
    why_file: Option<&Path>,
) -> Result<String> {
    let path = write_path(name, "revert")?;
    let why = crate::prose::text_or_file("--why", "--why-file", why, why_file)?;
    // The write checks this baseline under its lineage lock. A conflict stays
    // visible to the operator who judged the revert against that version.
    let body = json!({ "to": to, "over": over, "why": why });
    let version = i64::from(over) + 1;
    write_on(wire, &path, body, name, version).await?;
    Ok(format!("boss rule: reverted {name} to v{to} as v{version}"))
}

async fn write_on(wire: &Wire, path: &str, body: Value, name: &str, version: i64) -> Result<()> {
    let reply = wire.call(Method::POST, path, Some(body)).await?;
    if !reply.is_some_and(|row| {
        row["name"].as_str() == Some(name)
            && row["version"].as_i64() == Some(version)
            && row["status"].as_str() == Some("active")
    }) {
        bail!(
            "the response did not confirm {name} v{version}; inspect its lineage before retrying"
        );
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use clap::Parser;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    pub(crate) type Exchange = (Method, &'static str, Value, StatusCode, Value);

    pub(crate) async fn serve(
        exchanges: impl Into<VecDeque<Exchange>>,
    ) -> (Wire, Arc<Mutex<VecDeque<Exchange>>>) {
        let exchanges = Arc::new(Mutex::new(exchanges.into()));
        let pending = exchanges.clone();
        let app = axum::Router::new().fallback(move |request: Request| {
            let pending = pending.clone();
            async move {
                let (method, path, body, status, response) = pending
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected request to the registry door");
                assert_eq!(request.method(), &method);
                if path.contains('?') {
                    assert_eq!(request.uri().path_and_query().unwrap().as_str(), path);
                } else {
                    assert_eq!(request.uri().path(), path);
                }
                assert!(
                    request.headers()["x-boss-user"]
                        .to_str()
                        .unwrap()
                        .contains("agent-codex")
                );
                let bytes = to_bytes(request.into_body(), 16 * 1024).await.unwrap();
                let received: Value = if bytes.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&bytes).unwrap()
                };
                assert_eq!(received, body);
                (status, axum::Json(response))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let caller = crate::identity::Caller {
            id: "agent-codex".into(),
            source: crate::identity::Source::Env,
        };
        (Wire::at(base, Some(caller)).unwrap(), exchanges)
    }

    fn authored_file() -> (std::path::PathBuf, Value) {
        let file = boss_testing::scratch_dir("boss-cli-rule-publish").join("demo.toml");
        boss_testing::write_file(
            &file,
            r#"
name = "demo"
version = 5
reader = "factory-loop"
kind = "seat-limit-wordings"
owner_station = "operations"
why = "Include the new wording"
[value]
example = ["first", "second"]
"#,
        );
        let row = json!({
            "name": "demo", "version": 5, "reader": "factory-loop",
            "kind": "seat-limit-wordings", "owner_station": "operations",
            "why": "Include the new wording", "value": {"example": ["first", "second"]}
        });
        (file, row)
    }

    #[test]
    fn rule_drift_cli_accepts_one_baseline_file() {
        let args = ["boss", "rule", "drift", "seat-limit-wordings.toml"];
        assert!(crate::Cli::try_parse_from(args).is_ok());
        assert!(crate::Cli::try_parse_from(&args[..3]).is_err());
    }

    #[test]
    fn rule_file_drift_is_an_explicit_write_for_one_named_rule() {
        let args = ["boss", "rule", "file-drift", "seat-limit-wordings"];
        assert!(crate::Cli::try_parse_from(args).is_ok());
        assert!(crate::Cli::try_parse_from(&args[..3]).is_err());
        assert!(
            crate::Cli::try_parse_from([
                "boss",
                "rule",
                "drift",
                "seat-limit-wordings.toml",
                "--file-drift"
            ])
            .is_err()
        );
    }

    #[tokio::test]
    async fn rule_publish_dry_run_calls_only_validate_and_reports_its_problems() {
        let (file, row) = authored_file();
        let (wire, pending) = serve([
            (
                Method::POST,
                "/api/rules/_validate",
                row.clone(),
                StatusCode::OK,
                json!({"ok": true, "problems": []}),
            ),
            (
                Method::POST,
                "/api/rules/_validate",
                row,
                StatusCode::OK,
                json!({"ok": false, "problems": ["missing provider examples"]}),
            ),
        ])
        .await;
        assert_eq!(
            publish_on(&wire, "demo", &file, true).await.unwrap(),
            "boss rule: demo passes the validator (dry run). Version, hold and identity are checked at publish."
        );
        let error = publish_on(&wire, "demo", &file, true).await.unwrap_err();
        assert!(
            error.to_string().contains("missing provider examples"),
            "{error:#}"
        );
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rule_publish_sends_the_row_and_surfaces_the_held_server_refusal() {
        let (file, row) = authored_file();
        let mut written = row.clone();
        written["status"] = json!("active");
        let (wire, pending) = serve([
            (
                Method::POST,
                "/api/rules/demo/publish",
                row.clone(),
                StatusCode::OK,
                written,
            ),
            (
                Method::POST,
                "/api/rules/demo/publish",
                row,
                StatusCode::FORBIDDEN,
                json!({"reason": "requires exact-byte passkey approval"}),
            ),
        ])
        .await;
        assert!(
            publish_on(&wire, "demo", &file, false)
                .await
                .unwrap()
                .contains("v5")
        );
        let error = publish_on(&wire, "demo", &file, false).await.unwrap_err();
        assert!(format!("{error:#}").contains("403 Forbidden"));
        assert!(format!("{error:#}").contains("requires exact-byte passkey approval"));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rule_revert_keeps_the_expected_baseline_on_a_server_conflict() {
        let (wire, pending) = serve([
            (
                Method::POST,
                "/api/rules/demo/revert",
                json!({"to": 2, "over": 4, "why": "Restore"}),
                StatusCode::CONFLICT,
                json!({"newest_version": 5, "reason": "demo is no longer at expected v4"}),
            ),
            (
                Method::POST,
                "/api/rules/demo/revert",
                json!({"to": 2, "over": 5, "why": "Restore"}),
                StatusCode::OK,
                json!({"name": "demo", "version": 6, "status": "active"}),
            ),
        ])
        .await;
        let error = revert_on(&wire, "demo", 2, 4, Some("Restore".into()), None)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("409 Conflict"));
        assert!(format!("{error:#}").contains("no longer at expected v4"));
        assert!(
            revert_on(&wire, "demo", 2, 5, Some("Restore".into()), None)
                .await
                .unwrap()
                .contains("v6")
        );
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rule_revert_sends_literal_backticks_from_why_file() {
        let reason = "v4 broke the `limit_pattern` match";
        let file = boss_testing::scratch_dir("boss-cli-rule-revert").join("why.txt");
        boss_testing::write_file(&file, &format!("{reason}\n"));
        let args = [
            "boss",
            "rule",
            "revert",
            "demo",
            "--to",
            "v2",
            "--over",
            "v4",
            "--why-file",
            file.to_str().unwrap(),
        ];
        let crate::Commands::Rule {
            action:
                crate::RuleAction::Revert {
                    name,
                    to,
                    over,
                    why,
                    why_file,
                },
        } = crate::Cli::try_parse_from(args).unwrap().command
        else {
            panic!("expected rule revert");
        };
        let (wire, pending) = serve([(
            Method::POST,
            "/api/rules/demo/revert",
            json!({"to": 2, "over": 4, "why": reason}),
            StatusCode::OK,
            json!({"name": "demo", "version": 5, "status": "active"}),
        )])
        .await;
        assert_eq!(
            revert_on(&wire, &name, to, over, why, why_file.as_deref())
                .await
                .unwrap(),
            "boss rule: reverted demo to v2 as v5"
        );
        assert!(pending.lock().unwrap().is_empty());
    }

    #[test]
    fn rule_publish_cli_accepts_a_toml_file_and_a_dry_run() {
        let args = ["boss", "rule", "publish", "example-rule", "rule.toml"];
        assert!(crate::Cli::try_parse_from(args).is_ok());
        assert!(crate::Cli::try_parse_from(args.into_iter().chain(["--dry-run"])).is_ok());
    }

    #[test]
    fn rule_revert_cli_requires_the_reviewed_version() {
        let args = [
            "boss", "rule", "revert", "demo", "--to", "v2", "--why", "Restore",
        ];
        let Err(error) = crate::Cli::try_parse_from(args) else {
            panic!("revert accepted no --over version");
        };
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(error.to_string().contains("--over"));
    }

    #[test]
    fn rule_revert_cli_requires_a_target_and_one_reason() {
        let args = [
            "boss",
            "rule",
            "revert",
            "example-rule",
            "--to",
            "v2",
            "--over",
            "v4",
        ];
        assert!(crate::Cli::try_parse_from(args).is_err());
        assert!(crate::Cli::try_parse_from(args.into_iter().chain(["--why", "Restore"])).is_ok());
        assert!(
            crate::Cli::try_parse_from(args.into_iter().chain(["--why-file", "why.txt"])).is_ok()
        );
        assert!(
            crate::Cli::try_parse_from(args.into_iter().chain([
                "--why",
                "Restore",
                "--why-file",
                "why.txt",
            ]))
            .is_err()
        );
        assert!(
            crate::Cli::try_parse_from([
                "boss", "rule", "revert", "demo", "--over", "v4", "--why", "Restore"
            ])
            .is_err()
        );
    }

    #[test]
    fn rule_show_cli_bounds_the_cursor() {
        let args = ["boss", "rule", "show", "seat-limit-wordings", "--before"];
        assert!(crate::Cli::try_parse_from(args.into_iter().chain(["7"])).is_ok());
        assert!(crate::Cli::try_parse_from(args.into_iter().chain(["0"])).is_err());
    }

    #[test]
    fn rule_show_cli_encodes_the_name_as_one_path_segment() {
        assert_eq!(
            show_path("rule?pretty=true", Some(7)),
            "/api/rules/rule%3Fpretty%3Dtrue?before=7"
        );
    }
}
