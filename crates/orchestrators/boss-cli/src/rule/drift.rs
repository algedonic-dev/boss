//! Compare operating-rule baselines and file reviewed write-back work (e41d96c6 D3).

use std::cmp::Ordering;
use std::path::Path;

use anyhow::{Context, Result, bail};
use boss_jobs::operating_rule_seed::{load_baseline, parse_baseline, render_baseline};
use boss_jobs::rule_lineage::OperatingRule;
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Wire, read_lineage};

const KIND: &str = "backlog-item";

#[derive(Debug, Serialize)]
struct Comparison {
    name: String,
    status: &'static str,
    tree_path: String,
    baseline_version: i32,
    active_version: i32,
    proposed_toml: Option<String>,
}

pub(crate) async fn run(path: &Path) -> Result<()> {
    let report = compare_on(&Wire::live()?, path).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn compare_on(wire: &Wire, path: &Path) -> Result<Comparison> {
    let baseline = load_baseline(path).with_context(|| format!("reading {}", path.display()))?;
    compare_row(wire, &baseline).await
}

async fn compare_row(wire: &Wire, baseline: &OperatingRule) -> Result<Comparison> {
    let name = &baseline.name;
    if matches!(name.as_str(), "." | "..") {
        bail!("invalid operating rule name {name:?}");
    }
    let lineage = read_lineage(wire, name, None).await?;
    let active = lineage
        .active
        .with_context(|| format!("{name}: lineage shows no active rule to compare"))?;
    if active.name != *name
        || active.reader != baseline.reader
        || active.kind != baseline.kind
        || active.owner_station != baseline.owner_station
    {
        bail!("{name}: the active rule and baseline have different identities");
    }
    let active_toml = render_baseline(&active)
        .with_context(|| format!("validating active {name} v{}", active.version))?;

    let (status, proposed_toml) = match active.version.cmp(&baseline.version) {
        Ordering::Less => ("tree_ahead", None),
        Ordering::Equal if active == *baseline => ("same", None),
        Ordering::Equal => bail!(
            "{name}: active v{} differs from the baseline at the same version",
            active.version
        ),
        Ordering::Greater => ("live_ahead", Some(active_toml)),
    };
    Ok(Comparison {
        name: name.clone(),
        status,
        tree_path: tree_path(name),
        baseline_version: baseline.version,
        active_version: active.version,
        proposed_toml,
    })
}

fn tree_path(name: &str) -> String {
    format!("infra/platform/rules/{name}.toml")
}

pub(crate) async fn file_drift(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        bail!("give an operating-rule name with lowercase letters, digits or hyphens");
    }
    let revision = git(&["rev-parse", "--verify", "HEAD"]).await?;
    let revision = revision.trim();
    let path = tree_path(name);
    let text = git(&["cat-file", "blob", &format!("{revision}:{path}")]).await?;
    let report = file_on(&Wire::live()?, Path::new(&path), revision, &text).await?;
    println!("{report}");
    Ok(())
}

async fn git(args: &[&str]) -> Result<String> {
    let output = tokio::process::Command::new("git")
        .args(args)
        .output()
        .await?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).context("operating-rule checkout contains invalid UTF-8")
}

async fn file_on(wire: &Wire, path: &Path, revision: &str, text: &str) -> Result<String> {
    let baseline =
        parse_baseline(path, text).with_context(|| format!("reading {}", path.display()))?;
    let comparison = compare_row(wire, &baseline).await?;
    let Comparison {
        name,
        status,
        baseline_version,
        active_version,
        proposed_toml,
        ..
    } = &comparison;
    let Some(proposal) = proposed_toml else {
        return Ok(format!(
            "{name}: committed v{baseline_version}, active v{active_version} ({status}). No write-back item filed."
        ));
    };
    let title = format!("Write back operating rule {name} v{active_version} to its tree baseline");
    let metadata = write_back_metadata(&comparison, revision, text, proposal);
    let subject = format!("operating-rule-baseline:{name}");
    let owner = wire.signer(&Method::POST, "/api/jobs")?;
    let body = crate::job::envelope(
        KIND,
        &title,
        None,
        Some(&subject),
        &owner,
        Some(metadata.clone()),
    );
    // The subject stays stable across versions, so a newer observation cannot
    // open alongside a previous proposal or replace its reviewed evidence.
    let created = crate::job::create_if_no_open_subject(wire, KIND, &subject, body)
        .await
        .with_context(|| format!("filing {name} write-back for committed v{baseline_version} and active v{active_version}"))?;
    let id = created["id"]
        .as_str()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .context(
            "the jobs API may have filed the write-back item, but did not return a valid packet id",
        )?;
    let packet = wire
        .call(Method::GET, &format!("/api/jobs/{id}"), None)
        .await
        .with_context(|| format!("filed {id}, but reading it back failed"))?
        .with_context(|| format!("filed {id}, but the jobs API returned no packet on read-back"))?;
    let (_, confirmed) = crate::job::confirm_patch(&packet["metadata"], &metadata);
    if !confirmed || packet["kind"] != KIND || packet["subject"]["id"] != subject {
        bail!("filed {id}, but its read-back did not confirm the write-back item as submitted");
    }
    Ok(format!(
        "boss rule: filed {id} for {name} v{active_version} write-back"
    ))
}

fn write_back_metadata(
    comparison: &Comparison,
    revision: &str,
    text: &str,
    proposal: &str,
) -> Value {
    let Comparison {
        name,
        tree_path,
        baseline_version,
        active_version,
        ..
    } = comparison;
    let description = format!(
        "Committed {tree_path} is at v{baseline_version} and the active registry rule is at v{active_version}. \
         Recheck the tree and active lineage with boss rule drift {tree_path}. Match the recorded hashes \
         before applying the reviewed proposal and check the compiled fallback and its pin."
    );
    json!({
        "area": "platform",
        "defect_class": "operating-rule-baseline-drift",
        "description": description,
        crate::channels::RECORDED_KEY: crate::channels::InputChannel::Telemetry.label(),
        "operating_rule_drift": {
            "name": name,
            "tree_path": tree_path,
            "tree_commit": revision,
            "baseline_version": baseline_version,
            "active_version": active_version,
            "baseline_sha256": hex::encode(Sha256::digest(text)),
            "proposal_sha256": hex::encode(Sha256::digest(proposal)),
        },
        "trust_boundary": {
            "area": "policy",
            "reason": "Independently review the active operating rule and its compiled fallback against the current baseline before boarding the write-back."
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rule::tests::serve;
    use axum::http::StatusCode;
    use std::path::PathBuf;

    const RULE_PATH: &str = "/api/rules/seat%2Dlimit%2Dwordings";

    fn fixture() -> (PathBuf, Value) {
        let path = boss_testing::repo_root().join("infra/platform/rules/seat-limit-wordings.toml");
        let baseline = serde_json::to_value(load_baseline(&path).unwrap()).unwrap();
        (path, baseline)
    }

    #[tokio::test]
    async fn only_a_newer_active_rule_produces_a_write_back_proposal() {
        let (path, baseline) = fixture();
        let version = baseline["version"].as_i64().unwrap();
        let mut older = baseline.clone();
        older["version"] = json!(version - 1);
        let mut newer = baseline.clone();
        newer["version"] = json!(version + 1);
        newer["why"] = json!("Live wording adjustment");

        let (wire, pending) = serve([baseline, older, newer.clone()].map(|active| {
            let versions = json!([{"version": active["version"], "status": "active"}]);
            (
                Method::GET,
                RULE_PATH,
                Value::Null,
                StatusCode::OK,
                json!({"active": active, "versions": versions, "next_before": null}),
            )
        }))
        .await;

        for status in ["same", "tree_ahead"] {
            let report = serde_json::to_value(compare_on(&wire, &path).await.unwrap()).unwrap();
            assert_eq!(report["status"], status);
            assert!(report["proposed_toml"].is_null());
        }
        let report = serde_json::to_value(compare_on(&wire, &path).await.unwrap()).unwrap();
        assert_eq!(report["status"], "live_ahead");
        assert_eq!(
            report["tree_path"],
            "infra/platform/rules/seat-limit-wordings.toml"
        );
        assert_eq!(report["baseline_version"], version);
        assert_eq!(report["active_version"], version + 1);
        let proposed: OperatingRule =
            toml::from_str(report["proposed_toml"].as_str().unwrap()).unwrap();
        assert_eq!(serde_json::to_value(proposed).unwrap(), newer);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unreadable_or_conflicting_lineage_returns_no_proposal() {
        let (path, baseline) = fixture();
        let mut changed = baseline.clone();
        changed["why"] = json!("Same-version change");
        let mut other_rule = baseline.clone();
        other_rule["name"] = json!("some-other-rule");
        let mut invalid = baseline;
        invalid["value"] = json!({});
        let (wire, pending) = serve(
            [
                (StatusCode::FORBIDDEN, json!("rule lineage refused")),
                (StatusCode::OK, json!({"active": null, "versions": []})),
                (StatusCode::OK, json!({"active": changed, "versions": []})),
                (
                    StatusCode::OK,
                    json!({"active": other_rule, "versions": []}),
                ),
                (StatusCode::OK, json!({"active": invalid, "versions": []})),
            ]
            .map(|(status, response)| (Method::GET, RULE_PATH, Value::Null, status, response)),
        )
        .await;

        for reason in [
            "rule lineage refused",
            "no active rule to compare",
            "differs from the baseline at the same version",
            "different identities",
            "validating active",
        ] {
            let error = compare_on(&wire, &path).await.unwrap_err();
            assert!(format!("{error:#}").contains(reason), "{error:#}");
        }
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn file_drift_combines_a_bounded_proposal_and_one_open_item_per_rule() {
        const JOB: &str = "78ea41f8-f4f3-44ff-8ec0-82478b64fd18";
        const JOB_PATH: &str = "/api/jobs/78ea41f8-f4f3-44ff-8ec0-82478b64fd18";
        const CREATE_PATH: &str = "/api/jobs?if_no_open_subject=true";
        const SUBJECT: &str = "operating-rule-baseline:seat-limit-wordings";
        const REVISION: &str = "0f3b1bc6a0000000000000000000000000000000";
        let (path, baseline_json) = fixture();
        let text = std::fs::read_to_string(&path).unwrap();
        let baseline: OperatingRule = serde_json::from_value(baseline_json.clone()).unwrap();
        let version = baseline.version;
        let lineage = |active: Value| {
            (
                Method::GET,
                RULE_PATH,
                Value::Null,
                StatusCode::OK,
                json!({"active": active, "versions": [], "next_before": null}),
            )
        };
        let proposal = |active_version| {
            let mut active: OperatingRule = serde_json::from_value(baseline_json.clone()).unwrap();
            active.version = active_version;
            active.why = "Authorized reader only fixture".into();
            let comparison = Comparison {
                name: active.name.clone(),
                status: "live_ahead",
                tree_path: tree_path(&active.name),
                baseline_version: version,
                active_version,
                proposed_toml: None,
            };
            let toml = render_baseline(&active).unwrap();
            let metadata = write_back_metadata(&comparison, REVISION, &text, &toml);
            assert_eq!(
                metadata["operating_rule_drift"]["active_version"],
                active_version
            );
            assert_eq!(
                metadata["operating_rule_drift"]["proposal_sha256"],
                hex::encode(Sha256::digest(&toml))
            );
            assert_eq!(metadata["trust_boundary"]["area"], "policy");
            assert!(!metadata.to_string().contains(&active.why));
            let body = crate::job::envelope(
                KIND,
                &format!(
                    "Write back operating rule seat-limit-wordings v{active_version} to its tree baseline"
                ),
                None,
                Some(SUBJECT),
                "agent-codex",
                Some(metadata),
            );
            (lineage(serde_json::to_value(active).unwrap()), body)
        };
        let (newer, body) = proposal(version + 1);
        let (latest, latest_body) = proposal(version + 2);
        let (wire, pending) = serve([
            lineage(baseline_json),
            newer,
            (
                Method::POST,
                CREATE_PATH,
                body.clone(),
                StatusCode::CREATED,
                json!({"id": JOB, "admission": boss_jobs::open_subject::ADMITTED}),
            ),
            (Method::GET, JOB_PATH, Value::Null, StatusCode::OK, body),
            latest,
            (
                Method::POST,
                CREATE_PATH,
                latest_body,
                StatusCode::CONFLICT,
                json!({"code": boss_jobs::open_subject::OCCUPIED, "open": [JOB]}),
            ),
        ])
        .await;

        assert!(
            file_on(&wire, &path, REVISION, &text)
                .await
                .unwrap()
                .contains("No write-back item filed")
        );
        assert!(
            file_on(&wire, &path, REVISION, &text)
                .await
                .unwrap()
                .contains(JOB)
        );
        let occupied = file_on(&wire, &path, REVISION, &text).await.unwrap_err();
        let error = format!("{occupied:#}");
        assert!(
            error.contains(&format!("active v{}", version + 2)),
            "{error}"
        );
        assert!(error.contains(JOB), "{error}");
        assert!(error.contains("nothing was filed"), "{error}");
        assert!(pending.lock().unwrap().is_empty());
    }
}
