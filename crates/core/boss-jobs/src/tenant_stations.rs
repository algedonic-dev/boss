//! A tenant's own stations: `seeds/stations.toml` of a tenant directory
//! (backlog 15d97715).
//!
//! WHY. On 2026-11-30 two stations, a department and the team standing
//! in it, were declared at the live door because a tenant had nowhere to
//! say them: the contract named no stations file. They were on no source,
//! so a rebuilt instance or an export lost them, and a tenant workflow
//! naming one as its owner could not pass `boss tenant check`, which
//! judged owners against the platform's bundle alone.
//!
//! WHAT A TENANT MAY SAY. A place: a name, a title, an id, the station it
//! stands in, which packets it holds, its line and its box on the floor
//! ([`DECLARABLE`]). NEVER CAPACITY. What a station holds of a pool, its
//! seats, the automaton that operates it and the capability its claim
//! door asks are the platform's and the operator's to set, so every other
//! key is refused by name. And never another row's name: a row the
//! platform ships is the platform's.
//!
//! THE SAME GATES. A row is read by [`crate::seed_loader::parse_stations`]
//! with the viability lint it runs, and the rows are judged together by
//! [`crate::stations::gate_publish`] (the publish door's own) and
//! [`crate::station_tree::validate_station_tree`] (the platform seed's)
//! in [`judge`]. `boss tenant check` runs it over the platform's bundle
//! and `boss tenant publish` runs it again over the live rows, before its
//! first write.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};

use crate::stations::{StationKind, StationMode, StationSpec};

/// Every key a `[[station]]` of a tenant may carry. `version` and
/// `status` are the instance's: the door lands a tenant's row, and an
/// operator's later version is kept.
pub const DECLARABLE: &[&str] = &[
    "name",
    "title",
    "kind",
    "id",
    "parent",
    "mode",
    "predicate",
    "discipline",
    "terminal_window_days",
    "line",
    "placement",
    "lens",
];

/// Read `seeds/stations.toml`: each row alone. What the rows make
/// together is [`judge`]'s.
pub fn load_stations_toml(path: &Path) -> Result<Vec<StationSpec>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    parse_stations_toml(&text, &path.display().to_string())
}

/// [`load_stations_toml`] over text.
pub fn parse_stations_toml(text: &str, source: &str) -> Result<Vec<StationSpec>, String> {
    let mut doc: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    if let Some(stray) = doc.keys().find(|k| k.as_str() != "station") {
        return Err(format!(
            "the loader reads [[station]] tables only; found `{stray}`"
        ));
    }
    let Some(rows) = doc.get_mut("station") else {
        return Ok(Vec::new());
    };
    let rows = rows
        .as_array_mut()
        .ok_or("`station` is not an array of tables; write [[station]]")?;
    let mut refused = Vec::new();
    for (i, row) in rows.iter_mut().enumerate() {
        let table = row
            .as_table_mut()
            .ok_or_else(|| format!("station[{i}] is not a table; write [[station]]"))?;
        let name = table
            .get("name")
            .and_then(toml::Value::as_str)
            .unwrap_or("(no name)")
            .to_string();
        let others = table
            .keys()
            .filter(|key| !DECLARABLE.contains(&key.as_str()));
        refused.extend(others.map(|key| {
            format!(
                "station `{name}` declares `{key}`, which is not a tenant's to declare: a tenant \
                 declares a place and no capacity, and what a station holds, seats or admits is \
                 set on the instance. The keys are {}",
                DECLARABLE.join(", ")
            )
        }));
        table.insert("version".into(), toml::Value::Integer(1));
        table.insert("status".into(), toml::Value::String("active".into()));
    }
    if !refused.is_empty() {
        return Err(refused.join("; "));
    }
    let text = toml::to_string(&doc).map_err(|e| e.to_string())?;
    let specs = crate::seed_loader::parse_stations(&text, source).map_err(|e| e.to_string())?;
    let refused: Vec<String> = specs.iter().flat_map(shape_problems).collect();
    if refused.is_empty() {
        Ok(specs)
    } else {
        Err(refused.join("; "))
    }
}

/// What a tenant's row must be, read on its own.
fn shape_problems(spec: &StationSpec) -> Vec<String> {
    let name = spec.name.as_str();
    let slug = !name.is_empty()
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    [
        (
            slug,
            "its name is not a slug (lowercase letters, digits and hyphens): a name is one \
             segment of an address",
        ),
        (
            spec.kind == StationKind::Group,
            "its kind is not `group`: every other kind is the platform's",
        ),
        (
            spec.mode == Some(StationMode::Standing),
            "its mode is not `standing`: an ad hoc station is made for one claim, never declared",
        ),
        (
            spec.id.is_some(),
            "it declares no `id`, so it stands outside the station tree",
        ),
        (
            spec.parent.is_some(),
            "it declares no `parent`: a tenant's station stands in another one, and the root is \
             the platform's",
        ),
    ]
    .into_iter()
    .filter(|(holds, _)| !holds)
    .map(|(_, why)| format!("station `{name}`: {why}"))
    .collect()
}

/// Every way `rows` fail to stand among `among` (the platform's bundle at
/// the check, the live rows at the publish), one refusal each.
///
/// The tree is judged with every allocation taken off: no row of `rows`
/// holds one ([`DECLARABLE`]), so a tenant's row cannot change that sum and
/// this needs no pool. What is already wrong in `among` is not `rows`'
/// to answer for and is not named.
pub fn judge(rows: &[StationSpec], among: &[StationSpec]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if rows[..i].iter().any(|r| r.name == row.name) {
            out.push(format!("station `{}` is declared twice", row.name));
        }
        if among.iter().any(|r| r.name == row.name) {
            out.push(format!(
                "station `{}` already has a row that is not this file's: a tenant's station \
                 never replaces one",
                row.name
            ));
        }
    }
    if !out.is_empty() {
        return out;
    }
    let bare = |s: &StationSpec| StationSpec {
        allocation: BTreeMap::new(),
        borrow_limit: BTreeMap::new(),
        host_budgets: BTreeMap::new(),
        ..s.clone()
    };
    let before: Vec<StationSpec> = among.iter().map(bare).collect();
    let after: Vec<StationSpec> = before.iter().cloned().chain(rows.iter().cloned()).collect();
    for row in rows {
        if let Err(problems) = crate::stations::gate_publish(row, &after, &[]) {
            out.extend(problems.iter().map(ToString::to_string));
        }
    }
    let standing = crate::station_tree::validate_station_tree(&before, &[]);
    out.extend(
        crate::station_tree::validate_station_tree(&after, &[])
            .into_iter()
            .filter(|p| !standing.contains(p)),
    );
    out
}

/// `rows` with each one after the station it stands in, so the door never
/// meets a parent it does not hold yet. Ties keep the file's order.
pub fn parents_first(rows: &[StationSpec]) -> Vec<StationSpec> {
    let parent_of = |id: &str| {
        rows.iter()
            .find(|r| r.id.as_deref() == Some(id))
            .and_then(|r| r.parent.as_deref())
    };
    let depth = |row: &StationSpec| {
        // Bounded by the rows, so a cycle ([`judge`] refuses it) ends.
        std::iter::successors(row.parent.as_deref(), |id| parent_of(id))
            .take(rows.len() + 1)
            .count()
    };
    let mut out = rows.to_vec();
    out.sort_by_key(depth);
    out
}

/// `spec` as a tenant declares it: [`DECLARABLE`], nulls and the default
/// discipline left out. What the publish compares a held row by and what
/// the export writes, so the two cannot disagree on what the file says.
pub fn declaration(spec: &StationSpec) -> Map<String, Value> {
    let Ok(Value::Object(all)) = serde_json::to_value(spec) else {
        return Map::new();
    };
    let default = serde_json::to_value(crate::station_queue::default_discipline()).ok();
    all.into_iter()
        .filter(|(k, v)| {
            DECLARABLE.contains(&k.as_str())
                && !v.is_null()
                && !(k == "discipline" && Some(v) == default.as_ref())
        })
        .collect()
}

/// The declarable fields `declared` and `held` read differently.
pub fn differs(declared: &StationSpec, held: &StationSpec) -> Vec<String> {
    let (a, b) = (declaration(declared), declaration(held));
    DECLARABLE
        .iter()
        .filter(|k| a.get(**k) != b.get(**k))
        .map(|k| (*k).to_string())
        .collect()
}

/// The live rows a tenant's file carries, as declarations, parents first
/// and then by name; and one line per thing the file cannot say.
///
/// WHOSE ROWS. A station row marks no owner, so the tenant's are the
/// rows of the tree that `platform` does not ship. A row a tenant could
/// not declare (another kind, an ad hoc one, one standing in such a row) is
/// left out BY NAME, and so is each field of an exported row that is not
/// the file's: the file is never shorter than the instance in silence.
pub fn exportable(
    live: &[StationSpec],
    platform: &[StationSpec],
) -> (Vec<Map<String, Value>>, Vec<String>) {
    let mut own: Vec<StationSpec> = live
        .iter()
        .filter(|s| s.id.is_some() && !platform.iter().any(|p| p.name == s.name))
        .cloned()
        .collect();
    own.sort_by(|a, b| a.name.cmp(&b.name));
    let mut ids: Vec<&str> = platform.iter().filter_map(|p| p.id.as_deref()).collect();
    let (mut rows, mut notes) = (Vec::new(), Vec::new());
    let own = parents_first(&own);
    for spec in &own {
        let mut problems = shape_problems(spec);
        if let Some(parent) = spec.parent.as_deref()
            && !ids.contains(&parent)
        {
            problems.push(format!(
                "station `{}`: it stands in {parent}, which this file does not hold",
                spec.name
            ));
        }
        if !problems.is_empty() {
            notes.push(format!("not exported: {}", problems.join("; ")));
            continue;
        }
        ids.extend(spec.id.as_deref());
        let beyond: Vec<String> = serde_json::to_value(spec)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|(k, v)| {
                !DECLARABLE.contains(&k.as_str())
                    && !["version", "status", "created_at"].contains(&k.as_str())
                    && !v.is_null()
            })
            .map(|(k, _)| k)
            .collect();
        if !beyond.is_empty() {
            notes.push(format!(
                "station `{}`: {} not exported, the instance's and not a tenant's to declare",
                spec.name,
                beyond.join(", ")
            ));
        }
        rows.push(declaration(spec));
    }
    (rows, notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "root-id";
    const FLOOR: &str = "floor-id";

    fn platform() -> Vec<StationSpec> {
        crate::seed_loader::parse_stations(
            "[[station]]\nname = \"company\"\nversion = 1\nstatus = \"active\"\ntitle = \"Company\"\n\
             kind = \"group\"\nid = \"root-id\"\nmode = \"standing\"\n\
             predicate = { tags_any = [\"station:company\"] }\n\
             [[station]]\nname = \"floor\"\nversion = 3\nstatus = \"active\"\ntitle = \"Floor\"\n\
             kind = \"group\"\nid = \"floor-id\"\nparent = \"root-id\"\nmode = \"standing\"\n\
             allocation = { \"host:a\" = 2 }\nplacement = { x = 0, y = 0, w = 100, h = 100 }\n\
             predicate = { tags_any = [\"station:floor\"] }\n",
            "platform",
        )
        .unwrap()
    }

    fn row(name: &str, id: &str, parent: &str, extra: &str) -> String {
        format!(
            "[[station]]\nname = \"{name}\"\ntitle = \"T\"\nkind = \"group\"\nid = \"{id}\"\n\
             parent = \"{parent}\"\nmode = \"standing\"\n\
             predicate = {{ tags_any = [\"station:{name}\"] }}\n{extra}\n"
        )
    }

    fn parse(text: &str) -> Result<Vec<StationSpec>, String> {
        parse_stations_toml(text, "seeds/stations.toml")
    }

    fn judged(text: &str) -> Vec<String> {
        judge(&parse(text).unwrap(), &platform())
    }

    #[test]
    fn a_tenants_stations_stand_under_the_platforms_and_each_other() {
        let text = row("team", "team-id", "dept-id", "") + &row("dept", "dept-id", ROOT, "");
        assert_eq!(judged(&text), Vec::<String>::new());
        let names: Vec<String> = parents_first(&parse(&text).unwrap())
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["dept", "team"], "the parent is published first");
        assert!(parse("# none yet\n").unwrap().is_empty());
    }

    /// Every key a platform row carries that a tenant may not is refused
    /// by name. The keys are read off the rows, so a capacity key a row
    /// gains is covered the day it lands; the named four are the control
    /// that the bundle still spells them.
    #[test]
    fn a_tenant_declares_no_capacity() {
        let mut keys = std::collections::BTreeSet::new();
        for file in std::fs::read_dir(crate::station_seed::platform_stations_path()).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_none_or(|e| e != "toml") {
                continue;
            }
            let doc: toml::Table =
                toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            for station in doc["station"].as_array().unwrap() {
                keys.extend(station.as_table().unwrap().keys().cloned());
            }
        }
        keys.retain(|k| !DECLARABLE.contains(&k.as_str()));
        for named in [
            "allocation",
            "automaton",
            "borrow_limit",
            "capacity",
            "feed_limit",
            "feeds",
        ] {
            assert!(keys.contains(named), "{named}: {keys:?}");
        }
        keys.extend(["capability", "edges", "nmae"].map(String::from));
        for key in keys {
            let why = parse(&row("dept", "dept-id", ROOT, &format!("{key} = 1"))).unwrap_err();
            assert!(
                why.contains("`dept`")
                    && why.contains(&format!("`{key}`"))
                    && why.contains("no capacity"),
                "{key}: {why}"
            );
        }
    }

    #[test]
    fn a_row_that_is_not_a_place_in_the_tree_is_refused() {
        for (from, to, says) in [
            ("kind = \"group\"", "kind = \"constraint\"", "not `group`"),
            ("mode = \"standing\"", "mode = \"ad-hoc\"", "not `standing`"),
            ("parent = \"root-id\"\n", "", "no `parent`"),
            ("name = \"dept\"", "name = \"q.owner.task\"", "q.owner.task"),
            ("name = \"dept\"", "name = \"a/b\"", "not a slug"),
        ] {
            let text = row("dept", "dept-id", ROOT, "").replace(from, to);
            let why = parse(&text).unwrap_err();
            assert!(why.contains(says), "{to}: {why}");
        }
        let why =
            parse(&row("dept", "dept-id", ROOT, "").replace("id = \"dept-id\"\n", "")).unwrap_err();
        assert!(why.contains("no `id`"), "{why}");
        let why = parse("[[stations]]\nname = \"a\"\n").unwrap_err();
        assert!(why.contains("`stations`"), "{why}");
    }

    #[test]
    fn rows_that_do_not_make_one_tree_are_refused() {
        let cases = [
            (row("floor", "dept-id", ROOT, ""), "never replaces"),
            (row("dept", FLOOR, ROOT, ""), "an id names one station"),
            (row("dept", "dept-id", "nowhere", ""), "nowhere"),
            (
                row("a", "a-id", "b-id", "") + &row("b", "b-id", "a-id", ""),
                "stand in a cycle",
            ),
            (
                row("a", "a-id", ROOT, "") + &row("a", "b-id", ROOT, ""),
                "declared twice",
            ),
            (
                row(
                    "a",
                    "a-id",
                    ROOT,
                    "placement = { x = 50, y = 50, w = 100, h = 100 }",
                ),
                "overlaps",
            ),
        ];
        for (text, says) in cases {
            let problems = judged(&text);
            assert!(
                problems.iter().any(|p| p.contains(says)),
                "{says}: {problems:?}"
            );
        }
    }

    /// The platform's own bundle has allocations, and this has no pool to
    /// judge them by: a row under it is judged, the sum is not.
    #[test]
    fn what_the_platform_already_holds_is_not_the_tenants_to_answer_for() {
        assert!(
            !crate::station_tree::validate_station_tree(&platform(), &[]).is_empty(),
            "control: with no pools the platform's allocation is refused"
        );
        assert_eq!(
            judged(&row("dept", "dept-id", FLOOR, "")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_export_is_what_the_loader_reads_and_names_what_it_leaves_out() {
        let text =
            row("dept", "dept-id", ROOT, "line = \"it\"") + &row("team", "team-id", "dept-id", "");
        let declared = parse(&text).unwrap();
        let mut live: Vec<StationSpec> = platform();
        live.extend(declared.iter().cloned().map(|mut s| {
            s.version = 4;
            s
        }));
        live[2].capacity = Some(2);
        live[2].feed_limit = Some(6);
        live[2].feeds = vec!["gates".into()];
        let mut adhoc = declared[0].clone();
        adhoc.name = "adhoc".into();
        adhoc.id = Some("adhoc-id".into());
        adhoc.mode = Some(StationMode::AdHoc);
        let mut under = declared[0].clone();
        under.name = "under".into();
        under.id = Some("under-id".into());
        under.parent = Some("adhoc-id".into());
        let mut projected = declared[0].clone();
        projected.name = "q.owner.task".into();
        projected.id = None;
        projected.parent = None;
        live.extend([adhoc, under, projected]);

        let (rows, notes) = exportable(&live, &platform());
        let doc = toml::to_string(&serde_json::json!({ "station": rows })).unwrap();
        assert_eq!(parse(&doc).unwrap(), declared);
        for (spec, held) in declared.iter().zip(&live[2..4]) {
            assert_eq!(differs(spec, held), Vec::<String>::new());
        }
        assert_eq!(notes.len(), 3, "{notes:?}");
        for says in ["`dept`: capacity, feed_limit, feeds", "`adhoc`", "`under`"] {
            assert!(notes.iter().any(|n| n.contains(says)), "{says}: {notes:?}");
        }
        let mut moved = declared[1].clone();
        moved.parent = Some(ROOT.into());
        moved.title = "Other".into();
        assert_eq!(differs(&declared[1], &moved), ["title", "parent"]);
    }
}
