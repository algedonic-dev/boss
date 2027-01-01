//! `boss station route <file>`: a parent station's reviewed routes go live
//! (backlog 4d416279; design ac03ddee D3).
//!
//! THE FILE IS WHAT WAS REVIEWED, so it is the only input: the rules
//! arrive on main in a car, and this sends that file whole.
//!
//! JUDGED BEFORE ANYTHING IS WRITTEN, by the rule the door uses
//! ([`StationRouteSet::validate`]) over the live rows. A saved draft fixes
//! its version for good, so a set the door would refuse to publish must not
//! be saved first. The door judges again in the transaction that writes.
//!
//! A route into a protected station is David's to release (design ac03ddee
//! D9). This verb refuses such a set and saves no draft of it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use boss_jobs::StationSpec;
use boss_jobs::registry::WorkflowSpec;
use boss_jobs::station_frames::DEFAULT_ADMISSION_WORKFLOW;
use boss_jobs::station_routes::{StationRoute, StationRouteSet};
use reqwest::Method;
use serde_json::{Value, json};

use crate::steps::Wire;

/// Where a rule sends a packet back to the station that sent it here.
const RETURN: &str = "return";
const DRAFTS: &str = "/api/stations/routing-drafts";

pub(crate) async fn publish(file: &Path, dry_run: bool) -> Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| format!("{}", file.display()))?;
    let set: StationRouteSet =
        toml::from_str(&text).with_context(|| format!("{}", file.display()))?;
    println!("{}", publish_on(&Wire::live()?, &set, dry_run).await?);
    Ok(())
}

async fn publish_on(wire: &Wire, set: &StationRouteSet, dry_run: bool) -> Result<String> {
    let version = set.version;
    let stations = stations(wire).await?;
    let names = Names(&stations);
    let parent = names.of(&set.parent);
    let live = live(wire, &set.parent).await?;
    let over = match &live {
        Some(live) if live == set => {
            return Ok(format!(
                "boss station: {parent}'s routes v{version} are live already; nothing was written"
            ));
        }
        Some(live) if live.version >= version => bail!(
            "{parent}'s routes v{} are live, and this file is v{version} and reads otherwise. A \
             live version is never edited: name v{}",
            live.version,
            live.version + 1
        ),
        Some(live) => format!("over v{}", live.version),
        None => "the first".into(),
    };
    set.validate(&stations, &protocols_of(wire, set, &stations).await?)
        .map_err(|why| {
            anyhow::anyhow!("{parent}'s routes v{version} do not fit the live rows: {why}")
        })?;
    let protected = names.protected(set);
    if !protected.is_empty() {
        bail!(
            "{parent}'s routes v{version} send work into {}, and a route into a protected station \
             goes live only on David's release. Nothing was written",
            protected.join(", ")
        );
    }
    let rules: String = set
        .rules
        .iter()
        .map(|rule| format!("\n  {}", names.words(rule)))
        .collect();
    if dry_run {
        return Ok(format!(
            "boss station: {parent}'s routes v{version} ({over}) fit the live rows; nothing was \
             written.{rules}"
        ));
    }

    let drafted = wire
        .call(Method::POST, DRAFTS, Some(serde_json::to_value(set)?))
        .await
        .with_context(|| {
            format!(
                "nothing went live. If v{version} was saved as a draft its rules are fixed, and \
                 this same file run again finishes it"
            )
        })?
        .context("the draft did not answer")?;
    let draft = drafted["event_id"]
        .as_str()
        .context("the draft names no event")?;
    let published = wire
        .call(
            Method::POST,
            &format!("{DRAFTS}/{}/{version}/publish", set.parent),
            Some(json!({"draft_event": draft})),
        )
        .await
        .with_context(|| {
            format!("v{version} is saved as a draft and is not live, unless a read shows it so")
        })?
        .context("the publish did not answer")?;
    // Said on every way out from here: no read serves it again.
    let standing = standing(&names, &published["standing_without_route"]);
    if live_is_not(wire, set).await.with_context(|| {
        format!(
            "{parent}'s routes v{version} were published and could not be read back. {standing}"
        )
    })? {
        bail!(
            "{parent}'s routes v{version} were published and are not what now reads as live. \
             {standing}"
        );
    }
    Ok(format!(
        "boss station: {parent}'s routes v{version} are live, {over}.{rules}\n{standing}"
    ))
}

/// Who the publish says stands at the parent without a route: the
/// server's `StandingAtParent`, or why it was not read or not told.
fn standing(names: &Names<'_>, answer: &Value) -> String {
    if let Some(why) = answer["withheld"].as_str() {
        return format!("Who stands there without a route was withheld: {why}");
    }
    let (Some(packets), Some(whole)) =
        (answer["packets"].as_array(), answer["read_whole"].as_bool())
    else {
        let why = answer["read_failed"]
            .as_str()
            .unwrap_or("the publish did not say");
        return format!("Who stands there without a route was not read: {why}");
    };
    let word = |packet: &Value, key: &str| packet[key].as_str().unwrap_or("unknown").to_string();
    let named: String = packets
        .iter()
        .map(|packet| {
            format!(
                "\n  {} ({} {})",
                word(packet, "job_id"),
                names.of(&word(packet, "child")),
                word(packet, "outcome")
            )
        })
        .chain(
            answer["unread"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|packet| {
                    format!(
                        "\n  {} stands there and its record did not read: {}",
                        word(packet, "job_id"),
                        word(packet, "why")
                    )
                }),
        )
        .collect();
    let whole_count = answer["total"].as_u64();
    let missed = whole_count.map_or("not every one was read".into(), |total| {
        format!("not every one was read: {} of {total}", packets.len())
    });
    match (named.is_empty(), whole) {
        (true, true) => "Nothing stood there without a route.".into(),
        (true, false) => {
            "No packet was found standing there without a route, and not every one was read.".into()
        }
        (false, true) => format!("Standing there without a route, and not moved:{named}"),
        (false, false) => {
            format!("Standing there without a route, and not moved ({missed}):{named}")
        }
    }
}

async fn live_is_not(wire: &Wire, set: &StationRouteSet) -> Result<bool> {
    Ok(live(wire, &set.parent).await?.as_ref() != Some(set))
}

async fn live(wire: &Wire, parent: &str) -> Result<Option<StationRouteSet>> {
    let reading = get(wire, &crate::station_publish::path(parent, "routes")?).await?;
    let live = reading
        .get("live")
        .context("the live routes' answer does not say whether any are live")?;
    serde_json::from_value(live.clone()).context("the live routes do not read")
}

async fn stations(wire: &Wire) -> Result<Vec<StationSpec>> {
    let mut reading = get(wire, "/api/stations").await?;
    serde_json::from_value(reading["data"].take()).context("the live stations do not read")
}

/// The protocols whose return contracts judge `set`: its parent's, and the
/// one each child of the parent admits with. The rule reads the parent's
/// only for a route that returns, so a parent that names none needs the
/// default live only then. A child that names none is judged by the default
/// once it is live (backlog 96101597), so its absence is an answer here:
/// the rule says what that leaves unjudged and what it refuses.
async fn protocols_of(
    wire: &Wire,
    set: &StationRouteSet,
    stations: &[StationSpec],
) -> Result<Vec<WorkflowSpec>> {
    let mut kinds = BTreeSet::new();
    for row in stations {
        if row.id.as_deref() == Some(set.parent.as_str()) {
            let returns = set.rules.iter().any(|rule| rule.to == RETURN);
            if returns || row.admits_with.is_some() {
                kinds.extend(row.admission_kind());
            }
        } else if row.parent.as_deref() == Some(set.parent.as_str()) {
            kinds.extend(row.admission_kind());
        }
    }
    let mut specs = Vec::new();
    for kind in kinds {
        let path = format!("/api/workflows/{kind}");
        let reading = if kind == DEFAULT_ADMISSION_WORKFLOW {
            let (status, body) = wire.call_answering(Method::GET, &path, None).await?;
            if status == reqwest::StatusCode::NOT_FOUND {
                continue;
            }
            if !status.is_success() {
                bail!("GET {path} -> {status}: {}", String::from_utf8_lossy(&body));
            }
            serde_json::from_slice(&body).with_context(|| format!("GET {path} is not JSON"))?
        } else {
            get(wire, &path).await?
        };
        specs.push(
            serde_json::from_value(reading)
                .with_context(|| format!("the live protocol {kind} does not read"))?,
        );
    }
    Ok(specs)
}

async fn get(wire: &Wire, path: &str) -> Result<Value> {
    wire.call(Method::GET, path, None)
        .await?
        .with_context(|| format!("GET {path} did not answer"))
}

/// The live rows, for saying a station by its name.
struct Names<'a>(&'a [StationSpec]);

impl Names<'_> {
    fn of(&self, id: &str) -> String {
        self.0
            .iter()
            .find(|row| row.id.as_deref() == Some(id))
            .map_or_else(|| id.into(), |row| row.name.clone())
    }

    fn words(&self, rule: &StationRoute) -> String {
        let to = match &rule.returns_as {
            Some(named) => format!("returned as {named}"),
            None => self.of(&rule.to),
        };
        format!("{} {} -> {to}", self.of(&rule.from), rule.outcome)
    }

    /// The protected stations `set` sends work into.
    fn protected(&self, set: &StationRouteSet) -> Vec<String> {
        let marked: BTreeMap<&str, String> = self
            .0
            .iter()
            .filter_map(|row| {
                let mark = row.trust_boundary?;
                Some((row.id.as_deref()?, format!("{} ({mark:?})", row.name)))
            })
            .collect();
        let sent: BTreeSet<&str> = set.rules.iter().map(|rule| rule.to.as_str()).collect();
        sent.into_iter()
            .filter_map(|id| marked.get(id).cloned())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rule::tests::serve;
    use axum::http::StatusCode;
    use boss_jobs::registry::platform_bundle_path;
    use boss_jobs::seed_loader::load_workflows;
    use boss_jobs::station_frames::{StandingAtParent, StandingWithoutRoute};
    use boss_jobs::station_seed::load_stations_beside;
    use clap::Parser;

    type Exchange = (Method, &'static str, Value, StatusCode, Value);

    const ROUTES: &str = "/api/stations/4c5ddf6c%2Db8ed%2D4776%2D98d9%2D2f99553317c5/routes";
    const PUBLISH: &str =
        "/api/stations/routing-drafts/4c5ddf6c-b8ed-4776-98d9-2f99553317c5/1/publish";

    /// The shipped routes, as version 1 whatever version the file is at:
    /// these cases are about the door, and each raise of the file would
    /// otherwise fail them on a number (gate 37a945af).
    fn shipped() -> StationRouteSet {
        let file = boss_testing::repo_root().join("infra/platform/station-routes/engineering.toml");
        let mut set: StationRouteSet =
            toml::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        set.version = 1;
        set
    }

    fn read(path: &'static str, answer: Value) -> Exchange {
        (Method::GET, path, Value::Null, StatusCode::OK, answer)
    }

    /// The shipped stations; the gates' row marked, when the case asks.
    fn rows(mark: Option<&str>) -> Exchange {
        let mut rows = load_stations_beside(Path::new(platform_bundle_path()))
            .unwrap()
            .unwrap();
        // The answer is short: the line alone.
        rows.retain(|row| {
            let parent = shipped().parent;
            row.id.as_ref() == Some(&parent)
                || row.parent.as_ref() == Some(&parent)
                || row.name == "algedonic"
        });
        let mut rows = json!(rows);
        if let Some(mark) = mark {
            let rows = rows.as_array_mut().unwrap();
            let gates = rows.iter_mut().find(|row| row["name"] == "gates");
            gates.unwrap()["trust_boundary"] = json!(mark);
        }
        read("/api/stations", json!({"data": rows}))
    }

    fn live_now(set: Option<&StationRouteSet>) -> Exchange {
        read(ROUTES, json!({"parent": shipped().parent, "live": set}))
    }

    const DEFAULT: &str = "/api/workflows/default-station-admission";

    /// The default protocol while no version of it is live.
    fn no_default() -> Exchange {
        let why = json!("not found");
        (
            Method::GET,
            DEFAULT,
            Value::Null,
            StatusCode::NOT_FOUND,
            why,
        )
    }

    /// The protocols of the parent and its children, in the order asked.
    /// Some of the children declare none, so the default is asked for too.
    fn protocols() -> Vec<Exchange> {
        let specs = load_workflows(platform_bundle_path()).unwrap();
        let named = [
            "/api/workflows/develop-a-change",
            "/api/workflows/load-a-change",
            "/api/workflows/make-a-change",
            "/api/workflows/marshal-a-car",
            "/api/workflows/test-a-change",
        ]
        .into_iter()
        .map(|path| {
            let spec = specs.iter().find(|spec| path.ends_with(&spec.kind));
            read(path, json!(spec.unwrap()))
        });
        [no_default()].into_iter().chain(named).collect()
    }

    fn wrote(path: &'static str, sent: Value, status: StatusCode, answer: Value) -> Exchange {
        (Method::POST, path, sent, status, answer)
    }

    fn judged() -> Vec<Exchange> {
        let mut all = vec![rows(None), live_now(None)];
        all.extend(protocols());
        all
    }

    /// What the server answers of an empty station: its own type, so this
    /// stub cannot answer in a shape no server has (review 5f8531e8 F1).
    fn nobody() -> Value {
        json!(StandingAtParent {
            read_whole: true,
            ..Default::default()
        })
    }

    fn drafted() -> Exchange {
        wrote(
            DRAFTS,
            json!(shipped()),
            StatusCode::OK,
            json!({"state": "draft", "event_id": "d1"}),
        )
    }

    #[test]
    fn the_command_line_names_a_file() {
        let parses = |args: &str| crate::Cli::try_parse_from(args.split(' ')).is_ok();
        assert!(parses("boss station route engineering.toml"));
        assert!(parses("boss station route engineering.toml --dry-run"));
        assert!(!parses("boss station route"));
    }

    #[tokio::test]
    async fn the_file_goes_live_whole_and_is_read_back() {
        let mut exchanges = judged();
        exchanges.extend([
            drafted(),
            wrote(
                PUBLISH,
                json!({"draft_event": "d1"}),
                StatusCode::OK,
                json!({"state": "live", "event_id": "p1", "standing_without_route": nobody()}),
            ),
            live_now(Some(&shipped())),
        ]);
        let (wire, pending) = serve(exchanges).await;
        let said = publish_on(&wire, &shipped(), false).await.unwrap();
        for words in [
            "engineering's routes v1 are live, the first",
            "gates red -> development",
            "loading-dock boarded -> returned as loaded",
            "Nothing stood there",
        ] {
            assert!(said.contains(words), "{words}: {said}");
        }
        assert!(pending.lock().unwrap().is_empty());
    }

    /// Who stands without a route is said as it was read: named, short of
    /// the whole, or not read at all.
    #[test]
    fn who_stands_without_a_route_is_said_as_it_was_read() {
        let rows: Vec<StationSpec> = serde_json::from_value(rows(None).4["data"].clone()).unwrap();
        let names = Names(&rows);
        let packet = StandingWithoutRoute {
            job_id: boss_core::job::JobId::new(),
            child: "a426acd5-4c77-4ec9-9686-c96cd59b53d7".into(),
            frame: uuid::Uuid::from_u128(1),
            outcome: "green".into(),
            pop_event: uuid::Uuid::from_u128(2),
            since: chrono::DateTime::UNIX_EPOCH,
            publication: None,
            version: None,
        };
        let id = packet.job_id.to_string();
        let said = |packets: Vec<StandingWithoutRoute>, read_whole: bool| {
            standing(
                &names,
                &json!(StandingAtParent {
                    total: packets.len() + usize::from(!read_whole),
                    packets,
                    unread: vec![],
                    read_whole,
                }),
            )
        };
        assert_eq!(said(vec![], true), "Nothing stood there without a route.");
        let one = said(vec![packet.clone()], true);
        for words in [&id, "gates", "green", "not moved"] {
            assert!(one.contains(words), "{words}: {one}");
        }
        assert!(!one.contains("not every"), "{one}");
        let packet_two = packet.clone();
        for cut in [said(vec![packet], false), said(vec![], false)] {
            assert!(cut.contains("not every"), "{cut}");
            assert!(!cut.contains("Nothing stood"), "{cut}");
        }
        assert!(said(vec![packet_two.clone()], false).contains("1 of 2"));
        let damaged = json!({"packets": [], "total": 1, "read_whole": false,
            "unread": [{"job_id": "p-9", "why": "undeliverable evidence"}]});
        let named = standing(&names, &damaged);
        for words in ["p-9", "undeliverable evidence", "0 of 1"] {
            assert!(named.contains(words), "{words}: {named}");
        }
        let kept = standing(&names, &json!({"withheld": "may not read every packet"}));
        assert!(
            kept.contains("withheld") && !kept.contains("Nothing stood"),
            "{kept}"
        );
        for unread in [json!({"read_failed": "the pool is shut"}), Value::Null] {
            let said = standing(&names, &unread);
            assert!(said.contains("was not read"), "{said}");
            assert!(!said.contains("Nothing stood"), "{said}");
        }
    }

    /// A parent that names no protocol is judged without the default one
    /// while no route returns to it: the door reads it only then.
    #[tokio::test]
    async fn a_parent_without_a_protocol_needs_none_until_a_route_returns() {
        let mut parent = rows(None).4["data"].as_array().unwrap().clone();
        parent.retain(|row| row["id"] == json!(shipped().parent));
        parent[0]["admits_with"] = Value::Null;
        let rows: Vec<StationSpec> = serde_json::from_value(json!(parent)).unwrap();
        let mut set = shipped();
        set.rules.retain(|rule| rule.to != RETURN);
        let (wire, _) = serve(vec![]).await;
        assert!(protocols_of(&wire, &set, &rows).await.unwrap().is_empty());
        let default = read(DEFAULT, protocols().remove(1).4);
        let (wire, pending) = serve(vec![default]).await;
        let read = protocols_of(&wire, &shipped(), &rows).await.unwrap();
        assert_eq!(read.len(), 1);
        assert!(pending.lock().unwrap().is_empty());
    }

    /// Backlog 96101597: the door asks a route for every outcome the live
    /// default returns for a child that declares no protocol, so this verb
    /// judges it before it saves a draft. Only the API's 404 says that no
    /// default is live; any other refusal stops here.
    #[tokio::test]
    async fn a_live_default_is_judged_for_the_children_that_name_no_protocol() {
        let staged = "infra/platform/workflows/default-station-admission.toml";
        let staged = load_workflows(boss_testing::repo_root().join(staged)).unwrap();
        let mut unread = no_default();
        unread.3 = StatusCode::SERVICE_UNAVAILABLE;
        for (default, says) in [
            (read(DEFAULT, json!(staged[0])), "`admitted`"),
            (unread, "503"),
        ] {
            let refused = default.3 != StatusCode::OK;
            let mut exchanges = judged();
            exchanges[2] = default;
            if refused {
                exchanges.truncate(3);
            }
            let (wire, pending) = serve(exchanges).await;
            // The shipped set routes all five; this one leaves one out.
            let mut short = shipped();
            short.rules.retain(|rule| rule.outcome != "admitted");
            let why = publish_on(&wire, &short, false).await.unwrap_err();
            assert!(format!("{why:#}").contains(says), "{why:#}");
            assert!(pending.lock().unwrap().is_empty(), "{says}");
        }
    }

    #[tokio::test]
    async fn a_dry_run_and_a_set_that_is_live_already_write_nothing() {
        for (exchanges, dry_run, says) in [
            (judged(), true, "nothing was written"),
            (
                vec![rows(None), live_now(Some(&shipped()))],
                false,
                "live already",
            ),
        ] {
            let (wire, pending) = serve(exchanges).await;
            let said = publish_on(&wire, &shipped(), dry_run).await.unwrap();
            assert!(said.contains(says), "{said}");
            assert!(pending.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_set_the_door_would_refuse_is_never_drafted() {
        let mut uncovered = shipped();
        uncovered.rules.retain(|rule| rule.outcome != "lost");
        let mut other = shipped();
        other.rules.pop();
        let mut newer = shipped();
        newer.version = 2;
        let mut marked = vec![rows(Some("policy")), live_now(None)];
        marked.extend(protocols());
        for (exchanges, set, says) in [
            (judged(), uncovered, "`lost`"),
            (
                vec![rows(None), live_now(Some(&other))],
                shipped(),
                "name v2",
            ),
            (
                vec![rows(None), live_now(Some(&newer))],
                shipped(),
                "name v3",
            ),
            (marked, shipped(), "gates (Policy)"),
        ] {
            let (wire, pending) = serve(exchanges).await;
            let why = publish_on(&wire, &set, false).await.unwrap_err();
            assert!(format!("{why:#}").contains(says), "{why:#}");
            assert!(pending.lock().unwrap().is_empty(), "{says}");
        }
    }

    /// The draft itself refused: nothing is live, and the same file is the
    /// way on.
    #[tokio::test]
    async fn a_refused_draft_says_that_nothing_went_live() {
        let mut refused = drafted();
        refused.3 = StatusCode::SERVICE_UNAVAILABLE;
        refused.4 = json!("no pool");
        let mut exchanges = judged();
        exchanges.push(refused);
        let (wire, pending) = serve(exchanges).await;
        let why = publish_on(&wire, &shipped(), false).await.unwrap_err();
        let why = format!("{why:#}");
        for says in ["nothing went live", "this same file run again", "no pool"] {
            assert!(why.contains(says), "{says}: {why}");
        }
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_draft_that_does_not_go_live_is_said() {
        let refused = wrote(
            PUBLISH,
            json!({"draft_event": "d1"}),
            StatusCode::CONFLICT,
            json!("another set went live"),
        );
        let taken = wrote(
            PUBLISH,
            json!({"draft_event": "d1"}),
            StatusCode::OK,
            json!({"state": "live", "event_id": "p1", "standing_without_route": nobody()}),
        );
        for (after, says) in [
            (vec![refused], "saved as a draft and is not live"),
            (
                vec![taken.clone(), live_now(None)],
                "not what now reads as live",
            ),
            // The answer of the publish outlives a read-back that fails.
            (
                vec![
                    taken,
                    (
                        Method::GET,
                        ROUTES,
                        Value::Null,
                        StatusCode::SERVICE_UNAVAILABLE,
                        json!("no pool"),
                    ),
                ],
                "v1 were published and could not be read back. Nothing stood there",
            ),
        ] {
            let mut exchanges = judged();
            exchanges.push(drafted());
            exchanges.extend(after);
            let (wire, pending) = serve(exchanges).await;
            let why = publish_on(&wire, &shipped(), false).await.unwrap_err();
            assert!(format!("{why:#}").contains(says), "{why:#}");
            assert!(pending.lock().unwrap().is_empty());
        }
    }
}
