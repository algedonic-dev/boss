//! A GATE ASKED FOR THROUGH THE JOBS API ALONE (design a58f8eab Q1, backlog
//! 7bfa8db1). `boss gate --ask` runs where no cluster key is held. It makes
//! every check a filing makes, binds its source run, and writes ONE request
//! on the gate-run. The conductor, which already creates every gate Job,
//! renders that Job from its OWN copy of the runner manifest, chooses the
//! host, and makes the durable submission. A request therefore names a
//! branch, a head and a mode, and never a Job, an image or a host.
//!
//! THE RECEIPT IS THE EVIDENCE, NOT THE ROW. Anyone who may write a gate-run
//! may write this key; only the server's receipt says which actor's command
//! did. The conductor reads that receipt and refuses a row that no longer
//! says what the command wrote.
use super::*;
use serde_json::Map;
use std::time::Duration;

pub(super) const KEY: &str = "gate_asked";
/// Why the conductor did not take the request on its last pass, in words.
/// Nothing reads it as a decision: the next pass asks again.
pub(super) const REFUSED: &str = "gate_asked_refused";
const CONTRACT: u64 = 1;
/// How long a filer waits for the conductor to take its request. The
/// request outlives the wait, and the same command takes it up again.
pub(super) const WAIT: Duration = Duration::from_secs(20 * 60);
pub(super) const POLL: Duration = Duration::from_secs(5);
/// The request stands and the conductor has not taken it: try again later.
pub(crate) const NOT_TAKEN_EXIT: i32 = 75;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Asked {
    contract_version: u64,
    /// The command that wrote this request, whose receipt proves its actor.
    command: Uuid,
    pub(super) requested_by: String,
    branch: String,
    pub(super) head: String,
    /// As `boss gate --mode` normalises it: what the manifest is filled with.
    pub(super) mode: String,
    /// Operator facts a submission carries. The resident owns queue policy.
    pub(super) facts: Map<String, Value>,
}

/// A short Git branch name as consumed by the runner's fetch and checkout.
fn valid_branch(branch: &str) -> bool {
    !matches!(branch, "" | "HEAD" | "@")
        && !branch.starts_with('-')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("@{")
        && !branch
            .bytes()
            .any(|byte| byte.is_ascii_control() || b" ~^:?*[\\".contains(&byte))
        && branch
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

fn validate_facts(facts: &Map<String, Value>) -> Result<()> {
    for (key, value) in facts {
        let valid = match key.as_str() {
            "gate_queue_selection" => {
                matches!(value.as_str(), Some("explicit-submit" | "resident-default"))
            }
            "force_regate_reason" => value.is_string(),
            crate::gate::workflow_scope::OBSERVATION_KEY => value.is_object(),
            _ => false,
        };
        if !valid {
            bail!("invalid operator submission fact: {key}");
        }
    }
    Ok(())
}

/// An operator request is separate from the resident's machine actions.
pub(super) fn require_operator_source(source: &Value) -> Result<()> {
    for key in [boss_jobs::lost_gate::RELAUNCH_OF, boss_jobs::gate_move::KEY] {
        if source.get(key).is_some_and(|value| !value.is_null()) {
            bail!("an operator gate request cannot carry machine provenance {key}");
        }
    }
    Ok(())
}

/// PURE: the request on this packet, or `None` where nobody asked.
fn on(metadata: &Value) -> Result<Option<Asked>> {
    let Some(value) = metadata.get(KEY).filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let asked: Asked =
        serde_json::from_value(value.clone()).context("the gate request is unreadable")?;
    if asked.contract_version != CONTRACT || asked.command.is_nil() {
        bail!("the gate request names no contract this build answers");
    }
    if !valid_branch(&asked.branch) {
        bail!("the gate request names an invalid Git branch");
    }
    if !is_full_head(&asked.head) {
        bail!("a gate request names one full lowercase commit SHA");
    }
    execution_mode(&asked.mode)?;
    validate_facts(&asked.facts)?;
    Ok(Some(asked))
}

/// PURE: a request the conductor has not answered yet.
pub(super) fn waits(row: &Value) -> bool {
    let has = |key: &str| {
        row.pointer(&format!("/metadata/{key}"))
            .is_some_and(|value| !value.is_null())
    };
    // A moved request is the conductor's own, and carries its original's
    // keys until it is submitted; it was never asked for.
    has(KEY)
        && !has(submission::KEY)
        && !has(boss_jobs::gate_move::KEY)
        && !has("gate_orphan_claim")
        && row.get("status").and_then(Value::as_str) == Some("open")
}

/// Whose source claim a submission rests on. The conductor submits an asked
/// gate, and the claim is the asker's: `source` is the immutable source the
/// conductor's own receipt retains, taken only after [`proven_on`].
pub(super) fn claimant<'a>(source: &'a Value, submitted_by: &'a str) -> &'a str {
    source
        .pointer(&format!("/{KEY}/requested_by"))
        .and_then(Value::as_str)
        .filter(|_| submitted_by == identity::CONDUCTOR)
        .unwrap_or(submitted_by)
}

/// Write the request. Signed by its requester, under the same source-claim
/// rules a submission is made under, so what is refused there is refused
/// here, before the conductor is asked anything.
pub(super) async fn ask_on(
    http: &Doors<'_>,
    packet: &str,
    head: &str,
    mode: &str,
    overrides: &Value,
) -> Result<()> {
    if !is_full_head(head) {
        bail!("a gate request names one full lowercase commit SHA");
    }
    execution_mode(mode)?;
    let row = read_on(http, packet).await?;
    if let Some(why) = launch_target_refusal(packet, &row) {
        bail!(why);
    }
    require_protocol(http, &row).await?;
    let md = row.get("metadata").context("gate packet has no metadata")?;
    if md.get(KEY).is_some_and(|value| !value.is_null()) {
        bail!("gate-run {packet} already carries a request");
    }
    if [
        submission::KEY,
        model::INTENT,
        attempt::KEY,
        "gate_orphan_claim",
    ]
    .iter()
    .any(|key| md.get(*key).is_some())
    {
        bail!("gate-run {packet} is already submitted, launched or settled");
    }
    let mut patch = overrides
        .as_object()
        .context("the gate request's fields are not an object")?
        .clone();
    let mut facts = Map::new();
    for key in submission::FACTS {
        if let Some(value) = patch.remove(key) {
            facts.insert(key.into(), value);
        }
    }
    // The policy is the conductor's to read when it submits.
    facts.remove("gate_queue_policy");
    validate_facts(&facts)?;
    let source = submission::overlaid(md, &patch)?;
    require_operator_source(md)?;
    require_operator_source(&source)?;
    let text = |key: &str| source.get(key).and_then(Value::as_str);
    let branch = text("branch")
        .context("the gate-run names no branch")?
        .to_owned();
    if !valid_branch(&branch) {
        bail!("the gate request names an invalid Git branch");
    }
    if text("sha") != Some(head) {
        bail!("the gate-run records another head than the one asked for, {head}");
    }
    let actor = submission::canonical_actor(http, packet).await?;
    let mut reads = Vec::new();
    source_claim::own_claim(http, &source, packet, &actor, &mut reads).await?;

    let command = Uuid::new_v4();
    let asked = Asked {
        contract_version: CONTRACT,
        command,
        requested_by: actor,
        branch,
        head: head.into(),
        mode: mode.into(),
        facts,
    };
    let expected = submission::expectations(
        md,
        submission::source_keys()
            .into_iter()
            .chain(patch.keys().cloned())
            .chain(
                [
                    KEY,
                    submission::KEY,
                    model::INTENT,
                    attempt::KEY,
                    "gate_orphan_claim",
                ]
                .map(str::to_owned),
            ),
    );
    patch.insert(KEY.into(), serde_json::to_value(&asked)?);
    let command = Command {
        contract_version: 2,
        idempotency_key: command,
        expected,
        patch,
        immutable_keys: vec![],
        expected_step: None,
        guarded_keys: vec![],
    };
    apply_on(http, packet, &command).await?;
    Ok(())
}

/// The request on `row`, proven by the server's own receipt: the actor it
/// names wrote exactly it, on this packet, and every field that command
/// wrote still reads as it wrote it.
pub(super) async fn proven_on(http: &Doors<'_>, packet: &str, metadata: &Value) -> Result<Asked> {
    let asked = on(metadata)?.context("nobody asked for this gate")?;
    require_operator_source(metadata)?;
    let receipt = source_claim::retained(http, packet, &asked.requested_by, asked.command)
        .await
        .with_context(|| format!("no receipt of {} asking for this gate", asked.requested_by))?;
    if receipt.actor != asked.requested_by
        || receipt.job_id.to_string() != packet
        || receipt.command.idempotency_key != asked.command
        || receipt.command.patch.get(KEY) != metadata.get(KEY)
    {
        bail!("the gate request is not the one its receipt retains");
    }
    let now = |key: &str| metadata.get(key).and_then(Value::as_str);
    if now("branch") != Some(asked.branch.as_str()) || now("sha") != Some(asked.head.as_str()) {
        bail!("the gate-run names another branch or head than its request");
    }
    require_operator_source(&receipt.job.metadata)?;
    for key in submission::source_keys() {
        if receipt.job.metadata.get(&key) != metadata.get(&key) {
            bail!("`{key}` changed after the gate was asked for");
        }
    }
    for (key, wrote) in &receipt.command.patch {
        if metadata.get(key).unwrap_or(&Value::Null) != wrote {
            bail!("`{key}` changed after the gate was asked for");
        }
    }
    Ok(asked)
}

/// Submit one asked gate, rendered from the conductor's own manifest.
async fn answer_on(
    http: &Doors<'_>,
    row: &Value,
    namespace: &str,
    manifest: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let packet = row
        .get("id")
        .and_then(Value::as_str)
        .context("gate-run lacks identity")?;
    let md = row.get("metadata").context("gate-run has no metadata")?;
    let asked = proven_on(http, packet, md).await?;
    crate::gate::resident_policy(staging::policy_on(http).await?)?;
    let level = api(
        http,
        reqwest::Method::GET,
        crate::dispatch::EDIT_LEVEL_PATH,
        None,
    )
    .await
    .unwrap_or_else(|error| {
        eprintln!("gate request {packet}: no edit level is handed ({error:#})");
        None
    });
    // A label-safe hint enters the template. Preparation binds the exact
    // approved branch as a string after parsing the resident's Job.
    let render_hint = format!("ask-{}", crate::gate::name_hint(&asked.branch));
    let job = crate::gate::render_job(manifest, &render_hint, packet, "")?;
    let job = crate::gate::hand_edit_level(&job, level.as_ref());
    renew_on(http, packet, now).await?;
    let (intent, _) = prepare_for_branch_on(
        http,
        packet,
        namespace,
        (&asked.head, &asked.mode),
        &job,
        Some(&asked.branch),
        now,
    )
    .await?;
    submission::submit_on(http, &intent, &json!({})).await?;
    Ok(())
}

/// Answer every waiting request, oldest first. One that cannot be taken
/// keeps the reason on its packet, is asked again on the next pass, and
/// stops no other.
pub(super) async fn pass(
    http: &Doors<'_>,
    namespace: &str,
    manifest: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> Value {
    let read = async {
        // The door filters metadata by string values only, and a request
        // is an object, so the open gates are read as every pass reads them.
        let mut report = supervisor::Report::default();
        supervisor::pages(http, "kind=gate-run&status=open", &mut report).await
    };
    let mut asked = match read.await {
        Ok(rows) => rows.into_iter().filter(waits).collect::<Vec<_>>(),
        Err(error) => return json!({"error": format!("{error:#}")}),
    };
    if asked.is_empty() {
        return json!({"submitted": [], "refused": []});
    }
    asked.sort_by_key(|row| row["created_at"].as_str().map(str::to_owned));
    let manifest = std::fs::read_to_string(manifest)
        .with_context(|| format!("reading runner manifest {}", manifest.display()));
    let (mut submitted, mut refused) = (Vec::new(), Vec::new());
    for row in &asked {
        let answered = match &manifest {
            Ok(text) => answer_on(http, row, namespace, text, now).await,
            Err(error) => Err(anyhow::anyhow!("{error:#}")),
        };
        let Err(error) = answered else {
            submitted.push(row["id"].clone());
            continue;
        };
        let why = format!("{error:#}");
        let id = row["id"].as_str().unwrap_or_default();
        if row.pointer(&format!("/metadata/{REFUSED}/reason")) != Some(&json!(why)) {
            let body = json!({REFUSED: {"reason": why, "at": now}});
            let path = format!("/api/jobs/{id}/metadata");
            if let Err(error) = api(http, reqwest::Method::PATCH, &path, Some(body)).await {
                eprintln!("gate request {id}: its reason was not written ({error:#})");
            }
        }
        refused.push(json!({"packet": id, "reason": why}));
    }
    json!({"submitted": submitted, "refused": refused})
}

/// Wait for the conductor to submit the request, and answer its receipt.
/// `Ok(None)` when `wait` runs out: the request stands.
pub(super) async fn answered_on(
    http: &Doors<'_>,
    packet: &str,
    wait: Duration,
    poll: Duration,
) -> Result<Option<Receipt>> {
    let began = tokio::time::Instant::now();
    let mut said = None;
    loop {
        let row = read_on(http, packet).await?;
        let md = row.get("metadata").context("gate packet has no metadata")?;
        if md.get(submission::KEY).is_some() {
            return submission::original_on(http, packet)
                .await
                .map(|(_, receipt)| Some(receipt));
        }
        if let Some(why) = launch_target_refusal(packet, &row) {
            bail!(why);
        }
        let why = md
            .pointer(&format!("/{REFUSED}/reason"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if why.is_some() && why != said {
            eprintln!(
                "boss gate: the conductor has not taken gate-run {packet}: {}",
                why.as_deref().unwrap_or_default()
            );
            said = why;
        }
        if began.elapsed() >= wait {
            return Ok(None);
        }
        tokio::time::sleep(poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(branch: &str, facts: Value) -> Value {
        json!({(KEY): {
            "contract_version": CONTRACT,
            "command": Uuid::new_v4(),
            "requested_by": "agent-test",
            "branch": branch,
            "head": "a".repeat(40),
            "mode": "full",
            "facts": facts,
        }})
    }

    #[test]
    fn asked_data_refuses_invalid_branch_names() {
        assert!(on(&request("not a branch", json!({}))).is_err());
        assert!(on(&request("fix/ordinary.branch", json!({}))).is_ok());
    }

    #[test]
    fn asked_data_accepts_only_defined_submission_facts() {
        assert!(on(&request("fix/ordinary", json!({"comment": "draft"}))).is_err());
        assert!(
            on(&request(
                "fix/ordinary",
                json!({"gate_queue_selection": "explicit-submit"})
            ))
            .is_ok()
        );
    }
}
