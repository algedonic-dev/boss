//! The department registry, RUN against the real schema — the rows a
//! fresh instance gets, held equal to the codes the page march's
//! packets already carry (backlog 5987302f; design 32f18167, answered
//! by David 2026-09-19).
//!
//! THE FACT THAT LIVES TWICE (CLAUDE.md §9a). The department codes are
//! spelled in `apps/web/src/shell/nav-catalog.ts` as the `owner` field of
//! each catalogued route, and `apps/web/scripts/open-page-audits.ts`
//! turns that field into the `department` a page-audit packet carries.
//! On 2026-09-19 forty-seven such packets were opened carrying thirteen
//! distinct codes. This migration writes those codes a second time, as
//! rows. Nothing would notice them drifting: a packet whose department
//! code matches no row reads as a perfectly normal packet, and the
//! registry simply answers nothing when asked what owns the route. So
//! the two are pinned equal here — the expected set is DERIVED from the
//! two frontend files, never typed, and the actual set is read from a
//! database with every migration applied.
//!
//! WHOSE ROSTER IT IS (backlog 7edf0e97, 2026-09-25): these rows are
//! the brewery's, declared in its seeds/departments.toml and held equal
//! to the migration below, so a company's instance evicts them at its
//! first start and holds only the roster its own tenant publishes.
//!
//! WHICH ROSTER THE RUNNING SPA ASKS is the third test below (backlog
//! dc5788ba). Equal rosters prove nothing if the chrome bar reads a
//! different registry than the one pinned here, and until that car it
//! did.
//!
//! HOME IS NOT A ROW, deliberately. `home` is the fourteenth `owner` code
//! in the catalog and it is not a department: Home surfaces are
//! cross-cutting personal work, and IT is the department that builds
//! them. `open-page-audits.ts` already maps it — `departmentFor` sends
//! `home` (and `simulator`) to `HOME_DEPARTMENT`, which is `it` — which
//! is why none of the forty-seven packets carries `home`. A `home` row
//! would be a department no packet, employee or Job would ever name.
//! The mapping is pinned below so that "home is handled at one place"
//! stays true rather than becoming folklore.
//!
//! Never against production: TestDb refuses a server hosting a database
//! named `boss` (test_db.rs).

use boss_testing::{TestDb, repo_root};
use sqlx::Row;
use std::collections::BTreeSet;

const CATALOG: &str = "apps/web/src/shell/nav-catalog.ts";
const OPENER: &str = "apps/web/scripts/open-page-audits.ts";
const LOADER: &str = "libs/web-kit/src/session/departments.svelte.ts";
const DRAWER: &str = "libs/web-kit/src/session/classes.svelte.ts";

fn read(path: &str) -> String {
    std::fs::read_to_string(repo_root().join(path)).unwrap_or_else(|e| {
        panic!("{path}: {e} — the derivation cannot be read, so nothing here is a verdict")
    })
}

/// `HOME_DEPARTMENT` as the opener spells it: the department a Home
/// surface's packet names.
fn home_department(opener: &str) -> String {
    let marker = "export const HOME_DEPARTMENT = '";
    let rest = opener
        .split_once(marker)
        .unwrap_or_else(|| {
            panic!("{OPENER} no longer declares {marker}… — re-derive this test before trusting it")
        })
        .1;
    rest.split_once('\'')
        .expect("HOME_DEPARTMENT is an unterminated string literal")
        .0
        .to_string()
}

/// `STATION_OWNERS` as the opener spells it: the owners that are tier-1
/// stations with no department row yet (backlog 92bfcb04, IT retiring as
/// a department), whose pages' packets name `HOME_DEPARTMENT`.
fn station_owners(opener: &str) -> BTreeSet<String> {
    let marker = "export const STATION_OWNERS: ReadonlySet<string> = new Set([";
    let rest = opener
        .split_once(marker)
        .unwrap_or_else(|| {
            panic!("{OPENER} no longer declares {marker}… — re-derive this test before trusting it")
        })
        .1;
    let list = rest
        .split_once("])")
        .expect("STATION_OWNERS is an unterminated set literal")
        .0;
    let owners: BTreeSet<String> = list
        .split('\'')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect();
    // A control on an owner the opener is known to name, not a count.
    assert!(
        owners.contains("engineering"),
        "{OPENER}'s STATION_OWNERS yielded no `engineering` (read {owners:?}) — the spelling \
         changed and this test is reading nothing"
    );
    owners
}

/// The `owner` codes the catalog assigns its routes (its `app` field
/// until car 2 of design 8c3e9599 made one field of two) — every
/// department code the SPA knows, plus the two non-department codes the
/// opener maps away.
fn catalog_apps(catalog: &str) -> BTreeSet<String> {
    let apps: BTreeSet<String> = catalog
        .split("owner: '")
        .skip(1)
        .filter_map(|rest| rest.split_once('\'').map(|(code, _)| code.to_string()))
        .collect();
    // A control on codes the catalog is known to assign, not a count:
    // the count fell from fourteen to four when step 1 of design 01fa5bdf
    // removed the /ux business pages, and a count is what a parser that
    // read the wrong thing could still satisfy.
    // `it` owned IT's pages until backlog 92bfcb04 re-owned them by
    // their host stations; `engineering` is one of those owners now.
    for known in ["home", "engineering", "finance"] {
        assert!(
            apps.contains(known),
            "{CATALOG} yielded no `{known}` owner (read {apps:?}) — the spelling changed and \
             this test is reading nothing"
        );
    }
    apps
}

/// DEPARTMENTS WITH NO PAGE (step 1 of design 01fa5bdf, David
/// 2026-11-17: "the /ux business pages are removed"). Each is a
/// registry row whose catalog surfaces all went, so no page-audit packet
/// can carry it until a station's page is built for it; its tab lands on
/// its jobs view (nav-catalog `departmentLanding`). A named set, never a
/// count: a code here that regains a catalog surface fails the test
/// below and must leave the list.
const PAGELESS_DEPARTMENTS: &[&str] = &[
    "distribution",
    "executive",
    "maintenance",
    "marketing",
    "people",
    "production",
    "qa",
    "service",
    "support",
    "warehouse",
];

/// `departmentFor` in the opener, in Rust: the department a route's
/// packet carries, given the `owner` the catalog assigned it. A station
/// owner with no department row (backlog 92bfcb04) maps to Home's
/// department, as `departmentFor` maps it.
fn department_for(app: &str, home: &str, stations: &BTreeSet<String>) -> String {
    match app {
        "home" | "simulator" => home.to_string(),
        other if stations.contains(other) => home.to_string(),
        other => other.to_string(),
    }
}

/// Every department code a page-audit packet can carry today.
fn expected_departments() -> BTreeSet<String> {
    let opener = read(OPENER);
    let home = home_department(&opener);
    let stations = station_owners(&opener);
    catalog_apps(&read(CATALOG))
        .iter()
        .map(|app| department_for(app, &home, &stations))
        .collect()
}

async fn codes(db: &TestDb, sql: &str) -> BTreeSet<String> {
    sqlx::query(sql)
        .fetch_all(&db.pool)
        .await
        .expect("query")
        .iter()
        .map(|r| r.get::<String, _>(0))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rows_are_exactly_the_codes_the_page_march_carries() {
    let db = TestDb::new().await;
    let carried = expected_departments();
    let pageless: BTreeSet<String> = PAGELESS_DEPARTMENTS.iter().map(|c| c.to_string()).collect();
    let both: Vec<&String> = carried.intersection(&pageless).collect();
    assert!(
        both.is_empty(),
        "{both:?} own a catalog surface again — take them off PAGELESS_DEPARTMENTS"
    );
    assert_eq!(
        codes(&db, "SELECT id FROM departments WHERE retired_at IS NULL").await,
        carried
            .union(&pageless)
            .cloned()
            .collect::<BTreeSet<String>>(),
        "the department registry and the codes page-audit packets carry (plus the named \
         departments with no page) have drifted — a packet whose department matches no row \
         reads as a normal packet, which is why this is a test and not a comment \
         ({CATALOG} + {OPENER})"
    );
}

/// WHICH ROSTER THE SPA READS — the other half of the pin above
/// (backlog dc5788ba, design 32f18167).
///
/// The test above holds the department ROWS equal to the codes the
/// catalog assigns and the opener carries. That is worth nothing if
/// the running SPA asks a different registry, and until this car it
/// did: the chrome bar derived its tabs from the employee Class drawer
/// — `(employee, *, department)`, the values an employee's `department`
/// column may take — which measured nine codes against these thirteen,
/// overlapping in five (backlog 80a77466, 2026-09-19). Both halves
/// were individually correct and the product answered "what
/// departments are there" two ways.
///
/// So this reads the SPA's loader, not prose: it must fetch the
/// departments endpoint, and the classes client must no longer export
/// a departments roster at all. A file read that finds nothing panics
/// rather than passing — `read` says so.
#[test]
fn the_spa_reads_the_departments_registry_and_not_the_employee_drawer() {
    let loader = read(LOADER);
    assert!(
        loader.contains("fetch('/api/departments')"),
        "{LOADER} no longer fetches the departments registry — the chrome bar's tabs are the \
         `departments` table these rows are in, and a bar reading any other roster renders \
         departments no packet, page or retro names"
    );
    assert!(
        !read(DRAWER).contains("export function departments("),
        "{DRAWER} exports a departments roster again — the employee Class drawer is the values \
         an employee's `department` column may take, which is a different question with a \
         different answer ({LOADER} is the one that answers this one)"
    );
}

/// THE ROSTER IS THE BREWERY'S, AND IT LIVES TWICE (backlog 7edf0e97,
/// CLAUDE.md §9a). The thirteen rows above are what the migration
/// writes into every database — history, which migrate.sh refuses to
/// see edited — and `examples/brewery/seeds/departments.toml` declares
/// them as that tenant's roster, which is what makes them example
/// reference rows: infra/postgres/example-reference-rows.sh reads the
/// file, so a company's instance evicts them at its first start and
/// keeps only the roster its own tenant declares. The two must stay
/// equal field for field: a row the file lacks would stay on every
/// company's instance as nobody's department, and a row that differs
/// would have the brewery's publish KEEP the migration's version and
/// name the field, on the one instance where the brewery is the tenant.
/// The one row the file must lack is the platform's `it` (c87e3d6d).
#[tokio::test(flavor = "multi_thread")]
async fn the_brewery_declares_exactly_the_rows_the_migration_seeds() {
    const SEED: &str = "examples/brewery/seeds/departments.toml";
    let file: toml::Value = toml::from_str(&read(SEED)).expect("the brewery's roster parses");
    let declared: BTreeSet<(String, String, String, i64, bool)> = file["department"]
        .as_array()
        .unwrap_or_else(|| panic!("{SEED} declares no [[department]] rows"))
        .iter()
        .map(|d| {
            (
                d["code"].as_str().unwrap().to_string(),
                d["display_name"].as_str().unwrap().to_string(),
                d["function"].as_str().unwrap().to_string(),
                d.get("sort_order")
                    .and_then(|v| v.as_integer())
                    .unwrap_or(0),
                d.get("retired").and_then(|v| v.as_bool()).unwrap_or(false),
            )
        })
        .collect();

    let db = TestDb::new().await;
    let seeded: BTreeSet<(String, String, String, i64, bool)> = sqlx::query(
        "SELECT id, label, function, sort_order, retired_at IS NOT NULL FROM departments",
    )
    .fetch_all(&db.pool)
    .await
    .expect("query")
    .iter()
    .map(|r| {
        (
            r.get::<String, _>(0),
            r.get::<String, _>(1),
            r.get::<String, _>(2),
            i64::from(r.get::<i32, _>(3)),
            r.get::<bool, _>(4),
        )
    })
    .collect();
    assert_eq!(seeded.len(), 13, "the migration seeds thirteen rows");
    // Since backlog c87e3d6d (2026-09-27) the file is the migration's
    // rows with ONE left out and TWO added. Left out: `it`, the
    // platform's department — the operator baseline hires into it and
    // an employee's department is a departments row now, so it must
    // never be an eviction candidate. Added: departments the brewery
    // runs that no migration seeds (packaging, taproom) — harmless to
    // the eviction, which only ever deletes a row it finds seeded.
    let code = |r: &(String, String, String, i64, bool)| r.0.clone();
    let seeded_codes: BTreeSet<String> = seeded.iter().map(code).collect();
    let declared_codes: BTreeSet<String> = declared.iter().map(code).collect();
    assert_eq!(
        seeded_codes
            .difference(&declared_codes)
            .cloned()
            .collect::<Vec<_>>(),
        ["it"],
        "{SEED} must declare every row migration 20260919181324 seeds except the platform's \
         `it` — a row the file lacks stays on every company's instance as nobody's department, \
         and a file that declares `it` has a company's instance evict the department its \
         operator baseline hires into"
    );
    let differs: Vec<_> = declared
        .iter()
        .filter(|d| seeded_codes.contains(&d.0) && !seeded.contains(d))
        .collect();
    assert!(
        differs.is_empty(),
        "{SEED} and migration 20260919181324 disagree on {differs:?} — the brewery's publish \
         would KEEP the migration's version and name the field"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn home_is_mapped_at_one_place_rather_than_given_a_row() {
    let opener = read(OPENER);
    assert_eq!(
        home_department(&opener),
        "it",
        "Home surfaces are IT's; if that changed, the department rows must be re-read"
    );
    assert!(
        opener
            .lines()
            .any(|l| l.contains("owner === 'home'") && l.contains("return HOME_DEPARTMENT")),
        "{OPENER} no longer maps the catalog's `home` owner to a department in one line — \
         the reason `home` has no row is that this mapping exists"
    );

    let db = TestDb::new().await;
    assert!(
        codes(&db, "SELECT id FROM departments WHERE id = 'home'")
            .await
            .is_empty(),
        "`home` is a catalog surface, not a department — it is mapped to `it`, not seeded"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_department_is_a_subject_a_job_can_name() {
    let db = TestDb::new().await;
    assert_eq!(
        codes(
            &db,
            "SELECT kind FROM subject_kinds WHERE kind = 'department'"
        )
        .await,
        BTreeSet::from(["department".to_string()]),
        "a department has identity, so it is a Subject kind (design 32f18167)"
    );
    // The jobs existence gate reads `subjects` for every kind, so a
    // department without an identity row is a department no Job can be
    // about — which is the whole claim the design rests on.
    assert_eq!(
        codes(&db, "SELECT id FROM subjects WHERE kind = 'department'").await,
        codes(&db, "SELECT id FROM departments").await,
        "every department row needs its identity row, or `the warehouse ran its retro late` \
         is still unsayable"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_departments_function_is_class_data_on_the_kind() {
    let db = TestDb::new().await;
    let functions = codes(
        &db,
        "SELECT code FROM classes WHERE subject_kind = 'department' AND member_attribute = 'function'",
    )
    .await;
    assert_eq!(
        functions,
        ["governance", "operations", "revenue", "support"]
            .iter()
            .map(|s| s.to_string())
            .collect::<BTreeSet<String>>(),
        "the four functions the design names are the Class taxonomy on the department kind"
    );
    let worn = codes(&db, "SELECT DISTINCT function FROM departments").await;
    assert!(
        worn.is_subset(&functions),
        "a department wears a function the Class registry does not declare: {:?}",
        worn.difference(&functions).collect::<Vec<_>>()
    );
    // Not the other way round: a declared function with no department
    // wearing it is a taxonomy with room in it, not a defect.
}
