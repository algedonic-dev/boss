//! The native recorder independently judges a train's frozen diff under the
//! tenant answer handed to the admitted Job (design 426abc93 Q1). The pod's
//! own check/receipt is not an authority on this fact: it runs the train tree.

use super::carried_verdict::GateJob;
use boss_core::tiers::{TIERS_TOML, tier_map};
use boss_jobs::{car::find_step, gate_reservation};
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use uuid::Uuid;

pub(super) const KEY: &str = "native_edit_level";
const CHECK: &str = "a-car-stays-under-the-edit-level";
const MAX_DIFF_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct GateInputs {
    base: Option<String>,
    head: Option<String>,
    answer: Option<String>,
}

/// The Job template is read by the recorder from Kubernetes. An inherited
/// env, valueFrom, sidecar value or duplicate supplies no literal answer.
pub(super) fn gate_inputs(job: &Value) -> GateInputs {
    let Some(gate) = crate::gate::gate_executor(job)
        .ok()
        .and_then(|path| job.pointer(&path))
        .filter(|container| container["name"] == "gate")
    else {
        return GateInputs::default();
    };
    let literal = |name: &str, max: usize| {
        let mut matches = gate["env"]
            .as_array()?
            .iter()
            .filter(|entry| entry["name"] == name);
        let entry = matches.next()?;
        if matches.next().is_some() || entry.get("valueFrom").is_some() {
            return None;
        }
        entry["value"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= max && !s.contains("$("))
            .map(str::to_owned)
    };
    GateInputs {
        base: literal(crate::gate::EDIT_LEVEL_BASE_ENV, 40),
        head: literal("GATE_SHA", 40),
        answer: literal(crate::gate::EDIT_LEVEL_ENV, 4096),
    }
}

pub(super) fn refused(reason: &str) -> Value {
    json!({"schema": 1, "check": CHECK, "verdict": "infrastructure-refusal", "reason": reason})
}

fn sha(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        s.len() == 40
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub(super) fn launch_base<'a>(train: &'a Value, head: &str) -> Option<&'a str> {
    let plan = train.pointer("/metadata/delivery_plan")?;
    (plan["route"] == "data" && sha(&plan["head"]) == Some(head))
        .then(|| sha(&plan["base"]))
        .flatten()
        .filter(|&base| base != head)
}

#[derive(Debug)]
struct Scope<'a> {
    train: Uuid,
    pr: u64,
    base: &'a str,
    head: &'a str,
}

fn scope<'a>(
    run: &Value,
    train: &'a Value,
    job: &GateJob,
    receipt: &Value,
    forge: &reqwest::Url,
    repo: &str,
) -> Result<Scope<'a>, &'static str> {
    let train_id = train["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .filter(|id| !id.is_nil())
        .ok_or("train identity unreadable")?;
    if train["kind"] != "pr-train"
        || run.pointer("/metadata/train") != train.get("id")
        || run["id"].as_str() != Some(job.packet.as_str())
        || receipt
            .pointer("/recorded_by/job_uid")
            .and_then(Value::as_str)
            != Some(job.uid.as_str())
        || job.uid.is_empty()
    {
        return Err("train or native Job identity mismatch");
    }
    let md = &run["metadata"];
    let immutable = &md[boss_jobs::metadata_immutability::KEY];
    let intent = &immutable[gate_reservation::INTENT];
    let observation = &immutable[gate_reservation::OBSERVATION];
    let attempt = &md[gate_reservation::ATTEMPT];
    if attempt["actor"] != super::ACTOR
        || intent["sha256"].as_str().is_none_or(|sha| sha.len() != 64)
        || attempt["intent_sha256"] != intent["sha256"]
        || intent["packet"] != job.packet
        || observation["uid"] != job.uid
        || observation["name"] != job.name
        || observation["created_at"] != job.created
        || intent["sha256"] != observation["request_sha256"]
    {
        return Err("the native Job does not match the conductor's guarded launch");
    }
    let plan = &train["metadata"]["delivery_plan"];
    let head = sha(&plan["head"]).ok_or("frozen delivery head unreadable")?;
    let base = launch_base(train, head).ok_or("frozen delivery base unreadable")?;
    if job.inputs.base.as_deref() != Some(base) {
        return Err("the frozen base does not match the native Job's launch base");
    }
    if job.inputs.head.as_deref() != Some(head)
        || sha(&intent["head"]) != Some(head)
        || sha(&run["metadata"]["sha"]) != Some(head)
        || sha(&receipt["head"]) != Some(head)
    {
        return Err("assembled head, launch head and native receipt disagree");
    }
    let pr = find_step(train, "pr", "Open the batched PR")
        .and_then(|step| step.pointer("/metadata/pr_url"))
        .and_then(Value::as_str)
        .and_then(|url| reqwest::Url::parse(url).ok())
        .filter(|url| url.origin() == forge.origin())
        .and_then(|url| {
            let (prefix, number) = url.path().trim_start_matches('/').rsplit_once('/')?;
            let (owner_repo, collection) = prefix.rsplit_once('/')?;
            if owner_repo != repo || collection != "pulls" {
                return None;
            }
            number.parse::<u64>().ok().filter(|&id| id != 0)
        })
        .ok_or("train PR does not name the configured repository")?;
    Ok(Scope {
        train: train_id,
        pr,
        base,
        head,
    })
}

async fn read_diff(clone: &str, base: &str, head: &str) -> Result<Vec<u8>, &'static str> {
    let base = format!("{base}^{{commit}}");
    let head = format!("{head}^{{commit}}");
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut diff = tokio::process::Command::new("git")
            .args([
                "--no-replace-objects",
                "-C",
                clone,
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-relative",
                "--ignore-submodules=none",
                "--name-only",
                "--no-renames",
                "-z",
                &base,
                &head,
                "--",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "the native recorder could not start its frozen diff read")?;
        let mut bytes = Vec::new();
        diff.stdout
            .take()
            .ok_or("diff output unavailable")?
            .take(MAX_DIFF_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "the frozen diff output was unreadable")?;
        if bytes.len() as u64 > MAX_DIFF_BYTES {
            return Err("the frozen diff exceeded the judgement bound");
        }
        if !diff.wait().await.is_ok_and(|status| status.success()) {
            return Err("the frozen objects were unavailable for the native recorder");
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| "the frozen diff read timed out")?
}

fn judgement(answer: &str, paths: &str) -> Result<Value, &'static str> {
    let answer: Value = serde_json::from_str(answer).map_err(|_| "malformed Job policy answer")?;
    match answer.get("edit_level") {
        Some(Value::Null) => Ok(json!({"verdict": "pass", "edit_level": null})),
        Some(Value::String(level)) => {
            let map = tier_map().map_err(|_| "embedded tier map unreadable")?;
            let above = map
                .first_above(level, paths.split_terminator('\0'))
                .map_err(|_| "Job policy names an unknown edit level")?;
            match above {
                None => Ok(json!({"verdict": "pass", "edit_level": level})),
                Some(above) if above.path.len() <= 4096 => Ok(json!({
                    "verdict": "crossing", "edit_level": level, "path": above.path,
                    "tier": above.tier.map(|tier| &tier.name),
                })),
                Some(_) => Err("offending path exceeds the receipt bound"),
            }
        }
        _ => Err("Job policy answer does not state a level or explicit null"),
    }
}

async fn evaluate(
    clone: &str,
    scope: &Scope<'_>,
    answer: Option<&str>,
) -> Result<Value, &'static str> {
    let answer = answer.ok_or("the admitted Job has no single literal edit-level answer")?;
    // Read frozen objects only. In particular, don't execute the train's
    // lint, consult its tier file, or diff it against the current main ref.
    let diff = read_diff(clone, scope.base, scope.head).await?;
    let paths = std::str::from_utf8(&diff)
        .map_err(|_| "the frozen diff contains a path the tier map cannot read")?;
    let mut decision = judgement(answer, paths)?;
    decision["path_count"] = json!(paths.split_terminator('\0').count());
    decision["diff_paths_sha256"] = json!(crate::train_gate_reuse::sha256_hex(&diff));
    Ok(decision)
}

pub(super) async fn observe(
    run: &Value,
    train: &Value,
    job: &GateJob,
    receipt: &Value,
    cfg: &super::Config,
    forge_base: &str,
    repo: &str,
) -> Value {
    let Ok(forge) = reqwest::Url::parse(forge_base) else {
        return refused("configured Forge origin is unreadable");
    };
    let scope = match scope(run, train, job, receipt, &forge, repo) {
        Ok(scope) => scope,
        Err(reason) => return refused(reason),
    };
    let Some(observed_at) = receipt
        .pointer("/recorded_by/observed_at")
        .and_then(Value::as_str)
    else {
        return refused("the native verdict recorder did not stamp the observation time");
    };
    let answer = job.inputs.answer.as_deref();
    let mut decision = match evaluate(&cfg.clone, &scope, answer).await {
        Ok(decision) => decision,
        Err(reason) => refused(reason),
    };
    use crate::train_gate_reuse::sha256_hex;
    decision["schema"] = json!(1);
    decision["check"] = json!(CHECK);
    decision["delivery"] = json!({
        "tenant_endpoint_sha256":sha256_hex(cfg.jobs.as_bytes()),
        "forge_origin":forge.origin().ascii_serialization(), "repository":repo,
        "train":scope.train, "pr":scope.pr, "base":scope.base, "head":scope.head,
    });
    decision["input"] = json!({
        "issuer":super::ACTOR,
        "native_job_uid":job.uid, "gate_run":job.packet, "launched_at":job.created,
        "observed_at":observed_at,
        "edit_level_answer_sha256":answer.map(|text| sha256_hex(text.as_bytes())),
        "tier_map_sha256":sha256_hex(TIERS_TOML.as_bytes()),
    });
    decision
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_is_read_from_the_admitted_gate_executor() {
        let mut job = json!({"spec": {"template": {"spec": {
            "containers": [{"name": "seed-refresh", "env": [
                {"name": "BOSS_EDIT_LEVEL_ANSWER", "value": "helper"}]}],
            "initContainers": [{"name": "gate", "env": [
                {"name": "GATE_BRANCH", "value": "train/test"},
                {"name": "GATE_SHA", "value": "abc"},
                {"name": "BOSS_EDIT_LEVEL_BASE", "value": "def"},
                {"name": "BOSS_EDIT_LEVEL_ANSWER", "value": "{\"edit_level\":null}"}]}],
        }}}});
        let good = gate_inputs(&job);
        assert_eq!(good.head.as_deref(), Some("abc"));
        assert_eq!(good.base.as_deref(), Some("def"));
        assert_eq!(good.answer.as_deref(), Some(r#"{"edit_level":null}"#));
        let env = job
            .pointer_mut("/spec/template/spec/initContainers/0/env")
            .and_then(Value::as_array_mut)
            .unwrap();
        env.push(json!({"name": "BOSS_EDIT_LEVEL_ANSWER", "value": "duplicate"}));
        assert!(gate_inputs(&job).answer.is_none());
    }

    #[test]
    fn exact_paths_are_admitted_or_name_the_crossing() {
        let data = r#"{"edit_level":"data"}"#;
        assert_eq!(
            judgement(data, "infra/platform/workflows/x.toml\0").unwrap()["verdict"],
            "pass"
        );
        let crossing = judgement(
            data,
            "infra/platform/workflows/x.toml\0crates/core/boss-core/src/lib.rs\0",
        )
        .unwrap();
        assert_eq!(crossing["verdict"], "crossing");
        assert_eq!(crossing["path"], "crates/core/boss-core/src/lib.rs");
        assert_eq!(crossing["tier"], "core");
        assert_eq!(
            judgement(r#"{"edit_level":null}"#, "Cargo.toml\0").unwrap()["verdict"],
            "pass"
        );
        for bad in [
            r#"{}"#,
            r#"{"edit_level":false}"#,
            r#"{"edit_level":""}"#,
            r#"{"edit_level":"invented"}"#,
        ] {
            assert!(judgement(bad, "Cargo.toml\0").is_err(), "{bad}");
        }
    }

    #[test]
    fn the_job_and_receipt_must_name_the_frozen_assembled_head() {
        let base = "1".repeat(40);
        let head = "2".repeat(40);
        let digest = "3".repeat(64);
        let train_id = "426abc93-16b2-4367-8120-12506995e57f";
        let forge = reqwest::Url::parse("https://forge.example").unwrap();
        let run = json!({"id":"gate-run-id", "metadata":{
            "train":train_id, "sha":head,
            "gate_launch_attempt":{"actor":super::super::ACTOR,"intent_sha256":digest},
            "_immutable_metadata":{
                "gate_launch_intent":{"packet":"gate-run-id","head":head,"sha256":digest},
                "gate_launch_observation":{"uid":"job-uid","name":"gate-x","created_at":"instant","request_sha256":digest}
            }
        }});
        let train = json!({"id":train_id,"kind":"pr-train","metadata":{
            "delivery_plan":{"route":"data","base":base,"head":head}
        },"steps":[{"spec_slug":"pr","metadata":{"pr_url":"https://forge.example/owner/repo/pulls/17"}}]});
        let mut job = GateJob {
            name: "gate-x".into(),
            uid: "job-uid".into(),
            packet: "gate-run-id".into(),
            created: "instant".into(),
            carrier: true,
            judged_init: true,
            finished: None,
            inputs: GateInputs {
                base: Some(base.clone()),
                head: Some(head.clone()),
                answer: None,
            },
        };
        let receipt = json!({"head":head,"recorded_by":{"job_uid":"job-uid"}});
        let good = scope(&run, &train, &job, &receipt, &forge, "owner/repo").unwrap();
        assert_eq!(
            (good.base, good.head, good.pr),
            (base.as_str(), head.as_str(), 17)
        );
        let mut wrong = receipt.clone();
        wrong["head"] = json!(base);
        assert!(scope(&run, &train, &job, &wrong, &forge, "owner/repo").is_err());
        assert!(scope(&run, &train, &job, &receipt, &forge, "other/repo").is_err());
        let mut rebased = train.clone();
        rebased["metadata"]["delivery_plan"]["base"] = json!("0".repeat(40));
        assert!(scope(&run, &rebased, &job, &receipt, &forge, "owner/repo").is_err());
        job.inputs.head = Some(base);
        assert!(scope(&run, &train, &job, &receipt, &forge, "owner/repo").is_err());
        job.inputs.head = Some(head);
        job.uid = "successor-job".into();
        let mut successor = receipt;
        successor["recorded_by"]["job_uid"] = json!(job.uid);
        assert!(scope(&run, &train, &job, &successor, &forge, "owner/repo").is_err());
    }
}
