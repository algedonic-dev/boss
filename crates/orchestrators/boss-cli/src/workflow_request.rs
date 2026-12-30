//! `boss workflow request <kind> <seeds/workflows.toml>` — ask the
//! platform owner to publish one TENANT protocol whose live row asks for
//! a passkey (backlog 6c9e0a57).
//!
//! WHY. `publish-tenant.sh` sends a tenant's rows unsigned, and the
//! server refuses an unsigned publish over a passkey-protected row. A
//! platform row has a road past that, the publish-a-protocol packet; a
//! tenant's had none, because the publish reads the platform checkout and
//! no tenant file is in it. So the row's own text rides on the packet, as
//! a resource pool's does (`boss pool request`, f399458f). The passkey
//! signs its sha256, `publish-workflow.sh` publishes exactly those bytes,
//! and the server judges the signature again.
//!
//! This files a question and publishes nothing. A tenant row that asks
//! for no passkey is refused here: publish-tenant is its road.

use anyhow::{Context, Result, anyhow, bail, ensure};
use boss_jobs::registry::WorkflowSpec;
use serde_json::{Value, json};

use crate::pool::{REQUEST_KIND, hex_sha256, row_diff, tree_sha_of};
use crate::workflow::{blocking_draft, blocking_draft_refusal, titles, workflow_row};

/// Where a tenant's protocols live in its own repository: the path the
/// approve step signs. `publish-workflow.sh` spells it as
/// `TENANT_ROWS_REL`, pinned equal below.
pub(crate) const TENANT_ROWS: &str = "seeds/workflows.toml";

pub async fn request(kind: &str, path: &std::path::Path) -> Result<()> {
    let wire = crate::steps::Wire::live()?;
    print!("{}", request_on(&wire, kind, path).await?);
    Ok(())
}

/// `kind`'s own `[[workflow]]` block out of a tenant's file, byte for
/// byte, without the comments that introduce the next block. A block is
/// taken by its header lines, so the caller reads it back: the block must
/// hold `kind`, alone.
pub(crate) fn block_of<'a>(text: &'a str, kind: &str) -> Result<&'a str> {
    let mut starts = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == "[[workflow]]" {
            starts.push(at);
        }
        at += line.len();
    }
    let ends = starts.iter().skip(1).copied().chain([text.len()]);
    let mut found = starts.iter().zip(ends).filter_map(|(&from, to)| {
        let block = &text[from..to];
        let doc: toml::Value = toml::from_str(block).ok()?;
        let rows = doc.get("workflow")?.as_array()?;
        (rows.len() == 1 && rows[0].get("kind")?.as_str()? == kind).then_some(block)
    });
    let block = found
        .next()
        .ok_or_else(|| anyhow!("the file holds no [[workflow]] block of kind `{kind}`"))?;
    ensure!(
        found.next().is_none(),
        "the file holds two [[workflow]] blocks of kind `{kind}`"
    );
    let mut kept = block.len();
    for line in block.split_inclusive('\n').rev() {
        let said = line.trim();
        if !(said.is_empty() || said.starts_with('#')) {
            break;
        }
        kept -= line.len();
    }
    Ok(&block[..kept])
}

/// A row as the owner reads its difference: one entry per field, and one
/// per field of each step, named by the step.
fn flat(spec: &WorkflowSpec) -> Result<Value> {
    let mut row = serde_json::to_value(spec)?;
    let fields = row
        .as_object_mut()
        .ok_or_else(|| anyhow!("a workflow row is not an object"))?;
    fields.remove("authoring_job_id");
    let steps = fields.remove("steps").unwrap_or_default();
    for step in steps.as_array().into_iter().flatten() {
        let title = step["title"].as_str().unwrap_or("?");
        for (key, value) in step.as_object().into_iter().flatten() {
            fields.insert(format!("step {title}, {key}"), value.clone());
        }
    }
    Ok(row)
}

/// The signed difference: every field the candidate changes, and every
/// step and field it drops. A field that is not set is left out of a
/// row, and [`row_diff`] reads only the fields the candidate has, so a
/// passkey taken off a step would go unsaid: each one is put back here
/// as null.
pub(crate) fn difference(live: &WorkflowSpec, next: &WorkflowSpec) -> Result<String> {
    let gone: Vec<&str> = live
        .steps
        .iter()
        .map(|old| old.title.as_str())
        .filter(|old| next.steps.iter().all(|new| new.title != *old))
        .collect();
    let (before, mut after) = (flat(live)?, flat(next)?);
    if let (Some(before), Some(after)) = (before.as_object(), after.as_object_mut()) {
        for key in before.keys() {
            if !gone.iter().any(|t| key.starts_with(&format!("step {t}, "))) {
                after.entry(key.clone()).or_insert(Value::Null);
            }
        }
    }
    let gone: String = gone
        .iter()
        .map(|t| format!("step {t}: REMOVED\n"))
        .collect();
    let changed = row_diff(Some(&before), &after);
    Ok(
        if gone.is_empty() || !changed.starts_with("no field differs") {
            gone + &changed
        } else {
            gone
        },
    )
}

/// The verb against an explicit wire: the seam its test drives.
pub(crate) async fn request_on(
    wire: &crate::steps::Wire,
    kind: &str,
    path: &std::path::Path,
) -> Result<String> {
    ensure!(
        path.ends_with(TENANT_ROWS),
        "{} is not a tenant's {TENANT_ROWS}: a platform protocol's packet is filed by \
         publish-drift after a converge, from the converged tree",
        path.display()
    );
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let row_toml = block_of(&text, kind)
        .with_context(|| path.display().to_string())?
        .to_owned();

    let get = |route: String| async move {
        wire.call(reqwest::Method::GET, &route, None)
            .await
            .with_context(|| format!("GET {route}"))
    };
    let live: WorkflowSpec = serde_json::from_value(workflow_row(
        get(format!("/api/workflows/{kind}"))
            .await?
            .unwrap_or_default(),
        &format!("GET /api/workflows/{kind}"),
    )?)
    .with_context(|| format!("the live {kind} row does not read as one"))?;

    // The signature moves no row between owners, so the file must be the
    // live owner's.
    let tenant_dir = path
        .parent()
        .and_then(std::path::Path::parent)
        .ok_or_else(|| anyhow!("{} has no tenant directory above it", path.display()))?;
    let tenant = crate::tenant::declared_tenant_id(tenant_dir).ok_or_else(|| {
        anyhow!(
            "{} has no tenant manifest that names its tenant, so nothing was filed",
            tenant_dir.display()
        )
    })?;
    ensure!(
        tenant == live.owning_team,
        "live {kind} v{} belongs to `{}` and this file is `{tenant}`'s: nothing was filed",
        live.version,
        live.owning_team
    );

    let judged = get(format!("/api/workflows/{kind}/passkey"))
        .await?
        .unwrap_or_default();
    match judged["protected"].as_bool() {
        Some(true) => {}
        Some(false) => bail!(
            "live {kind} v{} asks for no passkey, so it needs no packet: publish-tenant \
             publishes it. Nothing was filed",
            live.version
        ),
        None => bail!(
            "whether live {kind} v{} asks for a passkey was not answered, so nothing was filed: \
             {judged}",
            live.version
        ),
    }
    let versions = crate::train::rows(get(format!("/api/workflows/{kind}/versions")).await?)?;
    if let Some(stale) = blocking_draft(&versions, None) {
        bail!("{}", blocking_draft_refusal(kind, stale));
    }

    // Read exactly as the server will read the signed bytes.
    let next = boss_jobs::seed_loader::parse_workflows(&row_toml, &live.owning_team, TENANT_ROWS)?
        .into_iter()
        .find(|row| row.kind == kind)
        .ok_or_else(|| anyhow!("the block does not read as a {kind} row"))?;
    let diff = difference(&live, &next)?;
    ensure!(
        !diff.starts_with("no field differs"),
        "live {kind} v{} already says what the file says: nothing was filed",
        live.version
    );
    let sent = serde_json::to_value(&next)?;
    let verdict = wire
        .call(
            reqwest::Method::POST,
            "/api/workflows/_validate",
            Some(sent.clone()),
        )
        .await?
        .unwrap_or_default();
    match verdict["problems"].as_array() {
        Some(problems) if problems.is_empty() => {}
        _ => bail!("the row does not lint clean, so nothing was filed: {verdict}"),
    }
    let dry_run = format!("{kind} lints clean ({} steps)", titles(&sent).len());

    let actor = wire.caller_id().ok_or_else(|| {
        anyhow!("no actor to file as: name yourself with BOSS_ACTOR (CLAUDE.md §Doors)")
    })?;
    let sha = hex_sha256(row_toml.as_bytes());
    let body = json!({
        "kind": REQUEST_KIND,
        "status": "open",
        "owner_id": actor,
        "priority": "standard",
        "tags": [],
        "subject": {"subject_kind": "custom", "id": kind},
        "title": format!("Publish protocol {kind} over live v{}", live.version),
        "metadata": {
            "registry": "workflow",
            "row_name": kind,
            "protocol_kind": kind,
            "row_toml": row_toml,
            "spec_path": TENANT_ROWS,
            "spec_sha256": sha,
            "live_version": live.version.to_string(),
            "tree_sha": tree_sha_of(path),
            "dry_run": dry_run,
            "diff": diff,
            "filed_by": actor,
        },
    });
    let filed = wire
        .call(reqwest::Method::POST, "/api/jobs", Some(body))
        .await
        .context("filing the publish-a-protocol packet")?
        .unwrap_or_default();
    let id = filed["id"]
        .as_str()
        .ok_or_else(|| anyhow!("POST /api/jobs answered no id: {filed}"))?;
    Ok(format!(
        "{dry_run}\nboss workflow: filed {REQUEST_KIND} {id} for {kind} over live v{}, sha256 {}. \
         It waits for the platform owner's passkey at /ux/jobs/{id}\n{diff}",
        live.version,
        &sha[..12]
    ))
}

#[cfg(test)]
mod tests;
