//! `boss station publish` and `boss station revert`: a station's queue
//! order or feed limit goes live without a car (backlog 2e49ef93; David,
//! 2026-12-17: "Why is this not an immediate registry update?").
//!
//! TWO FIELDS AND NO MORE ([`EDITABLE`]). Who may claim, what admits, and
//! what a station holds still change by a car; the door refuses most of
//! those itself, and this verb refuses every one before a draft lands.
//!
//! THE ROW IS CARRIED AS THE SERVER SENT IT. The live row is read as JSON
//! and only the named values change on it, so a field this build does not
//! know goes back whole instead of being dropped.

use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde_json::{Map, Value};

use crate::steps::Wire;

/// What these verbs may change on a live station.
const EDITABLE: [&str; 2] = ["discipline", "feed_limit"];

/// The row's own bookkeeping: the registry writes these.
const BOOKKEEPING: [&str; 3] = ["version", "status", "created_at"];

/// The values a publish names. `feed_limit`: `Some(None)` removes it.
#[derive(Debug, Default)]
pub(crate) struct Change {
    pub(crate) feed_limit: Option<Option<i32>>,
    pub(crate) discipline: Option<Vec<String>>,
}

pub(crate) async fn publish(name: &str, change: Change, over: i32, dry_run: bool) -> Result<()> {
    println!(
        "{}",
        publish_on(&Wire::live()?, name, change, over, dry_run).await?
    );
    Ok(())
}

pub(crate) async fn revert(name: &str, to: i32, over: i32, dry_run: bool) -> Result<()> {
    println!(
        "{}",
        revert_on(&Wire::live()?, name, to, over, dry_run).await?
    );
    Ok(())
}

async fn publish_on(
    wire: &Wire,
    name: &str,
    change: Change,
    over: i32,
    dry_run: bool,
) -> Result<String> {
    let lineage = Lineage::read(wire, name).await?;
    let live = lineage.live_at(over)?;
    let mut next = live.clone();
    match change.feed_limit {
        Some(Some(limit)) => {
            next.insert("feed_limit".into(), limit.into());
        }
        Some(None) => {
            next.remove("feed_limit");
        }
        None => {}
    }
    if let Some(discipline) = change.discipline {
        next.insert("discipline".into(), discipline.into());
    }
    land(wire, &lineage, live, next, dry_run).await
}

async fn revert_on(wire: &Wire, name: &str, to: i32, over: i32, dry_run: bool) -> Result<String> {
    let lineage = Lineage::read(wire, name).await?;
    let live = lineage.live_at(over)?;
    let prior = lineage
        .rows
        .iter()
        .find(|row| version(row) == Some(to))
        .with_context(|| format!("station {name} has no v{to}"))?;
    if prior.get("status").and_then(Value::as_str) == Some("draft") {
        bail!("station {name} v{to} is a draft: it was never published, so nothing reverts to it");
    }
    land(wire, &lineage, live, prior.clone(), dry_run).await
}

/// Every version of one station, as the registry served them.
struct Lineage {
    name: String,
    rows: Vec<Map<String, Value>>,
}

impl Lineage {
    async fn read(wire: &Wire, name: &str) -> Result<Self> {
        let reading = wire
            .call(Method::GET, &path(name, "versions")?, None)
            .await?
            .context("the station's versions did not answer")?;
        Ok(Self {
            name: name.into(),
            rows: serde_json::from_value(reading).context("the station's versions do not read")?,
        })
    }

    fn live(&self) -> Option<&Map<String, Value>> {
        self.rows
            .iter()
            .find(|row| row.get("status").and_then(Value::as_str) == Some("active"))
    }

    /// The live row, when it is still the version the caller judged.
    fn live_at(&self, over: i32) -> Result<&Map<String, Value>> {
        let name = &self.name;
        let live = self.live().with_context(|| {
            format!("station {name} has no active version, and these verbs only replace one")
        })?;
        match version(live) {
            Some(v) if v == over => Ok(live),
            Some(v) => bail!(
                "station {name} v{v} is live, not v{over}: read it, then name the version you judged"
            ),
            None => bail!("station {name}: its live row names no version"),
        }
    }

    fn newest(&self) -> i32 {
        self.rows.iter().filter_map(version).max().unwrap_or(0)
    }
}

fn version(row: &Map<String, Value>) -> Option<i32> {
    row.get("version")?.as_i64()?.try_into().ok()
}

fn path(name: &str, rest: &str) -> Result<String> {
    // The URL parser treats even percent-encoded dot segments as navigation.
    if name.trim().is_empty() || matches!(name, "." | "..") {
        bail!("invalid station name {name:?}");
    }
    let name = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC);
    Ok(format!("/api/stations/{name}/{rest}"))
}

/// The fields two rows disagree on, the registry's own bookkeeping aside.
/// An absent key and a null one are the same answer.
fn differing(a: &Map<String, Value>, b: &Map<String, Value>) -> Vec<String> {
    let read = |row: &Map<String, Value>, key: &str| row.get(key).cloned().unwrap_or_default();
    a.keys()
        .chain(b.keys())
        .filter(|key| !BOOKKEEPING.contains(&key.as_str()))
        .filter(|key| read(a, key) != read(b, key))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Put `next`'s editable values live over `live`: refuse any other
/// difference, dry-run, draft, publish that draft by version, read back.
async fn land(
    wire: &Wire,
    lineage: &Lineage,
    live: &Map<String, Value>,
    next: Map<String, Value>,
    dry_run: bool,
) -> Result<String> {
    let name = &lineage.name;
    let over = version(live).unwrap_or_default();
    let changed = differing(live, &next);
    let elsewhere: Vec<&str> = changed
        .iter()
        .map(String::as_str)
        .filter(|field| !EDITABLE.contains(field))
        .collect();
    if !elsewhere.is_empty() {
        bail!(
            "station {name}: {} would change too, and these verbs change only {}. Every other \
             field changes by a car, in infra/platform/stations/{name}.toml",
            elsewhere.join(", "),
            EDITABLE.join(" and ")
        );
    }
    if changed.is_empty() {
        bail!("station {name} v{over} already reads that way; nothing to publish");
    }
    let next = Value::Object(Map::from_iter(
        live.iter()
            .filter(|(key, _)| !EDITABLE.contains(&key.as_str()))
            .chain(
                next.iter()
                    .filter(|(key, _)| EDITABLE.contains(&key.as_str())),
            )
            .map(|(key, value)| (key.clone(), value.clone())),
    ));
    let words = changed
        .iter()
        .map(|field| in_words(field, live.get(field), next.get(field)))
        .collect::<Vec<_>>()
        .join("; ");

    let dry = wire
        .call(Method::POST, "/api/stations/_validate", Some(next.clone()))
        .await?
        .context("the dry run did not answer")?;
    // The tree preview is advisory: a caller who may not read the pools is
    // told so, and the door judges the tree again at its write.
    if dry["ok"] != true || dry["tree_preview"]["ok"] == false {
        bail!("station {name}: the dry run refuses it, and nothing was drafted: {dry}");
    }
    if dry_run {
        return Ok(format!(
            "boss station: {name} over v{over} passes the dry run; nothing was written. {words}"
        ));
    }

    let drafted = wire
        .call(Method::POST, "/api/stations", Some(next.clone()))
        .await?
        .context("the draft did not answer")?;
    let draft = drafted["version"]
        .as_i64()
        .context("the draft names no version")?;
    let standing = format!("draft v{draft} of station {name} stands unpublished");
    if draft != i64::from(lineage.newest()) + 1 {
        bail!(
            "{standing}: another version landed after v{} was read, so what this would replace \
             was not judged. Read the station again",
            lineage.newest()
        );
    }
    wire.call(
        Method::POST,
        &path(name, &format!("versions/{draft}/publish"))?,
        None,
    )
    .await
    .with_context(|| format!("{standing}, unless a read shows it live"))?;

    let after = Lineage::read(wire, name).await?;
    let holds = after.live().is_some_and(|row| {
        version(row).map(i64::from) == Some(draft)
            && next
                .as_object()
                .is_some_and(|next| differing(row, next).is_empty())
    });
    if !holds {
        bail!("station {name}: v{draft} was published and is not what now reads as live");
    }
    Ok(format!(
        "boss station: {name} v{draft} is live, over v{over}. {words}\n\
         A deploy keeps it: the seed leaves a later live version alone. A car that next edits \
         infra/platform/stations/{name}.toml starts from this row, at v{} or above.",
        draft + 1
    ))
}

fn in_words(field: &str, from: Option<&Value>, to: Option<&Value>) -> String {
    let read = |value: Option<&Value>| value.filter(|v| !v.is_null()).cloned();
    match (field, read(from), read(to)) {
        ("feed_limit", Some(from), None) => format!(
            "This REMOVES the feed limit of {from}: no feeding station is held back for this one"
        ),
        (_, from, to) => {
            let say = |v: Option<Value>| v.map_or("none".into(), |v| v.to_string());
            format!("{field} {} -> {}", say(from), say(to))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rule::tests::serve;
    use axum::http::StatusCode;
    use clap::Parser;
    use serde_json::json;

    const VERSIONS: &str = "/api/stations/gates/versions";
    const VALIDATE: &str = "/api/stations/_validate";
    const DRAFTS: &str = "/api/stations";

    /// A live row holding a key this build has never heard of.
    fn row(version: i32, status: &str, limit: Option<i32>) -> Value {
        let mut row = json!({
            "name": "gates", "version": version, "status": status,
            "created_at": "2026-12-01T00:00:00Z", "discipline": ["age"],
            "capacity": 4, "a_later_builds_field": {"kept": true},
        });
        if let Some(limit) = limit {
            row["feed_limit"] = json!(limit);
        }
        row
    }

    fn limit(to: Option<i32>) -> Change {
        Change {
            feed_limit: Some(to),
            ..Change::default()
        }
    }

    fn versions(rows: Vec<Value>) -> (Method, &'static str, Value, StatusCode, Value) {
        (
            Method::GET,
            VERSIONS,
            Value::Null,
            StatusCode::OK,
            json!(rows),
        )
    }

    fn validated(sent: Value) -> (Method, &'static str, Value, StatusCode, Value) {
        (
            Method::POST,
            VALIDATE,
            sent,
            StatusCode::OK,
            json!({"ok": true, "problems": [], "tree_preview": {"ok": true, "problems": []}}),
        )
    }

    #[test]
    fn the_command_line_names_one_value_and_the_version_it_was_judged_against() {
        let parses = |args: &str| crate::Cli::try_parse_from(args.split(' ')).is_ok();
        assert!(parses(
            "boss station publish gates --feed-limit 8 --over v12"
        ));
        assert!(parses(
            "boss station publish gates --no-feed-limit --over 12"
        ));
        assert!(parses(
            "boss station publish gates --discipline priority,age --over 12 --dry-run"
        ));
        assert!(parses("boss station revert gates --to 12 --over 13"));
        for refused in [
            "boss station publish gates --over 12",
            "boss station publish gates --feed-limit 8",
            "boss station publish gates --feed-limit 0 --over 12",
            "boss station publish gates --feed-limit 8 --no-feed-limit --over 12",
            "boss station publish gates --discipline newest --over 12",
            "boss station publish gates --capacity 8 --over 12",
            "boss station revert gates --to 12",
        ] {
            assert!(!parses(refused), "{refused}");
        }
    }

    #[tokio::test]
    async fn a_feed_limit_goes_live_on_the_row_as_it_was_read_and_is_read_back() {
        let sent = row(12, "active", Some(8));
        let (wire, pending) = serve([
            versions(vec![
                row(11, "retired", Some(6)),
                row(12, "active", Some(6)),
            ]),
            validated(sent.clone()),
            (
                Method::POST,
                DRAFTS,
                sent,
                StatusCode::CREATED,
                row(13, "draft", Some(8)),
            ),
            (
                Method::POST,
                "/api/stations/gates/versions/13/publish",
                Value::Null,
                StatusCode::OK,
                row(13, "active", Some(8)),
            ),
            versions(vec![
                row(12, "retired", Some(6)),
                row(13, "active", Some(8)),
            ]),
        ])
        .await;
        let said = publish_on(&wire, "gates", limit(Some(8)), 12, false)
            .await
            .unwrap();
        assert!(said.contains("gates v13 is live, over v12"), "{said}");
        assert!(said.contains("feed_limit 6 -> 8"), "{said}");
        assert!(
            said.contains("infra/platform/stations/gates.toml"),
            "{said}"
        );
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn removing_the_limit_is_said_in_words_and_a_dry_run_writes_nothing() {
        let (wire, pending) = serve([
            versions(vec![row(12, "active", Some(6))]),
            validated(row(12, "active", None)),
        ])
        .await;
        let said = publish_on(&wire, "gates", limit(None), 12, true)
            .await
            .unwrap();
        assert!(said.contains("REMOVES the feed limit of 6"), "{said}");
        assert!(said.contains("dry run"), "{said}");
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn nothing_is_drafted_when_the_row_moved_is_unchanged_or_would_be_refused() {
        let live = || versions(vec![row(12, "active", Some(6))]);
        for (exchanges, change, over, says) in [
            (vec![live()], limit(Some(8)), 11, "v12 is live, not v11"),
            (vec![live()], limit(Some(6)), 12, "already reads that way"),
            (
                vec![versions(vec![row(12, "retired", Some(6))])],
                limit(Some(8)),
                12,
                "no active version",
            ),
            (
                vec![
                    live(),
                    (
                        Method::POST,
                        VALIDATE,
                        row(12, "active", Some(8)),
                        StatusCode::OK,
                        json!({"ok": true, "problems": [],
                               "tree_preview": {"ok": false, "problems": ["overdrawn"]}}),
                    ),
                ],
                limit(Some(8)),
                12,
                "overdrawn",
            ),
        ] {
            let (wire, pending) = serve(exchanges).await;
            let refused = publish_on(&wire, "gates", change, over, false)
                .await
                .unwrap_err();
            assert!(format!("{refused:#}").contains(says), "{refused:#}");
            assert!(pending.lock().unwrap().is_empty(), "{says}");
        }
    }

    #[tokio::test]
    async fn a_draft_the_door_will_not_publish_is_named_as_standing() {
        let sent = row(12, "active", Some(8));
        let before = || {
            vec![
                versions(vec![row(12, "active", Some(6))]),
                validated(sent.clone()),
            ]
        };
        // Another writer's version landed between the read and the draft.
        let mut raced = before();
        raced.push((
            Method::POST,
            DRAFTS,
            sent.clone(),
            StatusCode::CREATED,
            row(14, "draft", Some(8)),
        ));
        // The door judges again and refuses.
        let mut refused = before();
        refused.push((
            Method::POST,
            DRAFTS,
            sent.clone(),
            StatusCode::CREATED,
            row(13, "draft", Some(8)),
        ));
        refused.push((
            Method::POST,
            "/api/stations/gates/versions/13/publish",
            Value::Null,
            StatusCode::CONFLICT,
            json!("the tree is overdrawn"),
        ));
        for (exchanges, draft, says) in [
            (raced, "draft v14", "another version"),
            (refused, "draft v13", "overdrawn"),
        ] {
            let (wire, pending) = serve(exchanges).await;
            let error = publish_on(&wire, "gates", limit(Some(8)), 12, false)
                .await
                .unwrap_err();
            let error = format!("{error:#}");
            assert!(error.contains(draft) && error.contains(says), "{error}");
            assert!(pending.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_revert_republishes_the_prior_values_as_a_new_version() {
        let sent = row(13, "active", Some(6));
        let (wire, pending) = serve([
            versions(vec![
                row(12, "retired", Some(6)),
                row(13, "active", Some(8)),
            ]),
            validated(sent.clone()),
            (
                Method::POST,
                DRAFTS,
                sent,
                StatusCode::CREATED,
                row(14, "draft", Some(6)),
            ),
            (
                Method::POST,
                "/api/stations/gates/versions/14/publish",
                Value::Null,
                StatusCode::OK,
                row(14, "active", Some(6)),
            ),
            versions(vec![row(14, "active", Some(6))]),
        ])
        .await;
        let said = revert_on(&wire, "gates", 12, 13, false).await.unwrap();
        assert!(said.contains("gates v14 is live, over v13"), "{said}");
        assert!(said.contains("feed_limit 8 -> 6"), "{said}");
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_revert_refuses_a_version_that_differs_in_anything_else_or_never_went_live() {
        let mut less_capacity = row(12, "retired", Some(6));
        less_capacity["capacity"] = json!(3);
        for (prior, says) in [
            (less_capacity, "capacity"),
            (row(12, "draft", Some(6)), "never published"),
            (row(9, "retired", Some(6)), "no v12"),
        ] {
            let (wire, pending) = serve([versions(vec![prior, row(13, "active", Some(8))])]).await;
            let refused = revert_on(&wire, "gates", 12, 13, false).await.unwrap_err();
            assert!(format!("{refused:#}").contains(says), "{refused:#}");
            assert!(pending.lock().unwrap().is_empty());
        }
    }
}
