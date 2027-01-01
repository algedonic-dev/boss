//! `boss tenant init <name> [--into <dir>]` / `boss tenant check <dir>`
//! — a tenant is a directory of its own (backlog fcc1d57b). `publish`
//! (tenant_publish.rs) lands one in an instance; `export`
//! (tenant_export.rs) writes the instance back into the same shape.
//!
//! WHY THIS IS A VERB. Until 2026-09-16 a tenant had no home outside
//! the product tree: the only tenants were `examples/brewery` and
//! `examples/used-device-shop`, selected by `BOSS_TENANT_MANIFEST_TOML`
//! pointing INTO the product checkout. An adopter downloading BOSS had
//! nowhere natural to put their company except a patch to ours, and
//! Algedonic, LLC's own business could not live in `examples/` — the
//! public tier that mirrors to GitHub. Decided with David 2026-09-16:
//! a tenant is a directory OUTSIDE the product tree, in exactly the
//! shape of `examples/<tenant>/` (`tenant.toml` + `seeds/`); the
//! product's examples exercise the contract publicly; Algedonic's own
//! tenant is the private repo `david/algedonic-llc`, the first real
//! customer.
//!
//! THE CONTRACT IS MEASURED, NOT DESIGNED. [`CONTRACT`] is the list of
//! files the product actually READS from a tenant directory, found by
//! grepping every reader on 2026-09-16 (each entry's `read_by` names
//! it). One file the examples ship — `seeds/subject_kinds.toml` — has
//! NO reader today, and the table says so rather than implying one
//! (`seeds/locations.toml` was the other until its door landed on
//! 2026-09-17, backlog 1ec8312a). `docs/tenant-contract.md` carries
//! the same table between two markers; a test holds the two equal
//! (CLAUDE.md §9a), and `boss tenant contract` prints it for pasting.
//!
//! ONE LOADER, TWO DOORS. `check` validates each file with the type
//! or loader the product reads it with — `boss_jobs::seed_loader` for
//! workflows (with its viability lint), `boss_policy_client`'s grant
//! loader, the classes batch endpoint's `ClassInput`, the locations
//! batch endpoint's `LocationInput`, the ledger's `chart::AccountInput`
//! + `validate` for the chart of accounts (backlog 41af5195),
//! `boss_people`'s `Employee`, `boss_core`'s `BusinessCalendar` and
//! `TenantToml`, the dispatcher's own `[[rule]]` parser + publish-door
//! `validate` for `rules.toml` (backlog 458971ef). A second parser
//! would be a second contract that drifts. Where a file has no reader,
//! the parse is conservative and the table names that.
//!
//! WHAT A VERDICT CARRIES. Per file: OK / MISSING (required) / INVALID
//! (the loader's own error, never rephrased) / UNKNOWN (a file at the
//! root the contract does not name). A file under `seeds/` it does not
//! name is INVALID: every one is staged and published by name, so an
//! unnamed one is rows nobody publishes (backlog 15d97715, 2026-11-30;
//! until then it read UNKNOWN and the check passed). Exit 0 when nothing
//! is MISSING or INVALID. A file that parses to nothing because the loader reads a
//! different table name (`[[rule]]` where the loader reads `[[grants]]`)
//! is INVALID naming both: no evidence is not a pass.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use boss_core::tenant_manifest::{TenantToml, resolve_passkey_apps, resolve_public_reads};

// `PLATFORM_WORKFLOW_KINDS` — the kinds the product ships, derived
// from `infra/platform/workflows/*.toml` by build.rs, which carries
// the reasoning.
include!(concat!(env!("OUT_DIR"), "/platform_workflow_kinds.rs"));
// `PLATFORM_STATION_FILES` — the platform's station rows as
// (file name, text), compiled in from `infra/platform/stations/` by the
// same build.rs (backlog e9bb77b3).
include!(concat!(env!("OUT_DIR"), "/platform_station_files.rs"));

/// The platform's station rows, parsed by the loader the seed publishes
/// them with — half of what a tenant workflow's station audience and
/// owner are judged against (the tenant's own are the other), and what
/// the tenant's own are judged against.
pub(crate) fn platform_stations() -> Result<Vec<boss_jobs::stations::StationSpec>, String> {
    let mut rows = Vec::new();
    for (name, text) in PLATFORM_STATION_FILES {
        let source = format!("infra/platform/stations/{name}");
        rows.extend(
            boss_jobs::seed_loader::parse_stations(text, &source).map_err(|e| e.to_string())?,
        );
    }
    Ok(rows)
}

/// One file the product reads from a tenant directory. The order of
/// [`CONTRACT`] is the order `check` reports and the doc's table.
pub struct Entry {
    /// Canonical relative path first; accepted alternates after
    /// (`seeds/tenant.toml` is the N-1 spelling the examples keep
    /// because the deployment's `BOSS_TENANT_MANIFEST_TOML` points
    /// there — car 2 of fcc1d57b derives it from `BOSS_TENANT_DIR`).
    pub paths: &'static [&'static str],
    pub required: bool,
    /// Who reads it — the measured reader, named by crate or script.
    pub read_by: &'static str,
    /// The shape, in the reader's terms.
    pub shape: &'static str,
    /// How `check` judges it. `Ok(detail)` is one line of what was
    /// read; `Err(why)` is the loader's own error.
    parse: fn(&Path, &Ctx) -> Result<String, String>,
    /// What `init` writes, or `None` for a file that is documented but
    /// not scaffolded (a tenant engine's data, dead in a tenant with no
    /// engine).
    scaffold: Option<fn(&Scaffold) -> String>,
}

/// What the parsers need from the rest of the directory.
struct Ctx {
    /// The codes `seeds/chart_of_accounts.toml` declares, or `None`
    /// when there is no such file or it does not parse (its own row
    /// carries that refusal) — what a tax kind's account is checked
    /// against (backlog 7f163e58).
    chart: Option<BTreeSet<String>>,
    /// The codes that chart declares with kind `revenue` — what a
    /// revenue-category Class's `gl_account` is checked against
    /// (backlog aa860c6d). `None` exactly when `chart` is.
    revenue_chart: Option<BTreeSet<String>>,
    /// The same parsed workflow rows drive the file verdict and rule
    /// references. An unreadable file carries its own refusal.
    workflows: Result<Vec<boss_jobs::registry::WorkflowSpec>, String>,
    /// Each kind that file declares, with its step slugs — what a
    /// rule's route onto a TENANT kind names its step against
    /// (backlog 192d49f1). A kind can have steps in more than one
    /// declared row, since packets keep their pinned workflow.
    workflow_steps: BTreeMap<String, BTreeSet<String>>,
    /// The ids `seeds/credentials.toml` declares — what a sensor's
    /// `credential` is checked against, when the tenant wrote one.
    credentials: Declared,
    /// The stations `seeds/stations.toml` declares (backlog 15d97715),
    /// beside the platform's what a workflow's owner and station
    /// audience are checked against. Empty when the tenant wrote none;
    /// `Err` when the file does not stand, which its own row carries.
    stations: Result<Vec<boss_jobs::stations::StationSpec>, String>,
}

/// The tenant's own stations, read and judged against the platform's
/// bundle ([`boss_jobs::tenant_stations`]). An absent file declares none.
fn tenant_stations(path: &Path) -> Result<Vec<boss_jobs::stations::StationSpec>, String> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let rows = boss_jobs::tenant_stations::load_stations_toml(path)?;
    let problems = boss_jobs::tenant_stations::judge(&rows, &platform_stations()?);
    if problems.is_empty() {
        Ok(rows)
    } else {
        Err(problems.join("; "))
    }
}

/// What a file a cross-file reference points INTO offers.
enum Declared {
    /// It parsed: these are the ids it declares, and a reference this
    /// set does not hold is dangling.
    Rows(BTreeSet<String>),
    /// Not judged here, for one of two reasons. It EXISTS and does not
    /// parse — its own row already carries that refusal, in the
    /// loader's words, and a second one here would name the wrong
    /// defect ("nothing declares it" about a file that does). Or it is
    /// ABSENT and optional, and the registry it feeds is one the
    /// instance may hold on its own (design e187198f: seeds bootstrap,
    /// the instance is the truth) — a file that was never written
    /// declares nothing and contradicts nothing.
    NotJudged,
}

impl Declared {
    fn holds(&self, id: &str) -> bool {
        match self {
            Declared::Rows(ids) => ids.contains(id),
            Declared::NotJudged => true,
        }
    }
}

/// Read one referenced file into a [`Declared`]. `absent` is the
/// verdict when there is no such file, which differs by registry: the
/// workflow roster is REQUIRED of every tenant, so its absence is an
/// empty roster and a reference into it dangles; an optional file the
/// tenant never wrote is [`Declared::NotJudged`].
fn declared<T>(
    path: &Path,
    absent: Declared,
    load: impl FnOnce(&Path) -> Result<Vec<T>, String>,
    id: impl Fn(T) -> String,
) -> Declared {
    if !path.is_file() {
        return absent;
    }
    match load(path) {
        Ok(rows) => Declared::Rows(rows.into_iter().map(id).collect()),
        Err(_) => Declared::NotJudged,
    }
}

/// What the scaffold templates need.
pub struct Scaffold {
    pub name: String,
    pub display_name: String,
}

pub const TABLE_BEGIN: &str = "<!-- contract-table:begin -->";
pub const TABLE_END: &str = "<!-- contract-table:end -->";

/// The markers around the publish rule in docs/tenant-contract.md —
/// the prose half of the contract, carried the way the table is: one
/// definition here, printed by `boss tenant contract`, held equal to
/// the doc by a test (CLAUDE.md §9a).
pub const TRUTH_BEGIN: &str = "<!-- contract-truth:begin -->";
pub const TRUTH_END: &str = "<!-- contract-truth:end -->";

/// THE PUBLISH RULE, in the contract's words (design e187198f, David
/// 2026-09-18). It replaced the section "The tenant's declaration wins
/// on declared fields" (backlog 09887242, 2026-09-17), which is why it
/// names that rule and where it came from.
pub const INSTANCE_IS_THE_TRUTH: &str = r#"## The instance is the truth; `--take` overwrites by decision

**Seeds bootstrap. The live instance runs on its data. The tenant repo
is bootstrap + export.** Decided on design `e187198f` (David,
2026-09-18): "move away from seeds mattering, except to help OSS users
bootstrap and/or to support playground; our actual BOSS instance should
be flexible to use data instead of seeds."

What it measured. `boss tenant publish` runs at EVERY services-container
start (the launcher, `infra/seed-tenant.sh`), and on 2026-09-18 four
doors overwrote a live row on every run — business calendars wholesale,
the company label, an employee's declared fields, an agent's whole row —
so an operator's edit to any of them lived exactly until the next boot.
Four other registries (classes, sensors, policy, workflows) kept the
live row and said NOTHING when the file differed, so a repo edit that
never landed was dead text. The rule this section replaces — "the
tenant's declaration wins on declared fields" (backlog `09887242`,
2026-09-17) — was measured on a repo-edited location that had not
landed, the bootstrap case; on a running instance the same overlay was
the collision. It is dropped.

How it lands.

- **Every door is insert-if-absent by default.** A row the instance
  holds is never changed by a plain publish. Each batch route takes
  `?mode=insert-if-absent|take` where its semantics live (the calendar
  and agents batches, the company mint); the employee overlay PUTs, the
  Class edit door is used, policy's `force` is set and a workflow is
  superseded only under the matching `--take`.
- **`boss tenant publish --take <registry>[,<registry>]` is the only
  overwrite.** It names `classes`, `departments`, `calendars`,
  `company`, `policy`, `employees`, `agents` or `workflows`; every
  other door stays insert-if-absent on that run, and a name no door
  can take is refused with the list. Every take prints the
  overwritten rows field by field:
  `updated 1: <id> (location loc-hq → loc-algedonic-hq)`.
- **Every registry's line names its kept-but-differing rows**, in one
  shape: `kept: <id> differs on <fields> (the instance is the truth;
  --take <registry> overwrites)`. A registry no door overwrites
  (sensors, credentials, locations, the chart, the ledger's rules, the
  reactors, the stations) says so instead of naming a flag. This line is the decision
  surface: the operator reads what the repo says differently and
  chooses to take it, to export the instance into the repo, or to leave
  both as they are.
- **What a take does per registry.** `employees`: the row's declared
  keys are overlaid on the live row and PUT back through the people
  door (its own `people.employee.updated`), so a column the file does
  not carry rides unchanged; an explicit `null` in the file IS a
  declaration. `agents`: the declaration is the whole row (an omitted
  cap declares it unset); a declared alias another agent holds moves.
  `calendars`: header and closed-day set are replaced wholesale.
  `company`: the label. `departments`: the declaration is the whole
  row, and a row is withdrawn by declaring `retired = true` (it stays,
  since packets carry its code, and leaves the list; backlog
  7edf0e97). `classes`: each differing row is PUT through
  `PUT /api/classes/{kind}/{code}`. `policy`: each rule whose `scope`
  or `active` differs is re-POSTed. `workflows`: each kind whose file
  differs on a facet the drift lint compares (`label`, `description`,
  `category` and every other workflow key; the step count and titles;
  per step its `required` and `optional` fields, `title_template`,
  `agent` block and every other key) is published as a new version
  that supersedes the live one.
- **The launcher publishes once per database.** A successful publish
  records itself in `tenant_publishes`, with a `tenant.published` event
  in the same write, through the jobs API on every route (backlog
  `42da8bd2`; `boss tenant published` reads the row through
  `BOSS_POSTGRES_URL`, the date first), and the services
  launcher publishes only while that stamp is absent — a fresh
  instance: the OSS quickstart, the playground, a switched database —
  or when `BOSS_TENANT_TAKE` names registries for one boot. A running
  instance's boot prints one line: `tenant published <date>; the
  instance is the truth; publish --take to overwrite`. The verb an
  operator runs reads no stamp: `boss tenant publish <dir>` after it
  still inserts absent rows, which is how a row authored in the repo
  reaches a running instance (backlog `6a8d4972`).
- **A row the tenant does not declare is never deleted**, under either
  mode, and a second publish of an unchanged directory writes nothing
  and names nothing.

The playground published its example tenant at every boot until the
stamp (car 2); with insert-if-absent as the default that publish
changed nothing on a running instance, and now it does not run at all
there.

**`boss tenant export <dir>` writes the live registries back into this
shape** (car 3, backlog `e618f3ac`) — the inverse of `check`'s loaders,
so the exported directory is OK on every row and a publish of it back
into the same instance writes nothing. Deterministic: rows and keys
sorted, one formatting, nulls and defaults omitted, so exporting an
unchanged instance into the directory it last wrote changes no file;
the verb prints `added` / `changed` / `unchanged` / `skipped` per file
and never deletes one. A registry that marks ownership is exported for
the tenant only (Workflows by `owning_team`, dispatcher and posting
rules by `source`, sensors by `tenant_id`); one that does not (classes,
departments, locations, the chart, tax, calendars, policy, credentials,
projections) is exported whole, platform rows included. Tenant export
reads `GET /api/departments/export` with the same operator identity as
tenant publish and includes retired departments and their sort order.
A station row marks no owner, so the tenant's stations are the live
rows of the tree the platform does not ship (backlog `15d97715`); a row
or a field a tenant may not declare is left out and named in a comment
in `seeds/stations.toml`.
Two files are not rewritten wholesale because the instance does not
hold everything they say:
`tenant.toml` has only its `display_name` line set (to the company
Subject's label), and a rule's `why` is kept from the `seeds/rules.toml`
being overwritten — a rule with none gets a `why` saying so.
"#;

/// The contract. Measured 2026-09-16 by grepping every reader of
/// `examples/<tenant>/seeds/*` across `crates/` and `infra/`.
pub const CONTRACT: &[Entry] = &[
    Entry {
        paths: &["tenant.toml", "seeds/tenant.toml"],
        required: true,
        read_by: "boss-gateway `/api/tenant/manifest` (+ inlined into index.html) via \
                  `boss_core::tenant_manifest::TenantToml`, path `BOSS_TENANT_MANIFEST_TOML`; \
                  boss-sim `TenantConfig` reads the same file with sim-only sections \
                  (`seed`, `start_date`, `[job_rates]`) for a tenant that has an engine",
        shape: "`[meta] tenant_id` (required by check: it is every workflow's `owning_team`), \
                `display_name` (the tab title and wordmark), `edit_level` (how far into the tree \
                this tenant's IT department may edit: a tier NAME from infra/platform/tiers.toml, \
                judged by rank — `data` is data-only, `tenants` adds the tenant's crate and site, \
                `modules` the company layer, `core` everything; read by `boss dispatch` for a packet \
                declaring `metadata.paths` and by the gate for a car's diff, both through the jobs \
                API's `/api/tenant/edit-level`; absent is NO level, nothing enforced — `boss tenant \
                init` writes the hosted default `data` explicitly, and a name the map lacks is \
                INVALID; a479faf7, design 01c3cc3f); `[modules] <module> = bool` — a module \
                is ON only when listed true, a missing key is off (ce68f137); the SPA reads \
                `commerce`, `equipment`, `exec`, `finance`, `marketing-assets`, `parts`, `qa`, \
                `shipping`, `shop`, `sim`, `support`, `warehouse` — `commerce` (boss-commerce: \
                /finance's AR aging, gross margin, Invoices) and `warehouse` (boss-inventory: its \
                AP aging, PO Approvals) draw those sections, absent otherwise (backlog 801b6a7a, \
                design c2820008 D1); `[labels] <dotted.key> = str`; \
                `[gateway] public_reads = [path, ...]` — the API reads the instance answers WITHOUT \
                a session. Check reports the declarable paths if a path is invalid; absent is \
                none (design 11e60367). \
                The stranger is signed `public:visitor`, role `public-window`, which core grants \
                nothing: the workflows read needs Read on `workflow` and the jobs read needs \
                Read on `job` in seeds/policy_rules.toml (design d9dd9123). \
                `[gateway] passkey_apps = [id, ...]` — the Apple app ids (`<prefix>.<bundle id>`) \
                that may ask for a passkey of the instance's name, published to anyone at \
                `/.well-known/apple-app-site-association`; absent is none, and 404 (backlog \
                3d42567d). \
                A manifest that EXISTS but does not parse refuses the gateway's boot naming the \
                file and toml's line (backlog 4f1ba1f9); only an absent file is an empty manifest",
        parse: parse_manifest,
        scaffold: Some(scaffold_manifest),
    },
    Entry {
        paths: &["seeds/workflows.toml"],
        required: true,
        read_by: "boss-jobs `seed_loader::load_workflows_with_owning_team` + the viability lint \
                  (the tenant prepare publishes each row); \
                  infra/lint/the-live-protocols-are-the-authored-protocols.sh; \
                  infra/gcp/publish-workflow.sh",
        shape: "`[[workflow]]` rows (kind, label, category, subject_kinds, description, \
                metadata) each with flat `[[workflow.step]]` rows whose `ready_when` \
                predicates imply the DAG; >= 1 trigger and >= 1 terminal per workflow",
        parse: parse_workflows,
        scaffold: Some(scaffold_workflows),
    },
    Entry {
        paths: &["seeds/policy_rules.toml"],
        required: false,
        read_by: "boss-policy-bootstrap / `boss_policy::bootstrap::publish_policy_rules` via \
                  `boss_policy_client::seed_loader::load_policy_rules` (the tenant prepare, \
                  first boot)",
        shape: "`[[grants]]` rows: `role` or `roles`, `resource` or `resources`, `action` or `actions`, \
                `scope` (all/self/team/territory/none/department:<name>); expanded to one \
                rule per role x resource x action",
        parse: parse_policy_rules,
        scaffold: Some(scaffold_policy_rules),
    },
    Entry {
        paths: &["seeds/classes.json", "seeds/classes.toml"],
        required: false,
        read_by: "POST /api/classes/batch, one boss-classes `http::ClassInput` per row — sent by \
                  the tenant prepare (brewery: classes.json) and \
                  infra/postgres/reset-to-baseline.sh",
        shape: "JSON array (or TOML `[[class]]` rows) of {subject_kind, code, display_name, \
                parent_code?, member_attribute?, metadata?, sort_order?}; an (invoice, \
                revenue_category) Class names the revenue account its invoice lines post to as \
                `metadata.gl_account` — a code `seeds/chart_of_accounts.toml` declares as \
                revenue, when there is one (boss-ledger `revenue_accounts`, backlog aa860c6d)",
        parse: parse_classes,
        scaffold: Some(scaffold_classes),
    },
    Entry {
        paths: &["seeds/departments.toml"],
        required: false,
        read_by: "POST /api/departments/batch (boss-jobs, insert-if-absent by code; one \
                  `department.declared` fact per inserted row) — sent by `boss tenant publish` \
                  AFTER the classes, because a row's `function` is a Class under (department, \
                  function); a held row that differs is kept and named — the instance is the \
                  truth; `--take departments` applies the declaration, `retired = true` \
                  included, one `department.updated` per changed row. GET /api/departments reads \
                  the live rows back: the chrome bar's tabs and the weekly retro rule (backlog \
                  7edf0e97; until 2026-09-25 the roster was the 13 rows a migration seeded into \
                  every instance, and nothing could change them. Those 13 are the demo tenant's, \
                  declared in its seeds/departments.toml under examples/, so a company's instance \
                  evicts them at its first start and keeps only the roster its own file declares \
                  — infra/postgres/example-reference-rows.sh)",
        shape: "`[[department]]` rows: code (a lowercase slug — the department's URL root \
                segment, never one of crates/core/boss-jobs/src/department/reserved-root-\
                segments.txt), display_name, function (a Class code under (department, \
                function)), sort_order? (0), retired? (false) — validated by \
                `boss_jobs::department::declare::load_departments_toml`. The ONE list of \
                departments: an employee's and an agent's `department` must name one of \
                these rows (or the platform's `it`), and no `(employee, department)` Class \
                is read any longer (backlog c87e3d6d)",
        parse: parse_departments,
        scaffold: Some(scaffold_departments),
    },
    Entry {
        paths: &["seeds/stations.toml"],
        required: false,
        read_by: "POST /api/stations, then POST \
                  /api/stations/{name}/versions/{version}/publish, per row the \
                  instance has never held (boss-jobs, the same door an operator authors at) — \
                  sent by `boss tenant publish` parents first, BEFORE the agents and the \
                  Workflows, because an agent's seat and a protocol's owner name a station; \
                  every row is judged against the live ones before the first write, a held row \
                  that differs is kept and named (no door overwrites a station), and a retired \
                  one is left retired. An owner or a station audience in seeds/workflows.toml is \
                  checked against these rows and the platform's together (backlog 15d97715; \
                  until 2026-11-30 a tenant could not declare a station at all)",
        shape: "`[[station]]` rows: name (a slug, never a platform station's), title, kind \
                (`group`), id (stable for good: what `parent` and a workflow's `owner` name), \
                parent (the id of a platform station or of a row here), mode (`standing`), \
                predicate (a table of which packets it holds), discipline?, \
                terminal_window_days?, line?, placement? ({x, y, w, h} on the parent's floor), \
                lens?. NO CAPACITY: `allocation`, `borrow_limit`, `capacity`, `bays`, \
                `feed_limit`, `feeds`, `automaton` and `capability` are refused by name. \
                Validated by \
                `boss_jobs::tenant_stations`, which runs the publish door's `gate_publish` and \
                the platform seed's `validate_station_tree`",
        parse: parse_stations,
        scaffold: Some(scaffold_stations),
    },
    Entry {
        paths: &["seeds/chart_of_accounts.toml"],
        required: false,
        read_by: "POST /api/ledger/accounts/batch, one boss-ledger `chart::AccountInput` per row \
                  (insert-if-absent by code) — sent by `boss tenant publish` AFTER the classes; a \
                  code the starter chart (40-ledger.sql, the OSS default) already holds is the SAME \
                  account, kept under its registered name, and the publish line names the field \
                  the declaration differs on — adopt the code or choose another (backlog 41af5195; \
                  design 18cf4272)",
        shape: "`[[account]]` rows: code, name, kind (asset|liability|equity|revenue|expense), \
                normal_balance (debit|credit), parent? (a code declared earlier in the file) — \
                the `gl_accounts` table's authorable columns; validated by \
                `boss_ledger::chart::validate`",
        parse: parse_chart_of_accounts,
        scaffold: Some(scaffold_chart_of_accounts),
    },
    Entry {
        paths: &["seeds/tax.toml"],
        required: false,
        read_by: "POST /api/ledger/tax/batch, one boss-ledger `tax_registry::TaxSeed` (insert-if-absent \
                  by kind and by state; a held row that differs is named) — sent by `boss tenant \
                  publish` AFTER the chart, because a kind names accounts of it; the accrual door \
                  (POST /api/ledger/tax-accruals) resolves a filing's accounts and amount \
                  derivation from the kinds it lands (backlog 7f163e58: until 2026-09-18 these \
                  rows were migration-seeded with the demo tenant's regime, pinning five of its \
                  accounts on every instance)",
        shape: "`[[tax_kind]]` rows: kind, liability_account, expense_account? (only a kind that \
                accrues against an expense), derive_basis? (the accrual door's amount derivation; \
                none = the caller's amount) — the `tax_kinds` columns; `[[sales_tax_rate]]` rows: \
                state (two letters), jurisdiction (`US-CA`), rate_bps (0..=2000) — the \
                `sales_tax_rate_by_state` columns. Either table may be empty, and an empty file \
                is valid (a tenant with nothing sellable files no sales tax). Validated by \
                `boss_ledger::tax_registry::validate`, and every account a kind names must be a \
                code `seeds/chart_of_accounts.toml` declares (`validate_against_chart`)",
        parse: parse_tax,
        scaffold: Some(scaffold_tax),
    },
    Entry {
        paths: &["seeds/employees.json"],
        required: false,
        read_by: "POST /api/people, one `boss_people::Employee` per row; a row already there is \
                  kept and the publish line names the declared fields that differ — the \
                  instance is the truth; `--take employees` PUTs the declared fields and keeps \
                  the rest (design e187198f) — sent by `boss tenant publish` (the brewery \
                  engine's prepare reads it at the FIXED path /opt/boss/examples/brewery/seeds/, \
                  not from the bundle)",
        shape: "JSON array of Employee rows: id, name, email, role, department, hire_date, \
                location, manager_id, employment_type, status, skills[], certifications[], \
                annual_salary_cents; role/department/location are validated against the \
                registries at write time, not here — role against the (employee, role) \
                Classes, department against the departments registry (seeds/departments.toml; \
                backlog c87e3d6d), location against the locations registry",
        parse: parse_employees,
        scaffold: Some(scaffold_employees),
    },
    Entry {
        paths: &["seeds/operator_hires.toml"],
        required: false,
        read_by: "boss-brewery-engine prepare (`seed_brewery_operator_hires`): each `[[hire]]` \
                  POSTed to /api/people as a `boss_people::Employee`",
        shape: "`[[hire]]` rows in the Employee shape above",
        parse: parse_operator_hires,
        scaffold: None,
    },
    Entry {
        paths: &["seeds/business_calendars.json"],
        required: false,
        read_by: "POST /api/calendar/business-calendars/batch as \
                  `Vec<boss_core::calendar::BusinessCalendar>` (the brewery engine's prepare \
                  and `boss tenant publish`; insert-if-absent by code, a held code that \
                  differs is named, `--take calendars` replaces it wholesale — design \
                  e187198f); the dispatcher's timing triggers and the sim resolve business \
                  days from it",
        shape: "JSON array of {code, name, weekend: [0..6 Mon=0], closed: [YYYY-MM-DD]}",
        parse: parse_business_calendars,
        scaffold: Some(scaffold_business_calendars),
    },
    Entry {
        paths: &["seeds/credentials.toml"],
        required: false,
        read_by: "POST /api/credentials/batch (boss-jobs, insert-if-absent by id; one \
                  `credential.declared` fact per inserted row) — sent by `boss tenant publish` \
                  BEFORE the sensors, because a sensor names a credential by id; the broker's \
                  rotation handlers and the forge-token audit read the rows it lands. KNOWLEDGE \
                  only: where a value lives and who reads it — the value stays in the \
                  deployment's Secret, and a key the shape does not name is refused (backlog \
                  ee368d0c: until 2026-09-18 these rows were seeded by migrations, so every \
                  install carried one operator's credential ids)",
        shape: "`[[credential]]` rows: id, kind (`forgejo-access-token`, `stripe-restricted-key`, \
                ...), issuer, principal, scopes? (as the issuer spells them; empty = \
                unverified), storage_location (a Secret ns/name/key or a file path — never a \
                value), consumers? = [{kind, location}], rotation_policy? (on-demand | \
                scheduled), notes? — the `credentials` table's declarable columns; validated \
                by `boss_jobs::credentials::load_credentials_toml`",
        parse: parse_credentials,
        scaffold: Some(scaffold_credentials),
    },
    Entry {
        paths: &["seeds/sensors.toml"],
        required: false,
        read_by: "POST /api/sensors/batch (boss-jobs, insert-if-absent by id) — sent by `boss tenant \
                  publish` as the tenant's declarations; the dispatcher's `sensor.poll` handler \
                  reads the registry every 5 minutes and polls each due sensor (design 14c9b2ad); \
                  a push-only source is never due — the gateway's site surface records one \
                  `www-visits` reading per page view through POST /api/sensors/{id}/readings \
                  (backlog 0b5c5081)",
        shape: "`[[sensor]]` rows: id, source (`stripe` for succeeded charges and `stripe-payouts` \
                for paid payouts, both polled on the same credential; `stripe-balance` a gauge, \
                polled and opening nothing; `site` push-only), credential \
                (a `credentials` registry id; none on a push-only source), every_minutes (none on a \
                push-only source), opens (the workflow kind one reading opens; none on a gauge), \
                subject_kind (none on a gauge), \
                enabled? — validated by `boss_jobs::sensors::load_sensors_toml`. Cross-file: \
                `opens` must name a workflow this tenant declares or the platform ships, and \
                `credential` a row `seeds/credentials.toml` declares — a dangling reference \
                passes every file-local check and opens nothing (backlog b8d8c928)",
        parse: parse_sensors,
        scaffold: Some(scaffold_sensors),
    },
    Entry {
        paths: &["seeds/agents.toml"],
        required: false,
        read_by: "POST /api/agents/batch (boss-jobs) — sent by `boss tenant publish` BEFORE the \
                  Workflows (a step's audience may name an agent); a row the registry lacks is \
                  inserted, a row it holds is kept and the publish line names the declared \
                  fields that differ, an alias the tenant does not declare is kept — the \
                  instance is the truth; `--take agents` applies the whole declaration and \
                  names each change from → to (design e187198f); the jobs API's login door \
                  resolves each alias to the id (design 6fda05ae; backlog f56155f0)",
        shape: "`[[agent]]` rows: id (`agent-<slug>`), display_name, default_model (a rate-card \
                model, e.g. `opus-5[1m]`), model_class? (the <class> of an active \
                `robots:<class>` pool, checked at the batch door — what a `model:<class>` \
                step admits a robot by; never derived from default_model, backlog 06d8988b), \
                aliases? (the logins that sign as it), role? (a \
                Class code under (employee, role)) and department? (a departments-registry \
                code, backlog c87e3d6d), checked at the batch door like an employee's — a role \
                audience resolves to every holder, agents included; backlog ab192a9f), \
                hourly_budget_usd_micros?, max_concurrent_runs? (stored; bounds nothing \
                since backlog 3e927996, a robot is bounded by its robots:<class> pool), \
                stations? (the stations the \
                executor is seated at, in the order it serves them — each an active station, \
                checked at the batch door; omitted keeps the held seats, `[]` unseats; design \
                506e0a1c) — the `agents` table's columns and nothing else; validated by \
                `boss_jobs::agents::load_agents_toml`",
        parse: parse_agents,
        scaffold: Some(scaffold_agents),
    },
    Entry {
        paths: &["seeds/posting_rules.toml"],
        required: false,
        read_by: "POST /api/ledger/posting-rules/batch (boss-ledger, insert-if-absent by fact_kind + \
                  version, source = tenant:<id>) — sent by `boss tenant publish` AFTER the \
                  Workflows; the posting path evaluates a fact by the newest registry rule for \
                  its kind and by the code rules otherwise (backlog a40541cb)",
        shape: "`[[posting_rule]]` rows: fact_kind, version? (1), basis (cash|accrual), lines = \
                [{account_code, side (debit|credit), amount_path (a JSON pointer into the fact \
                payload, integer cents), memo?}] — the debit pointers and the credit pointers must \
                be the same multiset (balanced for every fact); validated by \
                `boss_ledger::posting_rules::load_posting_rules_toml`",
        parse: parse_posting_rules,
        scaffold: Some(scaffold_posting_rules),
    },
    Entry {
        paths: &["seeds/fact_projection_rules.toml"],
        required: false,
        read_by: "POST /api/ledger/fact-projection-rules/batch (boss-ledger, insert-if-absent by \
                  event_kind + when) — sent by `boss tenant publish` after the posting rules; the \
                  ledger's facts rebuild projects every matching audit_log event into a \
                  financial_fact (backlog a40541cb)",
        shape: "`[[projection]]` rows: event_kind (an audit_log kind whose family the platform \
                event stream ingests — `boss_nats::durable::stream_subjects`; a rule on any other \
                family would fire never live, so it is refused naming the family, backlog \
                94f20e76), when? (a table of {\"/pointer\" = value}, every pointer equal for the \
                rule to fire), fact_kind, source_table, source_id_path, happened_on_path?, \
                created_by_path? — the `gl_fact_projection_rules` columns; validated by \
                `boss_ledger::posting_rules::load_projection_rules_toml`",
        parse: parse_projection_rules,
        scaffold: Some(scaffold_projection_rules),
    },
    Entry {
        paths: &["seeds/locations.toml"],
        required: false,
        read_by: "POST /api/locations/batch, one boss-locations `http::LocationInput` per row \
                  (insert-if-absent by id) — sent by `boss tenant publish` BEFORE the roster, \
                  because an `employees.json` `location` is a foreign key into the registry \
                  (backlog 1ec8312a; until 2026-09-17 nothing read this file)",
        shape: "`[[location]]` rows: id, name, kind, timezone (+ parent_id, latitude, \
                longitude, address, account_id, metadata) — the `locations` table's columns",
        parse: parse_locations,
        scaffold: Some(scaffold_locations),
    },
    Entry {
        paths: &["seeds/rules.toml"],
        required: false,
        read_by: "POST /api/dispatcher/rules/_validate, then POST /api/dispatcher/rules (a draft \
                  carrying `source = tenant:<tenant_id>`) + POST /api/dispatcher/rules/{name}/publish \
                  per rule (boss-dispatcher) — sent by `boss tenant publish` LAST, after the \
                  Workflows a rule reacts on; append-only: an unchanged version is a no-op \
                  (the line says `present`), a higher version supersedes, a live version ahead \
                  of the file is left alone, a name another source holds live is refused and \
                  a name the product retired is taken over (backlog 70bc5725); the \
                  dispatcher's boot seed retires only product-sourced rules no file names, so a \
                  tenant's rule survives every converge (backlog 458971ef)",
        shape: "`[[rule]]` rows in the product rule file's own shape (infra/dispatcher/rules/*.toml): \
                name, why, version, on_event or schedule, when?, delay?, `[[rule.do]]` handler + args \
                — parsed by `boss_dispatcher::rules::registry::parse_raw_file`, validated by the \
                publish door's own `authoring::validate`, handler names checked against \
                `cascade::handler_emits` (this build's roster); a literal kind for `jobs.spawn`, \
                `jobs.complete_step_matching`, or `jobs.complete_step_from_record` must name a \
                workflow this tenant declares or the platform ships, and a literal \
                `jobs.complete_linked_step` route must be one the handler reads, onto such a \
                kind and onto a step in one of its declared rows when the tenant declares it (backlog 192d49f1)",
        parse: parse_rules,
        scaffold: Some(scaffold_rules),
    },
    Entry {
        paths: &["seeds/subject_kinds.toml"],
        required: false,
        read_by: "NO READER (measured 2026-09-16). Check parses the rows conservatively",
        shape: "`[[subject_kind]]` rows: kind, label, description, owning_team, sort_order",
        parse: parse_subject_kinds,
        scaffold: None,
    },
    Entry {
        paths: &["seeds/accounts.toml"],
        required: false,
        read_by: "boss-brewery-engine, `include_str!` at compile time from examples/brewery/seeds \
                  — a copy in a tenant directory is never read",
        shape: "brewery engine data (`names`, `[[city]]`); check parses TOML only",
        parse: parse_toml_only,
        scaffold: None,
    },
    Entry {
        paths: &["seeds/vendors.toml"],
        required: false,
        read_by: "boss-brewery-engine, `include_str!` at compile time — never read from a tenant \
                  directory",
        shape: "brewery engine data (`[[vendor]]`); check parses TOML only",
        parse: parse_toml_only,
        scaffold: None,
    },
    Entry {
        paths: &["seeds/messages.toml"],
        required: false,
        read_by: "boss-brewery-engine, `include_str!` at compile time — never read from a tenant \
                  directory",
        shape: "brewery engine data (`[[thread]]`); check parses TOML only",
        parse: parse_toml_only,
        scaffold: None,
    },
    Entry {
        paths: &["seeds/bulletins.toml"],
        required: false,
        read_by: "boss-brewery-engine, `include_str!` at compile time — never read from a tenant \
                  directory",
        shape: "brewery engine data (`[[bulletin]]`); check parses TOML only",
        parse: parse_toml_only,
        scaffold: None,
    },
    Entry {
        paths: &["seeds/excise_rates.toml"],
        required: false,
        read_by: "boss-brewery-engine prepare (`seeds_dir/excise_rates.toml`)",
        shape: "brewery engine data (`effective_from`, `[[schedule]]`); check parses TOML only",
        parse: parse_toml_only,
        scaffold: None,
    },
    Entry {
        paths: &["seeds/parts.toml"],
        required: false,
        read_by: "boss-brewery-engine `load_parts` (raw-materials catalog + opening balances)",
        shape: "brewery engine data (`[[parts]]`); check parses TOML only",
        parse: parse_toml_only,
        scaffold: None,
    },
    Entry {
        paths: &["seeds/products.toml"],
        required: false,
        read_by: "NO READER (measured 2026-09-16): the brewery's finished-product catalog is \
                  hardcoded in its prepare, which says to keep it in sync with this file",
        shape: "brewery engine data (`[[products]]`); check parses TOML only",
        parse: parse_toml_only,
        scaffold: None,
    },
];

// ---------------------------------------------------------------------------
// Parsers — one per entry, each the product's own reader.
// ---------------------------------------------------------------------------

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))
}

fn parse_manifest(path: &Path, _: &Ctx) -> Result<String, String> {
    let t = TenantToml::parse(&read(path)?).map_err(|e| e.to_string())?;
    let id = t
        .meta
        .tenant_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            "[meta] tenant_id is required: it is the owning_team every workflow is stamped with"
                .to_string()
        })?;
    // The edit level is a tier NAME (a479faf7): the doors refuse a
    // level the map does not know rather than read it as any level,
    // so the check says so here, in the loader's own words.
    if let Some(level) = t.meta.edit_level.as_deref() {
        let map = boss_core::tiers::tier_map().map_err(|e| e.to_string())?;
        map.first_above(level, std::iter::empty())
            .map_err(|e| format!("[meta] {e}"))?;
    }
    resolve_public_reads(&t.gateway.public_reads)?;
    resolve_passkey_apps(&t.gateway.passkey_apps)?;
    Ok(format!(
        "tenant_id={id} display_name={} edit_level={}; {} modules, {} labels, {} public reads",
        t.meta.display_name.as_deref().unwrap_or("(unset)"),
        t.meta.edit_level.as_deref().unwrap_or("(none)"),
        t.modules.len(),
        t.labels.len(),
        t.gateway.public_reads.len()
    ))
}

/// Top-level TOML keys other than `expected`, for the "parsed to
/// nothing" refusal: a file whose rows sit under a table name the
/// loader does not read would otherwise be a silent no-op.
fn stray_tables(text: &str, expected: &str) -> Result<Vec<String>, String> {
    let doc: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    Ok(doc
        .keys()
        .filter(|k| k.as_str() != expected)
        .cloned()
        .collect())
}

fn refuse_if_stray(text: &str, expected: &str, rows: usize) -> Result<(), String> {
    if rows > 0 {
        return Ok(());
    }
    let stray = stray_tables(text, expected)?;
    if stray.is_empty() {
        return Ok(());
    }
    let found: Vec<String> = stray.iter().map(|k| format!("[[{k}]]")).collect();
    Err(format!(
        "0 rows: the loader reads [[{expected}]] tables only; found {}",
        found.join(", ")
    ))
}

fn load_workflow_specs(
    path: &Path,
    tenant_id: &str,
) -> Result<Vec<boss_jobs::registry::WorkflowSpec>, String> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = read(path)?;
    let specs =
        boss_jobs::seed_loader::parse_workflows(&text, tenant_id, &path.display().to_string())
            .map_err(|e| e.to_string())?;
    refuse_if_stray(&text, "workflow", specs.len())?;
    Ok(specs)
}

fn parse_workflows(_: &Path, ctx: &Ctx) -> Result<String, String> {
    let specs = ctx.workflows.as_ref().map_err(Clone::clone)?;
    let roster = match &ctx.stations {
        Ok(own) => Some([platform_stations()?, own.clone()].concat()),
        Err(_) => None,
    };
    // The publish gate's station half, run where the loader's lint
    // cannot: a station audience naming no station, or an owner that is
    // no standing station, would publish a step no queue holds. Tenant
    // run ad88fe8f's draft named `marketing` on four steps and passed
    // here, with no marketing station anywhere (backlog e9bb77b3). The
    // roster is the platform's and this tenant's own (15d97715); a
    // stations file that does not stand is refused by its own row, and
    // an owner it would have declared is not refused a second time here.
    let gate = |s: &boss_jobs::registry::WorkflowSpec| match &roster {
        Some(rows) => boss_jobs::workflow_lint::gate_active_at(s, rows),
        None => boss_jobs::workflow_lint::gate_active(s),
    };
    let refused: Vec<String> = specs
        .iter()
        .filter_map(|s| gate(s).err())
        .flatten()
        .map(|e| e.to_string())
        .collect();
    if !refused.is_empty() {
        return Err(refused.join("; "));
    }
    let kinds: Vec<&str> = specs.iter().map(|s| s.kind.as_str()).collect();
    Ok(match kinds.len() {
        0 => "0 workflows".to_string(),
        n => format!("{n} workflows: {}", kinds.join(", ")),
    })
}

fn parse_policy_rules(path: &Path, _: &Ctx) -> Result<String, String> {
    let rules =
        boss_policy_client::seed_loader::load_policy_rules(path).map_err(|e| format!("{e:#}"))?;
    refuse_if_stray(&read(path)?, "grants", rules.len())?;
    let roles: BTreeSet<&str> = rules.iter().map(|r| r.role.as_str()).collect();
    Ok(format!(
        "{} rules across {} roles",
        rules.len(),
        roles.len()
    ))
}

/// Plus the ledger's cross-check (backlog aa860c6d): every
/// `(invoice, revenue_category)` Class names the revenue account its
/// invoice lines post to, as `metadata.gl_account`, and — when the
/// tenant declares a chart — one that chart declares as revenue.
fn parse_classes(path: &Path, ctx: &Ctx) -> Result<String, String> {
    use boss_classes::http::ClassInput;
    let text = read(path)?;
    let rows: Vec<ClassInput> = if path.extension().and_then(|e| e.to_str()) == Some("toml") {
        #[derive(serde::Deserialize)]
        struct Bundle {
            #[serde(default)]
            class: Vec<ClassInput>,
        }
        let b: Bundle = toml::from_str(&text).map_err(|e| e.to_string())?;
        refuse_if_stray(&text, "class", b.class.len())?;
        b.class
    } else {
        serde_json::from_str(&text).map_err(|e| e.to_string())?
    };
    {
        use boss_ledger::revenue_accounts::{
            MEMBER_ATTRIBUTE, SUBJECT_KIND, gl_account_of, validate_declarations,
        };
        let revenue: Vec<(String, Option<String>)> = rows
            .iter()
            .filter(|r| {
                r.subject_kind == SUBJECT_KIND
                    && r.member_attribute.as_deref() == Some(MEMBER_ATTRIBUTE)
            })
            .map(|r| (r.code.clone(), gl_account_of(&r.metadata)))
            .collect();
        validate_declarations(&revenue, ctx.revenue_chart.as_ref())?;
    }
    let kinds: BTreeSet<&str> = rows.iter().map(|r| r.subject_kind.as_str()).collect();
    Ok(format!(
        "{} classes over {} subject kinds",
        rows.len(),
        kinds.len()
    ))
}

/// The ledger door's own row type and validation (backlog 41af5195):
/// what publish sends is what check judged, so a row the door would
/// refuse — a kind outside the table's enum, a code declared twice, a
/// parent not declared before its child — is INVALID here, by the
/// door's own words.
fn parse_chart_of_accounts(path: &Path, _: &Ctx) -> Result<String, String> {
    let rows = boss_ledger::chart::load_chart_toml(path)?;
    refuse_if_stray(&read(path)?, "account", rows.len())?;
    Ok(match rows.len() {
        0 => "0 accounts".to_string(),
        n => format!(
            "{n} accounts: {}",
            rows.iter()
                .map(|a| match &a.parent {
                    Some(p) => format!(
                        "{} {} ({}/{}, under {p})",
                        a.code, a.name, a.kind, a.normal_balance
                    ),
                    None => format!("{} {} ({}/{})", a.code, a.name, a.kind, a.normal_balance),
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

/// The tax door's own loader and validation (backlog 7f163e58), plus
/// the contract's cross-check: a kind naming an account the chart does
/// not declare is INVALID naming the kind and the code, because the
/// door's FK would refuse it as a constraint name and the chart is the
/// tenant's to declare. An empty file is OK — a tenant with nothing
/// sellable yet (design 18cf4272) files nothing.
fn parse_tax(path: &Path, ctx: &Ctx) -> Result<String, String> {
    let seed = boss_ledger::tax_registry::load_tax_toml(path)?;
    boss_ledger::tax_registry::validate_against_chart(&seed, ctx.chart.as_ref())?;
    if seed.is_empty() {
        return Ok("0 tax kinds, 0 sales-tax rates (nothing to file yet)".to_string());
    }
    let kinds: Vec<String> = seed
        .tax_kind
        .iter()
        .map(|k| match &k.expense_account {
            Some(e) => format!("{} ({} <- {e})", k.kind, k.liability_account),
            None => format!("{} ({})", k.kind, k.liability_account),
        })
        .collect();
    let states: Vec<&str> = seed
        .sales_tax_rate
        .iter()
        .map(|r| r.state.as_str())
        .collect();
    Ok(format!(
        "{} tax kinds: {}; {} sales-tax rates: {}",
        kinds.len(),
        if kinds.is_empty() {
            "none".to_string()
        } else {
            kinds.join(", ")
        },
        states.len(),
        if states.is_empty() {
            "none".to_string()
        } else {
            states.join(" ")
        }
    ))
}

fn parse_employees(path: &Path, _: &Ctx) -> Result<String, String> {
    let rows: Vec<boss_people::Employee> =
        serde_json::from_str(&read(path)?).map_err(|e| e.to_string())?;
    Ok(format!("{} employees", rows.len()))
}

fn parse_operator_hires(path: &Path, _: &Ctx) -> Result<String, String> {
    #[derive(serde::Deserialize)]
    struct Bundle {
        #[serde(default)]
        hire: Vec<boss_people::Employee>,
    }
    let text = read(path)?;
    let b: Bundle = toml::from_str(&text).map_err(|e| e.to_string())?;
    refuse_if_stray(&text, "hire", b.hire.len())?;
    Ok(format!("{} hires", b.hire.len()))
}

fn parse_business_calendars(path: &Path, _: &Ctx) -> Result<String, String> {
    let rows: Vec<boss_core::calendar::BusinessCalendar> =
        serde_json::from_str(&read(path)?).map_err(|e| e.to_string())?;
    let codes: Vec<&str> = rows.iter().map(|c| c.code.as_str()).collect();
    Ok(format!("{} calendars: {}", rows.len(), codes.join(", ")))
}

fn parse_credentials(path: &Path, _: &Ctx) -> Result<String, String> {
    let rows = boss_jobs::credentials::load_credentials_toml(path)?;
    refuse_if_stray(&read(path)?, "credential", rows.len())?;
    Ok(match rows.len() {
        0 => "0 credentials".to_string(),
        n => format!(
            "{n} credentials: {}",
            rows.iter()
                .map(|r| format!("{} ({} at {})", r.id, r.kind, r.storage_location))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

/// The contract's cross-check on one sensor (backlog b8d8c928). A
/// sensor names rows in two OTHER files — the workflow one reading
/// opens, and the credential its source is read with — and until
/// 2026-09-22 nothing held the files together: the real tenant's
/// `www-visits` sensor declared `opens = "marketing-weekly"` on
/// 2026-09-17 against a kind that has never existed (no workflow
/// version of it, ever), so five days of LIVE readings reached a dead
/// end in silence. Every file-local check passed, because the defect
/// is BETWEEN files — CLAUDE.md §9a seen from the other side, so the
/// refusal names the offending reference the way a drift pin does.
///
/// WHICH AUTHORITY. `check` is pure over the filesystem and never
/// touches the network, so the live registry is not a source here and
/// must not become one: a verdict that depended on which instance
/// answered would pass or fail the same directory twice. The honest
/// offline authority for "a workflow this tenant can open" is the
/// tenant's own `seeds/workflows.toml` plus the kinds the PRODUCT
/// ships ([`PLATFORM_WORKFLOW_KINDS`], derived from
/// `infra/platform/workflows/` by build.rs) — a tenant opens a
/// platform protocol without redeclaring it. Same rule the tax kinds
/// follow against the chart: the file the reference points into is the
/// authority, and its absence is refused rather than excused.
fn cross_check_sensor(s: &boss_jobs::sensors::SensorInput, ctx: &Ctx) -> Result<(), String> {
    // A gauge opens nothing (design 02894662): the loader has already
    // refused one that names a kind, so there is no reference to hold.
    if !s.is_gauge() && !is_workflow(&s.opens, ctx) {
        return Err(format!(
            "sensor {}: opens `{}`, which is no workflow — seeds/workflows.toml does not \
             declare it and it is none of the {} kinds the product ships. Every reading of \
             this sensor would open nothing, silently; declare the protocol there, or name a \
             kind that exists",
            s.id,
            s.opens,
            PLATFORM_WORKFLOW_KINDS.len()
        ));
    }
    // A push-only source names no credential; the loader has already
    // refused an empty one on a polled source.
    if !s.credential.is_empty() && !ctx.credentials.holds(&s.credential) {
        return Err(format!(
            "sensor {}: credential `{}`, which seeds/credentials.toml does not declare — \
             publish sends the credentials BEFORE the sensors, because this is the id the \
             poller reads the source's value by",
            s.id, s.credential
        ));
    }
    Ok(())
}

/// A kind this tenant can open: one `seeds/workflows.toml` declares,
/// or one the product ships — the one authority every cross-file
/// reference to a workflow kind is judged by (see
/// [`cross_check_sensor`] for why it is these two and never the
/// network).
fn is_workflow(kind: &str, ctx: &Ctx) -> bool {
    ctx.workflows.is_err()
        || ctx.workflow_steps.contains_key(kind)
        || PLATFORM_WORKFLOW_KINDS.contains(&kind)
}

/// A rule arg's value when it is a plain string literal, as the
/// dispatcher's own expression parser reads it. `None` when it is
/// computed per firing — an identifier off the payload, a call — and
/// so has no fixed value an offline check may pretend to know.
fn literal_arg(step: &boss_dispatcher::rules::registry::RawDoStep, name: &str) -> Option<String> {
    use boss_dispatcher::rules::expr::{self, Expr, Value};
    match expr::parse(step.args.get(name)?) {
        Ok(Expr::Literal(Value::String(s))) => Some(s),
        _ => None,
    }
}

/// The contract's cross-check on one rule step (backlog 192d49f1), the
/// sensor's (b8d8c928) applied to the rows a rule names in OTHER files.
/// Observed 2026-09-25 by run 4cb2a8be: a rule spawning
/// `measure-the-page` passed while no workflow declared that kind, so
/// every firing would have reached `POST /api/jobs` and been refused
/// there, one event at a time, after publish.
///
/// What is judged, and what is not, offline:
/// - `jobs.spawn`, `jobs.complete_step_matching`, and
///   `jobs.complete_step_from_record`: a literal `kind` this tenant can open.
/// - `jobs.complete_linked_step`'s `route`, when literal: it must be
///   what the handler reads (a JSON list of `{kind, step, metadata}`,
///   or one such object) — a route it cannot read is dropped with a
///   log line and the obligation runs without routing, which is the
///   silence this check exists to refuse — and each entry's `kind`
///   must be one this tenant can open, and its `step` a step of that
///   kind when the TENANT declares the kind.
/// - NOT a step of a PLATFORM kind, and NOT the `steps` arg (the far
///   end's kind is whatever the link points at, which a rule does not
///   state): this CLI compiles in the platform roster by file NAME
///   only (build.rs; `cli_inputs` projects that directory by names so
///   a protocol edit does not invalidate the image's CLI), so the
///   platform's step slugs are not known here, and refusing a name the
///   tenant's own workflows lack would refuse every valid platform
///   step.
fn cross_check_rule_step(
    rule: &str,
    step: &boss_dispatcher::rules::registry::RawDoStep,
    ctx: &Ctx,
) -> Result<(), String> {
    use boss_dispatcher_handlers::handlers::jobs_complete_linked_step::parse_route_literal;

    let undeclared = |what: &str, kind: &str| {
        format!(
            "rule `{rule}`: {what} `{kind}`, which is no workflow — seeds/workflows.toml does \
             not declare it and it is none of the {} kinds the product ships. Every firing of \
             this rule would act on nothing; declare the protocol there, or name a kind that \
             exists",
            PLATFORM_WORKFLOW_KINDS.len()
        )
    };
    match step.handler.as_str() {
        "jobs.spawn" | "jobs.complete_step_matching" | "jobs.complete_step_from_record" => {
            match literal_arg(step, "kind") {
                Some(kind) if !is_workflow(&kind, ctx) => {
                    Err(undeclared(&format!("{} kind", step.handler), &kind))
                }
                _ => Ok(()),
            }
        }
        "jobs.complete_linked_step" => {
            let Some(src) = literal_arg(step, "route") else {
                return Ok(());
            };
            let Some(routes) = parse_route_literal(&src) else {
                return Err(format!(
                    "rule `{rule}`: jobs.complete_linked_step route is not a JSON object (or a \
                     non-empty list of them) with kind, step and metadata — the handler would \
                     drop it with a log line and complete without routing"
                ));
            };
            for route in routes {
                let (kind, slug) = (&route.kind, &route.step);
                if !is_workflow(kind, ctx) {
                    return Err(undeclared(
                        "jobs.complete_linked_step routes onto kind",
                        kind,
                    ));
                }
                if let Some(steps) = ctx.workflow_steps.get(kind)
                    && !steps.contains(slug)
                {
                    return Err(format!(
                        "rule `{rule}`: jobs.complete_linked_step routes onto step `{slug}` \
                         of `{kind}`, which seeds/workflows.toml declares with no such step \
                         (it has {}) — the route would complete nothing",
                        steps.iter().cloned().collect::<Vec<_>>().join(", ")
                    ));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn parse_sensors(path: &Path, ctx: &Ctx) -> Result<String, String> {
    let rows = boss_jobs::sensors::load_sensors_toml(path)?;
    refuse_if_stray(&read(path)?, "sensor", rows.len())?;
    for s in &rows {
        cross_check_sensor(s, ctx)?;
    }
    Ok(match rows.len() {
        0 => "0 sensors".to_string(),
        n => format!(
            "{n} sensors: {}",
            rows.iter()
                .map(|r| format!(
                    "{} ({} every {}m -> {})",
                    r.id,
                    r.source,
                    r.every_minutes,
                    if r.is_gauge() {
                        "nothing, a gauge"
                    } else {
                        &r.opens
                    }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

fn parse_posting_rules(path: &Path, _: &Ctx) -> Result<String, String> {
    let rows = boss_ledger::posting_rules::load_posting_rules_toml(path)?;
    refuse_if_stray(&read(path)?, "posting_rule", rows.len())?;
    Ok(match rows.len() {
        0 => "0 posting rules".to_string(),
        n => format!(
            "{n} posting rules: {}",
            rows.iter()
                .map(|r| format!(
                    "{} v{} ({}, {} lines)",
                    r.fact_kind,
                    r.version,
                    r.basis,
                    r.lines.len()
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

fn parse_projection_rules(path: &Path, _: &Ctx) -> Result<String, String> {
    let rows = boss_ledger::posting_rules::load_projection_rules_toml(path)?;
    refuse_if_stray(&read(path)?, "projection", rows.len())?;
    Ok(match rows.len() {
        0 => "0 projections".to_string(),
        n => format!(
            "{n} projections: {}",
            rows.iter()
                .map(|r| format!(
                    "{}{} -> {}",
                    r.event_kind,
                    r.when
                        .as_ref()
                        .map(|w| format!(" when {w}"))
                        .unwrap_or_default(),
                    r.fact_kind
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

fn parse_departments(path: &Path, _: &Ctx) -> Result<String, String> {
    let rows = boss_jobs::department::declare::load_departments_toml(path)?;
    refuse_if_stray(&read(path)?, "department", rows.len())?;
    Ok(match rows.len() {
        0 => "0 departments".to_string(),
        n => format!(
            "{n} departments: {}",
            rows.iter()
                .map(|d| if d.retired {
                    format!("{} (retired)", d.code)
                } else {
                    d.code.clone()
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

fn parse_stations(_: &Path, ctx: &Ctx) -> Result<String, String> {
    let rows = ctx.stations.as_ref().map_err(Clone::clone)?;
    Ok(match rows.len() {
        0 => "0 stations".to_string(),
        n => format!(
            "{n} stations: {}",
            rows.iter()
                .map(|s| format!("{} ({})", s.name, s.id.as_deref().unwrap_or("no id")))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

fn parse_agents(path: &Path, _: &Ctx) -> Result<String, String> {
    let rows = boss_jobs::agents::load_agents_toml(path)?;
    refuse_if_stray(&read(path)?, "agent", rows.len())?;
    Ok(match rows.len() {
        0 => "0 agents".to_string(),
        n => format!(
            "{n} agents: {}",
            rows.iter()
                .map(|a| format!(
                    "{} ({}, {}; {} alias(es); role {}, department {})",
                    a.id,
                    a.display_name,
                    a.default_model,
                    a.aliases.len(),
                    a.role.as_deref().unwrap_or("none"),
                    a.department.as_deref().unwrap_or("none"),
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

/// The batch door's own row type (backlog 1ec8312a): what publish
/// sends is what check judged, so a row the door would refuse is
/// INVALID here, by the door's own field name.
fn parse_locations(path: &Path, _: &Ctx) -> Result<String, String> {
    use boss_locations::http::LocationInput;
    #[derive(serde::Deserialize)]
    struct Bundle {
        #[serde(default)]
        location: Vec<LocationInput>,
    }
    let text = read(path)?;
    let b: Bundle = toml::from_str(&text).map_err(|e| e.to_string())?;
    refuse_if_stray(&text, "location", b.location.len())?;
    let rows: Vec<String> = b
        .location
        .iter()
        .map(|l| format!("{} ({}, {}, {})", l.id, l.name, l.kind, l.timezone))
        .collect();
    Ok(format!("{} locations: {}", rows.len(), rows.join("; ")))
}

/// The dispatcher's own reader (backlog 458971ef): the product
/// `[[rule]]` parser with its per-rule `why` guard, the publish door's
/// `validate` (topic, predicate, arg expressions, the trigger XOR), and
/// the handler roster the product's rules are pinned to. Handler names
/// are otherwise opaque to the dispatcher until dispatch, where an
/// unknown one is a loud `UnknownHandler` — so this is the one place a
/// tenant learns BEFORE publishing that its rule names a handler this
/// build does not carry (the real tenant's first rule names one a
/// sibling car is building, and reads INVALID here until it lands).
fn parse_rules(path: &Path, ctx: &Ctx) -> Result<String, String> {
    use boss_dispatcher::rules::{authoring, registry};
    let raw = registry::parse_raw_file(path).map_err(|e| e.to_string())?;
    refuse_if_stray(&read(path)?, "rule", raw.rules.len())?;
    let known = boss_dispatcher_handlers::cascade::handler_emits();
    let mut lines = Vec::new();
    for rule in &raw.rules {
        authoring::validate(rule).map_err(|e| e.to_string())?;
        for step in &rule.do_steps {
            if !known.contains_key(step.handler.as_str()) {
                return Err(format!(
                    "rule `{}` names handler `{}`, which this build of BOSS does not have \
                     (boss_dispatcher_handlers::cascade::handler_emits lists {} handlers); the publish \
                     door would accept it and the dispatcher would refuse it at dispatch as \
                     UnknownHandler",
                    rule.name,
                    step.handler,
                    known.len()
                ));
            }
            cross_check_rule_step(&rule.name, step, ctx)?;
        }
        let trigger = match (&rule.on_event, &rule.schedule) {
            (Some(topic), _) => topic.clone(),
            (None, Some(s)) => format!("schedule {}", s.cadence.token()),
            (None, None) => "no trigger".to_string(),
        };
        lines.push(format!(
            "{} v{} ({trigger} -> {})",
            rule.name,
            rule.version,
            rule.do_steps
                .iter()
                .map(|d| d.handler.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(match lines.len() {
        0 => "0 rules".to_string(),
        n => format!("{n} rules: {}", lines.join("; ")),
    })
}

fn parse_subject_kinds(path: &Path, _: &Ctx) -> Result<String, String> {
    #[derive(serde::Deserialize)]
    struct Row {
        kind: String,
        label: String,
    }
    #[derive(serde::Deserialize)]
    struct Bundle {
        #[serde(default)]
        subject_kind: Vec<Row>,
    }
    let text = read(path)?;
    let b: Bundle = toml::from_str(&text).map_err(|e| e.to_string())?;
    refuse_if_stray(&text, "subject_kind", b.subject_kind.len())?;
    let kinds: Vec<String> = b
        .subject_kind
        .iter()
        .map(|r| format!("{} ({})", r.kind, r.label))
        .collect();
    Ok(format!(
        "{} subject kinds: {} (no reader consumes this file today)",
        kinds.len(),
        kinds.join(", ")
    ))
}

fn parse_toml_only(path: &Path, _: &Ctx) -> Result<String, String> {
    let doc: toml::Table = toml::from_str(&read(path)?).map_err(|e| e.to_string())?;
    let keys: Vec<&str> = doc.keys().map(|k| k.as_str()).collect();
    Ok(format!(
        "parses as TOML ({}); tenant-engine data, not read by the platform",
        keys.join(", ")
    ))
}

// ---------------------------------------------------------------------------
// check
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Missing,
    Invalid,
    Unknown,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::Missing => "MISSING",
            Status::Invalid => "INVALID",
            Status::Unknown => "UNKNOWN",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Relative to the tenant directory, as found (the alternate
    /// spelling when that is the one present).
    pub path: String,
    pub status: Status,
    pub detail: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub rows: Vec<Row>,
}

impl Report {
    /// Exit 0: nothing MISSING or INVALID. UNKNOWN, a file at the root
    /// the contract does not name, is reported and does not fail a check.
    pub fn passed(&self) -> bool {
        !self
            .rows
            .iter()
            .any(|r| matches!(r.status, Status::Missing | Status::Invalid))
    }

    fn count(&self, s: Status) -> usize {
        self.rows.iter().filter(|r| r.status == s).count()
    }

    pub fn render(&self, dir: &Path) -> String {
        let width = self.rows.iter().map(|r| r.path.len()).max().unwrap_or(0);
        let mut out = format!("boss tenant check {}\n", dir.display());
        for r in &self.rows {
            // A loader's error can run to several lines (the seed lint
            // names each failing step); keep them under the detail
            // column rather than flattening the loader's words.
            let indent = format!("\n{:width$}", "", width = width + 13);
            out.push_str(&format!(
                "  {:<8} {:<width$}  {}\n",
                r.status.label(),
                r.path,
                r.detail.trim_end().replace('\n', &indent),
                width = width
            ));
        }
        out.push_str(&format!(
            "{} ok, {} missing, {} invalid, {} unknown — {}\n",
            self.count(Status::Ok),
            self.count(Status::Missing),
            self.count(Status::Invalid),
            self.count(Status::Unknown),
            if self.passed() { "PASS" } else { "FAIL" }
        ));
        out
    }
}

/// The verdict word [`Report::render`] closes a passing check with.
pub const PASS: &str = "PASS";

/// Whether `text` is a PASSING `boss tenant check` report, read back in
/// the shape [`Report::render`] writes it — `Ok(())`, or the reason it
/// is not, naming what was read.
///
/// WHY (design fd8b5143, backlog 6a34e9bc). A tenant car has no gate, so
/// the one artifact that says its tree is sound is this check's output,
/// and a tenant-builder run lands on it: `boss dispatch --report`
/// refuses a `delivered` tenant run whose receipt does not pass. The
/// receipt is the check's own words, copied — never a builder's "it
/// passed" — so the reader here accepts only the renderer's shape: the
/// `boss tenant check <dir>` header first and the count line last, with
/// no MISSING and no INVALID, ending in PASS. The pair is pinned by a
/// test that renders a report and reads it back (CLAUDE.md 9a: the
/// format lives in `render`, and this reader is held to it).
pub fn passing_receipt(text: &str) -> std::result::Result<(), String> {
    let mut lines = text.lines().map(str::trim_end).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or("");
    if !first.starts_with("boss tenant check ") {
        return Err(format!(
            "it does not open with the `boss tenant check <dir>` header the check prints (the \
             first line is {first:?}) — the receipt is the check's own output, copied whole"
        ));
    }
    let last = lines.next_back().unwrap_or("");
    let Some((counts, verdict)) = last.rsplit_once(" — ") else {
        return Err(format!(
            "its last line is not the check's count line (it is {last:?}) — a receipt cut \
             short is not a receipt"
        ));
    };
    let count = |label: &str| {
        counts.split(", ").find_map(|part| {
            part.strip_suffix(label)
                .and_then(|n| n.trim().parse::<usize>().ok())
        })
    };
    match (count(" missing"), count(" invalid"), verdict.trim()) {
        (Some(0), Some(0), PASS) => Ok(()),
        (Some(_), Some(_), v) => Err(format!(
            "the check did not pass: its verdict line reads {last:?} (verdict {v:?}) — a car \
             lands on a PASS"
        )),
        _ => Err(format!(
            "its last line is not the check's count line (it is {last:?}) — a receipt cut \
             short is not a receipt"
        )),
    }
}

/// The `[meta] tenant_id` the directory declares, at either spelling;
/// a placeholder when it cannot be read so the workflow loader still
/// runs (the manifest row carries the real refusal).
fn tenant_id_of(dir: &Path) -> String {
    declared_tenant_id(dir).unwrap_or_else(|| "tenant".to_string())
}

/// The `[meta] tenant_id` the directory declares, or `None` — what
/// `export` needs before it can ask an instance whose rows to read.
pub fn declared_tenant_id(dir: &Path) -> Option<String> {
    manifest_of(dir)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| TenantToml::parse(&t).ok())
        .and_then(|t| t.meta.tenant_id)
        .filter(|s| !s.trim().is_empty())
}

/// The tenant manifest `dir` carries, at either spelling, whether or
/// not it reads — so a reader can tell a broken manifest from none
/// (`boss workflow publish` refuses the first, review 679220b5 F2).
pub fn manifest_of(dir: &Path) -> Option<std::path::PathBuf> {
    ["tenant.toml", "seeds/tenant.toml"]
        .iter()
        .map(|p| dir.join(p))
        .find(|p| p.is_file())
}

/// Validate `dir` against [`CONTRACT`]. Pure over the filesystem: it
/// reads, never writes, and never touches the network.
pub fn check(dir: &Path) -> Report {
    let tenant_id = tenant_id_of(dir);
    let chart = boss_ledger::chart::load_chart_toml(&dir.join("seeds/chart_of_accounts.toml")).ok();
    let workflows = load_workflow_specs(&dir.join("seeds/workflows.toml"), &tenant_id);
    let mut workflow_steps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if let Ok(specs) = &workflows {
        for spec in specs {
            workflow_steps
                .entry(spec.kind.clone())
                .or_default()
                .extend(spec.steps.iter().map(|step| step.title.clone()));
        }
    }
    let ctx = Ctx {
        revenue_chart: chart.as_ref().map(|rows| {
            rows.iter()
                .filter(|a| a.kind == "revenue")
                .map(|a| a.code.clone())
                .collect()
        }),
        chart: chart.map(|rows| rows.into_iter().map(|a| a.code).collect()),
        workflows,
        workflow_steps,
        credentials: declared(
            &dir.join("seeds/credentials.toml"),
            Declared::NotJudged,
            boss_jobs::credentials::load_credentials_toml,
            |c| c.id,
        ),
        stations: tenant_stations(&dir.join("seeds/stations.toml")),
    };
    let mut rows = Vec::new();
    let mut named: BTreeSet<String> = BTreeSet::new();
    for e in CONTRACT {
        for p in e.paths {
            named.insert((*p).to_string());
        }
        let found = e.paths.iter().find(|p| dir.join(p).is_file());
        match found {
            Some(rel) => {
                let (status, detail) = match (e.parse)(&dir.join(rel), &ctx) {
                    Ok(d) => (Status::Ok, d),
                    Err(why) => (Status::Invalid, why),
                };
                rows.push(Row {
                    path: (*rel).to_string(),
                    status,
                    detail,
                });
            }
            None if e.required => rows.push(Row {
                path: e.paths[0].to_string(),
                status: Status::Missing,
                detail: "required".to_string(),
            }),
            None => {}
        }
    }
    // The public site, which no CONTRACT entry names because its files
    // are the tenant's own (tenant_site.rs, design 8b43be21 row A5).
    rows.extend(crate::tenant_site::rows(dir));
    // Not named: every regular file under seeds/, which is INVALID, and
    // every *.toml / *.json at the root, which is UNKNOWN. A seed file
    // is refused because the converge stages every one of them
    // (cluster-deploy-lib.sh `tenant_stage`) and publish sends only the
    // named ones: its rows were declared and go nowhere, and until
    // 15d97715 the check passed it. A root file never stages. Prose
    // (README, DOMAIN) and other directories (a tenant engine's data/)
    // are not judged.
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir.join("seeds")) {
        candidates.extend(rd.filter_map(|e| e.ok()).filter_map(|e| {
            let p = e.path();
            p.is_file()
                .then(|| format!("seeds/{}", e.file_name().to_string_lossy()))
        }));
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        candidates.extend(rd.filter_map(|e| e.ok()).filter_map(|e| {
            let p = e.path();
            let ext = p.extension().and_then(|x| x.to_str());
            (p.is_file() && matches!(ext, Some("toml") | Some("json")))
                .then(|| e.file_name().to_string_lossy().to_string())
        }));
    }
    candidates.sort();
    rows.extend(
        candidates
            .into_iter()
            .filter(|c| !named.contains(c))
            .map(|path| {
                let (status, detail) = if path.starts_with("seeds/") {
                    (
                        Status::Invalid,
                        "not named by the contract (docs/tenant-contract.md), so nothing \
                         publishes it: name the file as the contract does, or remove it",
                    )
                } else {
                    (
                        Status::Unknown,
                        "not named by the contract (docs/tenant-contract.md)",
                    )
                };
                Row {
                    path,
                    status,
                    detail: detail.to_string(),
                }
            }),
    );
    Report { rows }
}

// ---------------------------------------------------------------------------
// init
// ---------------------------------------------------------------------------

fn is_slug(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

fn display_name_of(slug: &str) -> String {
    slug.split('-')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Where `init` writes: `--into` when given, else `./<name>`.
fn target_dir(name: &str, into: Option<&Path>) -> PathBuf {
    into.map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Write a tenant directory in the contract's shape. Refuses a
/// non-empty target so it can never overwrite a tenant. Returns every
/// path written, README first.
pub fn init(name: &str, into: Option<&Path>) -> Result<Vec<PathBuf>> {
    if !is_slug(name) {
        bail!(
            "`{name}` is not a slug: a tenant_id is lowercase letters, digits and hyphens \
             (it becomes every workflow's owning_team)"
        );
    }
    let dir = target_dir(name, into);
    if dir.exists() {
        if !dir.is_dir() {
            bail!("{} exists and is not a directory", dir.display());
        }
        let occupied = std::fs::read_dir(&dir)
            .with_context(|| format!("read {}", dir.display()))?
            .next()
            .is_some();
        if occupied {
            bail!(
                "{} is not empty: init writes a NEW tenant and never over an existing one",
                dir.display()
            );
        }
    }
    let s = Scaffold {
        name: name.to_string(),
        display_name: display_name_of(name),
    };
    let mut written = Vec::new();
    let mut put = |rel: &str, body: String| -> Result<()> {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        std::fs::write(&path, body).with_context(|| format!("write {}", path.display()))?;
        written.push(path);
        Ok(())
    };
    put("README.md", scaffold_readme(&s))?;
    for e in CONTRACT {
        if let Some(f) = e.scaffold {
            put(e.paths[0], f(&s))?;
        }
    }
    Ok(written)
}

// ---------------------------------------------------------------------------
// The contract as a table — docs/tenant-contract.md carries this
// between TABLE_BEGIN / TABLE_END, pinned equal by a test.
// ---------------------------------------------------------------------------

pub fn contract_table() -> String {
    let mut out = String::from(
        "| file | required | read by | shape | `init` writes it |\n|---|---|---|---|---|\n",
    );
    for e in CONTRACT {
        let files = e
            .paths
            .iter()
            .map(|p| format!("`{p}`"))
            .collect::<Vec<_>>()
            .join(" or ");
        out.push_str(&format!(
            "| {files} | {} | {} | {} | {} |\n",
            if e.required { "yes" } else { "no" },
            e.read_by,
            e.shape,
            if e.scaffold.is_some() { "yes" } else { "no" },
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// Scaffold templates — each valid under its entry's parser, commented
// with what the file is and who reads it.
// ---------------------------------------------------------------------------

fn scaffold_readme(s: &Scaffold) -> String {
    let mut files = String::new();
    for e in CONTRACT.iter().filter(|e| e.scaffold.is_some()) {
        files.push_str(&format!(
            "- `{}` — {}. Read by: {}\n",
            e.paths[0],
            e.shape.split(';').next().unwrap_or(e.shape).trim(),
            e.read_by.split('(').next().unwrap_or(e.read_by).trim()
        ));
    }
    // A raw literal: a `\`-continued string strips the next line's
    // leading spaces, which is exactly the markdown indent a wrapped
    // bullet needs.
    format!(
        r#"# {display} — a BOSS tenant

This directory is **{display}** described as a tenant of BOSS: what the
company is (its taxonomy, people, calendars, access rules) and how it
operates (its protocols). It lives OUTSIDE the product tree, in exactly
the shape the product reads: `tenant.toml` (the manifest) + `seeds/`.
The product's `examples/brewery` exercises the same contract publicly.

Scaffolded by `boss tenant init {name}`. Validate it any time with
`boss tenant check .` — it judges every file with the product's own
loader and reports OK / MISSING / INVALID / UNKNOWN per file.

## The files

{files}
The full contract — every file the product reads from a tenant
directory, who reads it and its shape — is `docs/tenant-contract.md`
in the product repo.

## Rules

- **No secrets, ever.** Credentials live in the deployment's secret
  store and are referenced by name.
- Business data that is *work* (an order, a request, an invoice) is
  packets in the system of record, not files here. This directory holds
  *declarations* — what the company is and how it operates — so a change
  to it is a pull request with a diff to approve.
- A protocol grows by publishing a new `[[workflow]]` version, never by
  editing the product.
"#,
        display = s.display_name,
        name = s.name,
    )
}

fn scaffold_manifest(s: &Scaffold) -> String {
    format!(
        "# {display} — the tenant manifest.\n\
#\n\
# Read by the gateway (/api/tenant/manifest, inlined into index.html so\n\
# the first paint knows the tenant). The deployment points\n\
# BOSS_TENANT_MANIFEST_TOML at this file (BOSS_TENANT_DIR at the\n\
# directory once fcc1d57b car 2 lands). Unknown sections are ignored,\n\
# which is where a simulated tenant's [job_rates] etc. ride.\n\
\n\
[meta]\n\
# The slug every workflow is stamped with as owning_team. Lowercase,\n\
# digits and hyphens.\n\
tenant_id = \"{name}\"\n\
# What the SPA calls this deployment.\n\
display_name = \"{display}\"\n\
# How far into the product tree this tenant's IT department (its\n\
# agents) may edit: a tier name from infra/platform/tiers.toml.\n\
#   data     registries, Workflows, rules, seeds — this directory; no source\n\
#   tenants  plus the tenant's own crate (crates/tenants/<name>) and site\n\
#   modules  plus the company-modeling layer (crates/modules)\n\
#   core     everything — the operator's own instance\n\
# Read by boss dispatch (a packet declaring metadata.paths above it is\n\
# refused before the claim) and by the gate (a car whose diff crosses\n\
# it is refused naming the path). A hosted tenant starts data-only;\n\
# raising it is a decision recorded on the instance, not a quiet edit.\n\
edit_level = \"data\"\n\
\n\
# Which SPA modules to show. A module is on only when listed true here;\n\
# absent is off. The names: docs/tenant-contract.md, the tenant.toml row.\n\
[modules]\n\
\n\
# Display strings keyed by dotted path, e.g.\n\
#   \"finance.revenue_category.sponsorship\" = \"Sponsorship\"\n\
# becomes a row in /api/finance/revenue-categories.\n\
[labels]\n\
\n\
# The API reads the instance answers WITHOUT a session. Absent is\n\
# none — every /api read needs a session — which is what a company\n\
# wants; a public demo lists the reads its landing page makes, from\n\
# the three the gateway can offer (docs/tenant-contract.md, the\n\
# tenant.toml row). A path outside them refuses the gateway's boot.\n\
# Grant the role `public-window` what it may read there (policy_rules.toml).\n\
[gateway]\n\
# public_reads = [\"/api/workflows\", \"/api/jobs/live\", \"/api/events/public-tail\"]\n\
# The Apple apps that may ask for a passkey of this instance; none by default.\n\
# passkey_apps = [\"ABCDE12345.com.example.app\"]\n",
        display = s.display_name,
        name = s.name,
    )
}

fn scaffold_workflows(s: &Scaffold) -> String {
    format!(
        "# {display} — the company's own protocols.\n\
#\n\
# Read by boss-jobs' seed loader (with its viability lint: every\n\
# workflow needs >= 1 trigger step and >= 1 terminal, every predicate\n\
# must resolve, the graph must be acyclic and reachable), published by\n\
# the tenant prepare, and counted by the live-protocols lint. Platform\n\
# protocols (ship-a-change, backlog-item, ...) ship with the product;\n\
# this file carries only what is {display}'s. Grow a protocol by\n\
# publishing a new version — never by a deploy.\n\
#\n\
# The DAG is implicit: a step's `ready_when` names the steps before it.\n\
\n\
[[workflow]]\n\
kind = \"handle-a-request\"\n\
label = \"Handle a request\"\n\
category = \"operations\"\n\
subject_kinds = [\"custom\"]\n\
description = \"A request arrives, the owner handles it, and the outcome is recorded. Replace this with the first thing {display} actually does.\"\n\
\n\
[[workflow.step]]\n\
title = \"received\"\n\
kind = \"trigger\"\n\
ready_when = \"true\"\n\
title_template = \"Request received\"\n\
metadata_defaults = {{ trigger_kind = \"operator\", trigger_name = \"request\" }}\n\
\n\
[[workflow.step]]\n\
title = \"handle\"\n\
kind = \"task\"\n\
ready_when = \"steps.received.done\"\n\
audience = {{ role = \"owner\" }}\n\
title_template = \"Handle the request\"\n\
fields = [{{ name = \"result\", field_type = \"string\", required = true }}]\n\
\n\
[[workflow.step]]\n\
title = \"handled\"\n\
kind = \"outcome\"\n\
ready_when = \"steps.handle.done\"\n\
title_template = \"Request handled\"\n\
metadata_defaults = {{ outcome_kind = \"completed\" }}\n\
terminal = {{ outcome = \"handled\" }}\n",
        display = s.display_name,
    )
}

fn scaffold_policy_rules(s: &Scaffold) -> String {
    format!(
        "# {display} — tenant policy seed.\n\
#\n\
# Read by boss-policy-bootstrap at first boot (via\n\
# boss_policy_client::seed_loader): each [[grants]] row expands to one\n\
# rule per role x resource x action. Core ships the platform rules\n\
# (platform-admin / audit-readonly / smoke-tester / guest); every\n\
# business role is granted here. Scope: all / self / team / territory /\n\
# none / department:<name>. Actions: read, create, update, close,\n\
# sign-off, delete, publish, retire.\n\
\n\
[[grants]]\n\
role = \"owner\"\n\
resources = [\"job\", \"step\", \"employee\", \"account\", \"workflow\", \"policy-rule\"]\n\
actions = [\"read\", \"create\", \"update\", \"close\", \"sign-off\", \"publish\"]\n\
scope = \"all\"\n",
        display = s.display_name,
    )
}

/// JSON has no comments; the README and the contract doc say what this
/// file is — the tenant's Class registry rows (roles, account types),
/// POSTed to /api/classes/batch by the tenant prepare. No department:
/// a department is a row of seeds/departments.toml since backlog
/// c87e3d6d, and a department Class would be the second list that
/// retired.
fn scaffold_classes(_: &Scaffold) -> String {
    concat!(
        "[\n",
        "  {\"subject_kind\": \"employee\", \"code\": \"owner\", \"display_name\": \"Owner\", \"member_attribute\": \"role\", \"sort_order\": 1},\n",
        "  {\"subject_kind\": \"account\", \"code\": \"customer\", \"display_name\": \"Customer\", \"member_attribute\": \"account_type\", \"sort_order\": 10}\n",
        "]\n"
    )
    .to_string()
}

fn scaffold_departments(s: &Scaffold) -> String {
    format!(
        "# {display} — the departments this company runs.\n\
#\n\
# One [[department]] per row of the departments registry — the org\n\
# chart's tabs (/<code>), the retro roster, and the list an employee's\n\
# or an agent's `department` must name (backlog c87e3d6d). Published\n\
# by `boss tenant publish` (POST /api/departments/batch,\n\
# insert-if-absent by code) BEFORE the roster. The platform's own `it`\n\
# department is on every instance already; declare it too if you run\n\
# one. `function` is a Class code under (department, function):\n\
# operations | revenue | support | governance.\n\
\n\
[[department]]\n\
code = \"executive\"\n\
display_name = \"Executive\"\n\
function = \"governance\"\n\
sort_order = 10\n",
        display = s.display_name,
    )
}

fn scaffold_stations(s: &Scaffold) -> String {
    format!(
        "# {display} — the stations this company works at.\n\
#\n\
# One [[station]] per place work stands: a department, or a team inside\n\
# one. Published by `boss tenant publish` through the station door, a row\n\
# the instance has never held and no other, before the Workflows that\n\
# name one as `owner`. `id` never changes: it is what `parent` and an\n\
# owner name. A tenant declares no capacity: allocation, borrow_limit,\n\
# capacity, bays, feed_limit, feeds, automaton and capability are\n\
# refused, and a platform station's name is never taken. An empty file\n\
# is valid.\n\
#\n\
# [[station]]\n\
# name = \"workshop\"\n\
# title = \"Workshop: where the work is made\"\n\
# kind = \"group\"\n\
# id = \"<a new uuid>\"\n\
# parent = \"<the id of the station it stands in>\"\n\
# mode = \"standing\"\n\
# predicate = {{ tags_any = [\"station:workshop\"] }}\n",
        display = s.display_name,
    )
}

fn scaffold_chart_of_accounts(s: &Scaffold) -> String {
    format!(
        "# {display} — chart of accounts (backlog 41af5195; design 18cf4272).\n\
#\n\
# The chart is yours: one [[account]] per row of the ledger's\n\
# `gl_accounts` table — code, name, kind (asset | liability | equity |\n\
# revenue | expense), normal_balance (debit | credit), and an optional\n\
# parent naming a code declared EARLIER in this file. Published by\n\
# `boss tenant publish` (POST /api/ledger/accounts/batch) after the\n\
# classes, insert-if-absent by code. The product ships a starter chart\n\
# (the OSS default the demo tenant runs on); a code it already holds is\n\
# the SAME account, kept under the starter's name, and the publish line\n\
# names the field this file differs on — adopt the code as it stands or\n\
# choose another. Nothing renames an account in place: the code is what\n\
# every posting rule and journal line points at.\n\
#\n\
# [[account]]\n\
# code = \"1000\"\n\
# name = \"Bank\"\n\
# kind = \"asset\"\n\
# normal_balance = \"debit\"\n\
#\n\
# [[account]]\n\
# code = \"1010\"\n\
# name = \"Stripe balance\"\n\
# kind = \"asset\"\n\
# normal_balance = \"debit\"\n\
# parent = \"1000\"\n",
        display = s.display_name
    )
}

fn scaffold_tax(s: &Scaffold) -> String {
    format!(
        "# {display} — tax regime: filing kinds + sales-tax rates (backlog\n\
# 7f163e58; design e187198f).\n\
#\n\
# EMPTY ON PURPOSE. Fill it in when there is something to file — after\n\
# the first sellable SKU (design 18cf4272: what is sold decides where\n\
# it is taxed and which accounts the tax drains). An empty file is\n\
# valid and publishes nothing. Until then the accrual door refuses\n\
# every filing kind, which is the truth.\n\
#\n\
# One [[tax_kind]] per filing kind — its liability account, the\n\
# expense account it accrues against (only a kind that accrues; omit\n\
# it for a kind that drains a liability built up per invoice or per\n\
# payroll run) and the accrual door's amount derivation — and one\n\
# [[sales_tax_rate]] per state collected in. Every account a kind\n\
# names must be a code seeds/chart_of_accounts.toml declares, or\n\
# `boss tenant check` refuses the file naming the kind and the code.\n\
# Published by `boss tenant publish` (POST /api/ledger/tax/batch),\n\
# insert-if-absent by kind and by state; a row the instance already\n\
# holds is kept and the publish line names the field this file\n\
# differs on.\n\
#\n\
# [[tax_kind]]\n\
# kind = \"sales\"\n\
# liability_account = \"2300\"\n\
# derive_basis = \"period-sales-tax\"\n\
#\n\
# [[sales_tax_rate]]\n\
# state = \"CA\"\n\
# jurisdiction = \"US-CA\"\n\
# rate_bps = 725\n",
        display = s.display_name
    )
}

fn scaffold_employees(s: &Scaffold) -> String {
    // employee-id-ok: a placeholder the operator renames in their own
    // tenant's seed — this verb writes example data, it names nobody.
    format!(
        r#"[
  {{
    "id": "emp-owner",
    "name": "{display} owner",
    "email": "owner@{name}.example",
    "role": "owner",
    "department": "executive",
    "skill_level": null,
    "hire_date": "2026-01-01",
    "location": null,
    "manager_id": null,
    "employment_type": "full-time",
    "status": "active",
    "skills": [],
    "certifications": [],
    "annual_salary_cents": null
  }}
]
"#,
        display = s.display_name,
        name = s.name,
    )
}

fn scaffold_business_calendars(_: &Scaffold) -> String {
    "[\n  {\"code\": \"default\", \"name\": \"Default business calendar (Mon-Fri)\", \"weekend\": [5, 6], \"closed\": []}\n]\n"
        .to_string()
}

fn scaffold_credentials(s: &Scaffold) -> String {
    format!(
        "# {display} — credentials (backlog ee368d0c).\n\
#\n\
# A credential row is KNOWLEDGE about a secret the deployment holds:\n\
# what kind it is, who minted it, whose authority it carries, where\n\
# its value lives (a Secret name and key, a file path) and who reads\n\
# it — so that \"what can this token do?\" is a lookup and a rotation\n\
# has a row to record against. The VALUE is never here: a key this\n\
# shape does not name (value, token, secret) is refused by the loader.\n\
# Published by `boss tenant publish` to the `credentials` registry,\n\
# insert-if-absent by id; a row already there keeps its rotation\n\
# book-keeping. A sensor's `credential` names one of these ids.\n\
#\n\
# [[credential]]\n\
# id = \"stripe-restricted-read\"\n\
# kind = \"stripe-restricted-key\"\n\
# issuer = \"stripe (minted in the dashboard as a restricted key)\"\n\
# principal = \"the Stripe account that receives payments\"\n\
# scopes = [\"charges: read\", \"checkout_sessions: read\", \"customers: read\"]\n\
# storage_location = \"k8s Secret boss/boss-credential-broker-root key stripe-restricted-read\"\n\
# consumers = [\n\
#   {{ kind = \"env\", location = \"dispatcher env BOSS_BROKER_STRIPE_KEY in the boss pod\" }},\n\
# ]\n\
# rotation_policy = \"on-demand\"\n\
# notes = \"read-only by construction\"\n",
        display = s.display_name
    )
}

fn scaffold_sensors(s: &Scaffold) -> String {
    format!(
        "# {display} — sensors (design 14c9b2ad).\n\
#\n\
# A sensor is a reading of the world outside BOSS, polled on a cadence\n\
# by the platform and turned into a packet of the kind you declare.\n\
# The product knows how to read a `source`; WHAT to open for it is\n\
# yours. `credential` names a `credentials` registry row whose value\n\
# the deployment holds (never this file). Published to the `sensors`\n\
# registry by `boss tenant publish`, insert-if-absent by id.\n\
#\n\
# [[sensor]]\n\
# id = \"stripe-sponsorships\"\n\
# source = \"stripe\"\n\
# credential = \"stripe-restricted-read\"\n\
# every_minutes = 15\n\
# opens = \"receive-a-sponsorship\"\n\
# subject_kind = \"custom\"\n\
#\n\
# A push-only source is one nothing polls: the gateway's site surface\n\
# records one reading per page view on `www-visits` itself, so the\n\
# row names no credential and no period.\n\
#\n\
# [[sensor]]\n\
# id = \"www-visits\"\n\
# source = \"site\"\n\
# opens = \"marketing-weekly\"\n\
# subject_kind = \"custom\"\n",
        display = s.display_name
    )
}

fn scaffold_posting_rules(s: &Scaffold) -> String {
    format!(
        "# {display} — posting rules (backlog a40541cb).\n\
#\n\
# A posting rule turns one kind of financial fact into journal lines.\n\
# The product's code rules cover invoices, bills, payroll and the rest;\n\
# a fact kind that is YOURS is declared here and evaluated by the\n\
# newest version of its rule (a change is the next version, never an\n\
# edit). `amount_path` is a JSON pointer into the fact's payload,\n\
# integer cents; the debit pointers and the credit pointers must match\n\
# as a multiset, so the entry balances for every fact. `basis` is the\n\
# accounting basis you declare (cash | accrual), recorded, not a code\n\
# path. Published to the ledger by `boss tenant publish`\n\
# (POST /api/ledger/posting-rules/batch, insert-if-absent by\n\
# fact_kind + version, source = tenant:<id>).\n\
#\n\
# [[posting_rule]]\n\
# fact_kind = \"finance.sponsorship.received\"\n\
# basis = \"cash\"\n\
# lines = [\n\
#   {{ account_code = \"1010\", side = \"debit\",  amount_path = \"/metadata/amount_cents\", memo = \"Sponsorship {{/job_id}}\" }},\n\
#   {{ account_code = \"4100\", side = \"credit\", amount_path = \"/metadata/amount_cents\" }},\n\
#   {{ account_code = \"6100\", side = \"debit\",  amount_path = \"/metadata/fee_cents\" }},\n\
#   {{ account_code = \"1010\", side = \"credit\", amount_path = \"/metadata/fee_cents\" }},\n\
# ]\n",
        display = s.display_name
    )
}

fn scaffold_projection_rules(s: &Scaffold) -> String {
    format!(
        "# {display} — event -> fact projections (backlog a40541cb).\n\
#\n\
# A projection turns an audit_log event into a financial fact the\n\
# posting rules then post. `when` is a table of {{\"/pointer\" = value}}\n\
# and every pointer must equal its value for the rule to fire — how ONE\n\
# workflow's completed step is picked out of the `step.done.task` every\n\
# workflow emits (a step.done payload carries workflow_kind, spec_slug,\n\
# job_id, completed_on and the step's metadata). Published to the\n\
# ledger by `boss tenant publish` (POST\n\
# /api/ledger/fact-projection-rules/batch, insert-if-absent by\n\
# event_kind + when).\n\
#\n\
# [[projection]]\n\
# event_kind = \"step.done.task\"\n\
# when = {{ \"/workflow_kind\" = \"receive-a-sponsorship\", \"/spec_slug\" = \"recognize\" }}\n\
# fact_kind = \"finance.sponsorship.received\"\n\
# source_table = \"jobs\"\n\
# source_id_path = \"/job_id\"\n\
# happened_on_path = \"/completed_on\"\n",
        display = s.display_name
    )
}

fn scaffold_agents(s: &Scaffold) -> String {
    format!(
        "# {display} — registered agents (design 6fda05ae; backlog f56155f0).\n\
#\n\
# An agent is an actor, not a person: the machine half of the roster\n\
# the employees file is the human half of. Its canonical id is\n\
# agent-<slug>; the addresses it logs in with are `aliases` of that id\n\
# (the jobs API resolves each one at its door); `default_model` is\n\
# what a run uses when it does not say, spelled as the rate card\n\
# spells it (opus-5[1m], never claude-…); the caps are the budget the\n\
# jobs API admits each run against, and are unset until measured.\n\
# `role` and `department` place it in the org exactly as an\n\
# employee's do — a role Class from seeds/classes.json under\n\
# (employee, role), and a department from seeds/departments.toml —\n\
# and a step whose audience is that role reaches the agent through\n\
# them.\n\
# Published to the agents registry by `boss tenant publish`: a row\n\
# the platform already registered is updated on the declared fields\n\
# that differ, and the publish names each change.\n\
#\n\
# [[agent]]\n\
# id = \"agent-scout\"\n\
# display_name = \"Scout (research)\"\n\
# default_model = \"sonnet-5\"\n\
# aliases = [\"scout@{name}.example\"]\n\
# role = \"research-agent\"\n\
# department = \"product\"\n",
        display = s.display_name,
        name = s.name,
    )
}

fn scaffold_rules(s: &Scaffold) -> String {
    format!(
        "# {display} — dispatcher rules (backlog 458971ef).\n\
#\n\
# A rule is a reaction the platform runs for you when an event lands\n\
# (or on a schedule): the same [[rule]] shape the product's own rules\n\
# take under infra/dispatcher/rules/, with a `why` naming which\n\
# standing exemption it claims — timer, threshold, external glue, or\n\
# cross-protocol reactor. If the reaction belongs to ONE protocol,\n\
# declare it in that workflow instead. Published by `boss tenant\n\
# publish` through the dispatcher's own door, append-only: bump\n\
# `version` to change a rule; an unchanged version is a no-op. Each\n\
# row lands as source = tenant:{name}, which the product's boot seed\n\
# leaves alone — a rule declared here survives every converge.\n\
#\n\
# [[rule]]\n\
# name = \"complete-site-live-on-converge-closed\"\n\
# why = \"\"\"\n\
# A cross-protocol reactor: the site's `live` step completes from the\n\
# converge packet's record, which no single workflow can express.\n\
# \"\"\"\n\
# version = 1\n\
# on_event = \"jobs.job.closed\"\n\
# when = 'kind = \"maintenance-cluster-converge\"'\n\
# [[rule.do]]\n\
# handler = \"jobs.complete_step_matching\"\n\
# args = {{ kind = '\"publish-the-landing-page\"', step = '\"live\"' }}\n",
        display = s.display_name,
        name = s.name,
    )
}

fn scaffold_locations(s: &Scaffold) -> String {
    format!(
        "# {display} — locations.\n\
#\n\
# One [[location]] per row of the `locations` table (id, name, kind,\n\
# timezone; parent_id / latitude / longitude / address / metadata are\n\
# optional). Published to the registry by `boss tenant publish`\n\
# (POST /api/locations/batch, insert-if-absent by id) BEFORE the\n\
# roster, because an employee's `location` must name a row here.\n\
\n\
[[location]]\n\
id = \"loc-{name}-hq\"\n\
name = \"{display} HQ\"\n\
kind = \"remote\"\n\
timezone = \"UTC\"\n",
        display = s.display_name,
        name = s.name,
    )
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// A tenant is a directory of its own: scaffold one, check one, or
    /// print the contract they are judged against.
    #[command(subcommand)]
    Tenant(TenantAction),
}

#[derive(clap::Subcommand)]
pub enum TenantAction {
    /// Write a new tenant directory in the shape the product reads
    /// (tenant.toml + seeds/), refusing a non-empty target.
    Init {
        /// The tenant_id: lowercase letters, digits and hyphens.
        name: String,
        /// Directory to write into (default: `./<name>`).
        #[arg(long)]
        into: Option<PathBuf>,
    },
    /// Validate a tenant directory with the product's own loaders.
    /// Exit 0 when nothing is MISSING or INVALID.
    Check { dir: PathBuf },
    /// Print the contract table (what docs/tenant-contract.md carries).
    Contract,
    /// Publish a tenant directory into a running deployment through
    /// the shared doors, in the engines' dependency order, idempotently
    /// (ee7b62bb). Insert-if-absent on every door: the instance is the
    /// truth, and a live row the file differs from is kept and named
    /// (design e187198f). Refuses a directory that fails `check`.
    Publish {
        dir: PathBuf,
        /// Route every /api prefix through one gateway URL (default:
        /// each service's own localhost port, the in-pod launcher path).
        #[arg(long)]
        gateway: Option<String>,
        /// Publish through the LAN machine door instead: ONE host, each
        /// service on its own `boss_ports` port, exactly as `export
        /// --door` reads. Give the address the estate spells as
        /// BOSS_JOBS_URL. This is the operator seat's route into a
        /// deployment (backlog e32a423e) — every write is still signed
        /// as the seed identity, which `--gateway` cannot carry because
        /// the gateway answers a sessionless caller 401.
        #[arg(long, conflicts_with = "gateway")]
        door: Option<String>,
        /// Print every write the publish WOULD make; no HTTP.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite the live rows of these registries with the file's
        /// (comma-separated: classes, calendars, company, policy,
        /// employees, agents, workflows). Every other door stays
        /// insert-if-absent; each overwritten row is printed field by
        /// field.
        #[arg(long, value_name = "REGISTRY[,REGISTRY]")]
        take: Option<String>,
        /// Exact tenant source commit from the forge's approved publish plan.
        /// Omit it when the directory's source is unknown, as with a ConfigMap.
        #[arg(long, requires = "door", value_parser = parse_tenant_sha)]
        tenant_sha: Option<String>,
    },
    /// Write the instance's registries back into a tenant directory in
    /// the contract's shape — the inverse of `publish` (design e187198f
    /// car 3, backlog e618f3ac). Deterministic: an unchanged instance
    /// exported into the directory it last wrote changes no file. Prints
    /// added / changed / unchanged / skipped per file. Never deletes.
    Export {
        dir: PathBuf,
        /// Route every /api prefix through one gateway URL (default:
        /// each service's own localhost port).
        #[arg(long)]
        gateway: Option<String>,
        /// Read through the LAN machine door instead: ONE host, each
        /// service on its own `boss_ports` port
        /// (`infra/cluster/manifests/boss-jobs-internal.yaml`). Give
        /// the address the estate spells as BOSS_JOBS_URL. This is the
        /// off-cluster route — `--gateway` cannot be, because the
        /// gateway signs its own identity from a session and answers a
        /// sessionless reader 401.
        #[arg(long, conflicts_with = "gateway")]
        door: Option<String>,
        /// The tenant whose rows to export (default: the directory's
        /// own `[meta] tenant_id`; required when the directory has no
        /// manifest yet).
        #[arg(long)]
        tenant: Option<String>,
    },
    /// Has a tenant been published into THIS database? Reads the stamp
    /// a successful publish leaves (tenant_publishes, through
    /// BOSS_POSTGRES_URL) and prints one line, the date first. Exit 0
    /// stamped, 1 no stamp, 2 the database could not be read — the
    /// launcher publishes on 1 and says why on 2 (backlog 6a8d4972).
    Published,
}

fn parse_tenant_sha(sha: &str) -> Result<String, String> {
    boss_jobs::tenant_publishes::validate_tenant_sha(sha)?;
    Ok(sha.to_owned())
}

/// The stamp store `boss tenant published` READS: the database
/// BOSS_POSTGRES_URL names, or none. The write never needs it — a
/// publish stamps through the jobs API's door (backlog 42da8bd2).
async fn stamps_from_env() -> Result<Option<crate::tenant_stamp::PgStamps>> {
    match std::env::var("BOSS_POSTGRES_URL") {
        Ok(url) if !url.trim().is_empty() => Ok(Some(
            crate::tenant_stamp::PgStamps::connect(url.trim()).await?,
        )),
        _ => Ok(None),
    }
}

pub async fn dispatch(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Tenant(TenantAction::Init { name, into }) => {
            let written = init(&name, into.as_deref())?;
            for p in &written {
                println!("wrote {}", p.display());
            }
            println!(
                "{} files; validate with: boss tenant check {}",
                written.len(),
                written
                    .first()
                    .and_then(|p| p.parent())
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| name.clone())
            );
            Ok(())
        }
        Cmd::Tenant(TenantAction::Check { dir }) => {
            let r = check(&dir);
            print!("{}", r.render(&dir));
            if r.passed() {
                Ok(())
            } else {
                std::process::exit(1)
            }
        }
        Cmd::Tenant(TenantAction::Contract) => {
            // With the markers, so the output pastes into
            // docs/tenant-contract.md verbatim: the table, then the
            // publish rule (design e187198f).
            print!("{TABLE_BEGIN}\n{}{TABLE_END}\n", contract_table());
            print!("\n{TRUTH_BEGIN}\n{INSTANCE_IS_THE_TRUTH}{TRUTH_END}\n");
            Ok(())
        }
        Cmd::Tenant(TenantAction::Publish {
            dir,
            gateway,
            door,
            dry_run,
            take,
            tenant_sha,
        }) => {
            let take = crate::tenant_publish::Take::parse(take.as_deref())?;
            let plan = crate::tenant_publish::plan(&dir)?;
            let (bases, routing) =
                crate::tenant_publish::Bases::routed(gateway.as_deref(), door.as_deref())?;
            println!("{}", plan.render_header(dry_run));
            println!("{routing}");
            println!("{}", take.describe());
            if dry_run {
                for s in &plan.steps {
                    println!("{}", plan.render_step(s, None));
                }
                println!("{}", plan.render_footer());
                if plan.publishable() {
                    return Ok(());
                }
                std::process::exit(1)
            }
            // The doors are blocking reqwest (the engines call them from
            // a plain main); under this async main they run on a
            // blocking thread, printing each line as it lands so a
            // launcher log shows where a cold stack is holding.
            let took = take.names();
            // The stamp goes to the same jobs service the publish's own
            // writes go to, whichever route carried them (42da8bd2).
            let stamps = crate::tenant_stamp::HttpStamps::new(&bases)?;
            let plan = tokio::task::spawn_blocking(move || {
                crate::tenant_publish::publish(&plan, &bases, &take, &mut |l| println!("{l}"))?;
                println!("{}", plan.render_footer());
                Ok::<_, anyhow::Error>(plan)
            })
            .await??;
            // THE STAMP, after every door landed (backlog 6a8d4972):
            // the launcher's once-per-database guard reads it, so a
            // publish that failed midway leaves none and the DEGRADED
            // retry publishes again — idempotently. Signed as the
            // caller when one is named, else the seed identity every
            // door saw; the jobs API credits that signature and stamps
            // its own clock (backlog 42da8bd2).
            let actor = crate::identity::caller()
                .map(|c| c.id)
                .unwrap_or_else(|| crate::tenant_publish::SEED_ACTOR.to_string());
            let stamp = crate::tenant_stamp::NewStamp {
                tenant_id: plan.tenant_id.clone(),
                boss_commit: crate::built_from::built_from().to_string(),
                tenant_sha,
                took,
                writes: plan.write_count() as i32,
            };
            let line = crate::tenant_stamp::stamp_after_publish(&stamps, &stamp, &actor).await?;
            println!("{line}");
            Ok(())
        }
        Cmd::Tenant(TenantAction::Export {
            dir,
            gateway,
            door,
            tenant,
        }) => {
            let Some(tenant_id) = tenant
                .filter(|t| !t.trim().is_empty())
                .or_else(|| declared_tenant_id(&dir))
            else {
                bail!(
                    "{} declares no [meta] tenant_id and --tenant was not given: the export \
                     reads one tenant's rows (its Workflows by owning_team, its rules by \
                     source) and must know which",
                    dir.display()
                );
            };
            let (bases, routing) =
                crate::tenant_publish::Bases::routed(gateway.as_deref(), door.as_deref())?;
            println!("{routing}");
            // The doors are blocking reqwest, like publish's.
            let snap = tokio::task::spawn_blocking({
                let tenant_id = tenant_id.clone();
                move || crate::tenant_export::read_instance(&bases, &tenant_id)
            })
            .await??;
            let changes = crate::tenant_export::export_into(&snap, &dir)?;
            print!(
                "{}",
                crate::tenant_export::render_changes(&dir, &tenant_id, &changes)
            );
            Ok(())
        }
        Cmd::Tenant(TenantAction::Published) => {
            // Exit 2 for every "could not read" — no URL, no
            // connection, no table — so the launcher's guard can tell
            // an unreadable stamp (it publishes, and says why) from an
            // absent one (exit 1).
            let verdict = async {
                let Some(stamps) = stamps_from_env().await? else {
                    bail!(
                        "BOSS_POSTGRES_URL is unset — the stamp is a row in the instance's \
                         database (tenant_publishes) and can only be read there"
                    );
                };
                crate::tenant_stamp::published_verdict(&stamps).await
            }
            .await;
            match verdict {
                Ok((line, 0)) => {
                    println!("{line}");
                    Ok(())
                }
                Ok((line, code)) => {
                    println!("{line}");
                    std::process::exit(code)
                }
                Err(e) => {
                    eprintln!("boss tenant published: could not read the stamp: {e:#}");
                    std::process::exit(2)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_testing::scratch::{scratch_dir, write_file};
    use clap::Parser;

    #[test]
    fn tenant_publish_source_is_optional_and_requires_the_machine_door() {
        let base = ["boss", "tenant", "publish", "."];
        let door = ["--door", "http://127.0.0.1"];
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let legacy = crate::Cli::try_parse_from(base).unwrap();
        assert!(matches!(
            legacy.command,
            crate::Commands::Tenant(Cmd::Tenant(TenantAction::Publish {
                tenant_sha: None,
                ..
            }))
        ));
        let planned =
            crate::Cli::try_parse_from([base.as_slice(), &door, &["--tenant-sha", sha]].concat())
                .unwrap();
        assert!(matches!(
            planned.command,
            crate::Commands::Tenant(Cmd::Tenant(TenantAction::Publish {
                tenant_sha: Some(ref source),
                ..
            })) if source == sha
        ));
        assert!(
            crate::Cli::try_parse_from([base.as_slice(), &["--tenant-sha", sha]].concat()).is_err()
        );
        for malformed in ["", &sha[..39], "0123456789aBcdef0123456789abcdef01234567"] {
            assert!(
                crate::Cli::try_parse_from(
                    [base.as_slice(), &door, &["--tenant-sha", malformed]].concat()
                )
                .is_err(),
                "{malformed}"
            );
        }
    }

    fn status_of<'a>(r: &'a Report, path: &str) -> Option<&'a Row> {
        r.rows.iter().find(|row| row.path == path)
    }

    /// Write `rel` under `dir`, creating `seeds/` as needed.
    fn put(dir: &Path, rel: &str, body: &str) {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            boss_testing::scratch::create_dir(parent);
        }
        write_file(&path, body);
    }

    fn assert_all_ok(dir: &Path) {
        let r = check(dir);
        let bad: Vec<&Row> = r
            .rows
            .iter()
            .filter(|row| matches!(row.status, Status::Missing | Status::Invalid))
            .collect();
        assert!(
            bad.is_empty() && r.passed(),
            "{} does not pass the contract:\n{:#?}",
            dir.display(),
            bad
        );
    }

    /// THE RECEIPT IS READ IN THE SHAPE THE CHECK WRITES IT (design
    /// fd8b5143, backlog 6a34e9bc). A tenant-builder run lands on its
    /// copied `boss tenant check` output, so the reader is held to the
    /// renderer rather than to a spelling typed here: a fresh `init`
    /// renders a passing report that it accepts, the same report with
    /// one required file deleted renders a FAIL it refuses, and a
    /// receipt cut short, retyped as prose, or empty is refused too.
    #[test]
    fn a_receipt_passes_only_as_the_rendered_output_of_a_passing_check() {
        let dir = scratch_dir("tenant-receipt-reader");
        init("acme", Some(&dir)).unwrap();
        let pass = check(&dir).render(&dir);
        assert!(check(&dir).passed(), "{pass}");
        assert_eq!(passing_receipt(&pass), Ok(()), "{pass}");
        // Trailing blank lines and a CRLF copy are the same receipt.
        assert_eq!(passing_receipt(&format!("{pass}\n\n")), Ok(()));
        assert_eq!(passing_receipt(&pass.replace('\n', "\r\n")), Ok(()));

        std::fs::remove_file(dir.join("seeds/workflows.toml")).unwrap();
        let fail = check(&dir).render(&dir);
        assert!(!check(&dir).passed(), "{fail}");
        let why = passing_receipt(&fail).expect_err("a FAIL is refused");
        assert!(why.contains("did not pass"), "{why}");

        // Cut short: the header without the count line.
        let head = pass.lines().next().unwrap().to_string();
        assert!(passing_receipt(&head).is_err());
        // Retyped: a builder's word for it, not the check's.
        let why = passing_receipt("boss tenant check passed — PASS").expect_err("prose");
        assert!(why.contains("count line"), "{why}");
        let why = passing_receipt("all good\n3 ok, 0 missing, 0 invalid, 0 unknown — PASS")
            .expect_err("no header");
        assert!(why.contains("header"), "{why}");
        assert!(passing_receipt("").is_err());
        // A count line that says PASS over a nonzero count is not one
        // the renderer can write, and it is refused rather than trusted.
        assert!(
            passing_receipt(&format!(
                "{head}\n  OK  tenant.toml  x\n3 ok, 1 missing, 0 invalid, 0 unknown — PASS\n"
            ))
            .is_err()
        );
    }

    /// Every example ships a valid tenant — the product's public
    /// exercise of the contract. A new example must pass too.
    #[test]
    fn every_example_tenant_passes_check() {
        let root = boss_testing::repo_root();
        let examples: Vec<PathBuf> = std::fs::read_dir(root.join("examples"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.join("seeds").is_dir())
            .collect();
        // At least the brewery: an empty list would pass this test by
        // judging nothing (the used-device shop retired, backlog a8991c86).
        assert!(!examples.is_empty(), "expected at least examples/brewery");
        for ex in examples {
            assert_all_ok(&ex);
        }
    }

    #[test]
    fn the_brewery_has_no_unknown_files() {
        // The brewery bundle is the reference shape: every file in it
        // is named by the contract (its engine-only TOMLs included).
        let r = check(&boss_testing::repo_root().join("examples/brewery"));
        let unknown: Vec<&Row> = r
            .rows
            .iter()
            .filter(|row| row.status == Status::Unknown)
            .collect();
        assert!(unknown.is_empty(), "{unknown:#?}");
    }

    /// A scaffold carries no second department list (backlog c87e3d6d,
    /// 2026-09-27): its classes declare no `(employee, department)`
    /// Class — those retired onto the departments registry — and the
    /// department its founder sits in is a row its own
    /// seeds/departments.toml declares, because on a company's instance
    /// the people door admits only a registry department, and a fresh
    /// instance holds none of a new tenant's.
    #[test]
    fn a_fresh_init_declares_its_founders_department_and_no_department_class() {
        let dir = scratch_dir("boss-cli-tenant-init-departments").join("acme");
        init("acme", Some(&dir)).unwrap();
        let classes: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("seeds/classes.json")).unwrap())
                .unwrap();
        let department_classes: Vec<&serde_json::Value> = classes
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["subject_kind"] == "employee" && c["member_attribute"] == "department")
            .collect();
        assert!(
            department_classes.is_empty(),
            "the scaffold declares a department Class: {department_classes:?}"
        );
        let employees: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("seeds/employees.json")).unwrap(),
        )
        .unwrap();
        let sat_in = employees[0]["department"].as_str().unwrap().to_string();
        let declared = boss_jobs::department::declare::load_departments_toml(
            &dir.join("seeds/departments.toml"),
        )
        .unwrap();
        assert!(
            declared.iter().any(|d| d.code == sat_in),
            "the founder sits in `{sat_in}`, which seeds/departments.toml does not declare: \
             {declared:?}"
        );
    }

    #[test]
    fn a_fresh_init_passes_check_and_names_every_scaffolded_file() {
        let dir = scratch_dir("boss-cli-tenant-init-passes").join("acme");
        let written = init("acme", Some(&dir)).unwrap();
        assert!(dir.join("tenant.toml").is_file());
        assert!(dir.join("seeds/workflows.toml").is_file());
        assert!(dir.join("README.md").is_file());
        assert!(written.len() >= 4, "{written:?}");
        assert_all_ok(&dir);
        let r = check(&dir);
        assert!(
            r.rows.iter().all(|row| row.status == Status::Ok),
            "a scaffold must be entirely OK, not merely passing:\n{:#?}",
            r.rows
        );
        let readme = std::fs::read_to_string(dir.join("README.md")).unwrap();
        for p in &written {
            let rel = p.strip_prefix(&dir).unwrap().display().to_string();
            if rel != "README.md" {
                assert!(readme.contains(&rel), "README does not name {rel}");
            }
        }
    }

    /// The hosting edit level is a contract field (a479faf7; design
    /// 01c3cc3f reader 3): the scaffold declares the HOSTED default
    /// (`data`, data-only) explicitly rather than leaving it to a
    /// reader's assumption; `check` reads it back; and a level that
    /// is not a tier name is INVALID naming the vocabulary, since the
    /// doors treat an unknown level as a refusal, not as any level.
    #[test]
    fn the_scaffold_declares_the_data_only_level_and_check_refuses_a_level_that_is_not_a_tier() {
        let dir = scratch_dir("boss-cli-tenant-init-edit-level").join("acme");
        init("acme", Some(&dir)).unwrap();
        let manifest = std::fs::read_to_string(dir.join("tenant.toml")).unwrap();
        assert!(
            manifest.contains("\nedit_level = \"data\"\n"),
            "the scaffold declares the hosted default explicitly:\n{manifest}"
        );
        let r = check(&dir);
        let row = r.rows.iter().find(|r| r.path == "tenant.toml").unwrap();
        assert!(
            row.detail.contains("edit_level=data"),
            "check reads the level back: {}",
            row.detail
        );

        write_file(
            &dir.join("tenant.toml"),
            "[meta]\ntenant_id = \"acme\"\nedit_level = \"full\"\n",
        );
        let r = check(&dir);
        let row = r.rows.iter().find(|r| r.path == "tenant.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("`full`") && row.detail.contains("core"),
            "names the bad level and the vocabulary: {}",
            row.detail
        );

        // Absent is not an error: the operator's own instance, no door.
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"acme\"\n");
        let r = check(&dir);
        let row = r.rows.iter().find(|r| r.path == "tenant.toml").unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");
        assert!(row.detail.contains("edit_level=(none)"), "{}", row.detail);
    }

    #[test]
    fn init_defaults_the_directory_to_the_name() {
        // Pure: cwd is process-wide and the other tests read it
        // (`repo_root` refuses a cwd outside the compiled tree), so the
        // rule is tested as a function, not by chdir.
        assert_eq!(target_dir("north-star", None), PathBuf::from("north-star"));
        let into = PathBuf::from("/elsewhere/x");
        assert_eq!(target_dir("north-star", Some(&into)), into);
    }

    #[test]
    fn init_refuses_a_non_empty_directory() {
        let dir = scratch_dir("boss-cli-tenant-init-refuses-nonempty");
        write_file(&dir.join("something.txt"), "already here\n");
        let err = init("acme", Some(&dir)).unwrap_err().to_string();
        assert!(err.contains("not empty"), "{err}");
        assert!(
            !dir.join("tenant.toml").exists(),
            "refusal must write nothing"
        );
    }

    #[test]
    fn init_refuses_a_name_that_is_not_a_slug() {
        let dir = scratch_dir("boss-cli-tenant-init-refuses-name").join("x");
        let err = init("Acme Inc", Some(&dir)).unwrap_err().to_string();
        assert!(err.contains("slug"), "{err}");
    }

    /// The real tenant's shape (david/algedonic-llc @ 7619cfc,
    /// 2026-09-16), copied as a fixture — a test never reads the
    /// private repo. Every file the contract names is judged by the
    /// product's own loader — including agents.toml, which was UNKNOWN
    /// (the first extension the real tenant asked for) until its seed
    /// landed (f56155f0, 2026-09-17), and whose first-draft `role` and
    /// `department` were refused by name until the registry gained the
    /// columns (ab192a9f): both shapes are OK now, and a field the
    /// registry still cannot hold is INVALID naming the field rather
    /// than silently dropped.
    #[test]
    fn the_real_tenants_shape_is_judged_file_by_file() {
        let dir = scratch_dir("boss-cli-tenant-check-algedonic-shape");
        write_file(
            &dir.join("tenant.toml"),
            "[meta]\ntenant_id = \"algedonic\"\ndisplay_name = \"Algedonic, LLC\"\n\
             operating_days = [\"mon\"]\ntimezone = \"America/Los_Angeles\"\n",
        );
        write_file(&dir.join("README.md"), "# prose is not checked\n");
        write_file(&dir.join("DOMAIN.md"), "# prose is not checked\n");
        let seeds = dir.join("seeds");
        boss_testing::scratch::create_dir(&seeds);
        write_file(
            &seeds.join("agents.toml"),
            "[[agent]]\nid = \"agent-claude\"\ndisplay_name = \"Claude (engineering)\"\n\
             default_model = \"opus-5[1m]\"\naliases = [\"claude@algedonic.dev\"]\n",
        );
        write_file(
            &seeds.join("classes.json"),
            r#"[
  {"subject_kind": "employee", "code": "engineering", "display_name": "Engineering", "member_attribute": "department", "sort_order": 10},
  {"subject_kind": "employee", "code": "founder", "display_name": "Founder", "member_attribute": "role", "sort_order": 1}
]"#,
        );
        write_file(
            &seeds.join("employees.json"),
            r#"[{"id": "emp-david", "name": "David Auld", "email": "david@algedonic.dev",
  "github_username": "dauld", "role": "founder", "department": "operations", "skill_level": null,
  "hire_date": "2026-09-16", "location": "loc-algedonic-hq", "manager_id": null,
  "employment_type": "full-time", "status": "active", "skills": [], "certifications": [],
  "annual_salary_cents": 0}]"#,
        );
        write_file(
            &seeds.join("locations.toml"),
            "[[location]]\nid = \"loc-algedonic-hq\"\nname = \"HQ\"\nkind = \"office\"\ntimezone = \"America/Los_Angeles\"\n",
        );
        // The real file's shape: `[[rule]]` with `why`, not the
        // loader's `[[grants]]`. The loader reads zero grants from it.
        write_file(
            &seeds.join("policy_rules.toml"),
            "[[rule]]\nrole = \"founder\"\naction = \"*\"\nresource = \"*\"\nscope = \"all\"\nwhy = \"one human\"\n",
        );
        // The real file's shape: `id`/`working_days`, not the batch
        // endpoint's `code`/`weekend`/`closed`.
        write_file(
            &seeds.join("business_calendars.json"),
            r#"[{"id": "cal-algedonic", "name": "founder hours", "timezone": "America/Los_Angeles",
  "working_days": ["mon"], "day_start": "09:00", "day_end": "18:00"}]"#,
        );
        write_file(
            &seeds.join("workflows.toml"),
            r#"[[workflow]]
kind = "receive-a-sponsorship"
label = "Receive a sponsorship"
category = "sales"
subject_kinds = ["account"]
metadata = { owner_role = "founder", department = "sales" }

[[workflow.step]]
title = "received"
kind = "trigger"
ready_when = "true"
title_template = "Stripe reported a payment"
metadata_defaults = { trigger_kind = "sensor", trigger_name = "stripe-checkout-completed" }

[[workflow.step]]
title = "reconcile"
kind = "task"
ready_when = "steps.received.done"
audience = { individual = "agent-claude" }
title_template = "Match the payment"
fields = [{ name = "stripe_event_id", field_type = "string", required = true }]

[[workflow.step]]
title = "sponsored"
kind = "outcome"
ready_when = "steps.reconcile.done"
title_template = "Sponsorship recognized"
metadata_defaults = { outcome_kind = "completed" }
terminal = { outcome = "sponsored" }
"#,
        );

        // The credential the sensor names (backlog ee368d0c): declared
        // by the instance, knowledge only.
        write_file(
            &seeds.join("credentials.toml"),
            "[[credential]]\nid = \"stripe-restricted-read\"\nkind = \"stripe-restricted-key\"\n\
             issuer = \"stripe (the dashboard, restricted key)\"\n\
             principal = \"the company's Stripe account\"\nscopes = [\"charges: read\"]\n\
             storage_location = \"k8s Secret boss/boss-credential-broker-root key stripe-restricted-read\"\n\
             consumers = [{ kind = \"env\", location = \"dispatcher env BOSS_BROKER_STRIPE_KEY\" }]\n",
        );

        // The first sensor (design 14c9b2ad), in the real file's shape.
        write_file(
            &seeds.join("sensors.toml"),
            "[[sensor]]\nid = \"stripe-sponsorships\"\nsource = \"stripe\"\n\
             credential = \"stripe-restricted-read\"\nevery_minutes = 15\n\
             opens = \"receive-a-sponsorship\"\nsubject_kind = \"custom\"\n",
        );

        // The tenant's own reactor (backlog 458971ef), in the product
        // rule file's shape. The real tenant's rule names the sibling
        // car's `jobs.complete_step_matching`; this fixture proves the
        // mechanics with a handler every build has.
        write_file(
            &seeds.join("rules.toml"),
            "[[rule]]\nname = \"complete-site-live-on-converge-closed\"\n\
             why = \"\"\"\nA cross-protocol reactor: the converge packet's close is the site's evidence.\n\"\"\"\n\
             version = 2\non_event = \"jobs.job.closed\"\n\
             when = 'kind = \"maintenance-cluster-converge\"'\n\
             [[rule.do]]\nhandler = \"messages.notify\"\n",
        );

        let r = check(&dir);
        for ok in [
            "tenant.toml",
            "seeds/agents.toml",
            "seeds/classes.json",
            "seeds/employees.json",
            "seeds/locations.toml",
            "seeds/credentials.toml",
            "seeds/sensors.toml",
            "seeds/rules.toml",
        ] {
            let row = status_of(&r, ok).unwrap_or_else(|| panic!("{ok} is reported"));
            assert_eq!(row.status, Status::Ok, "{row:?}");
        }
        let creds = status_of(&r, "seeds/credentials.toml").unwrap();
        assert!(
            creds.detail.contains("stripe-restricted-read")
                && creds.detail.contains("boss-credential-broker-root"),
            "the line names the id and where the value lives: {creds:?}"
        );
        let rules = status_of(&r, "seeds/rules.toml").unwrap();
        assert!(
            rules
                .detail
                .contains("complete-site-live-on-converge-closed v2")
                && rules.detail.contains("jobs.job.closed")
                && rules.detail.contains("messages.notify"),
            "{rules:?}"
        );
        let agents = status_of(&r, "seeds/agents.toml").unwrap();
        assert!(
            agents.detail.contains("agent-claude") && agents.detail.contains("opus-5[1m]"),
            "{agents:?}"
        );
        // The real tenant's first draft (20f3a9e) carried role and
        // department, and was refused for it until the registry gained
        // the columns (ab192a9f): now the shape is judged OK and the
        // line reads them back. A field the registry still cannot hold
        // is refused by name, never dropped.
        write_file(
            &seeds.join("agents.toml"),
            "[[agent]]\nid = \"agent-claude\"\ndisplay_name = \"Claude (engineering)\"\n\
             default_model = \"opus-5[1m]\"\naliases = [\"claude@algedonic.dev\"]\n\
             role = \"engineering-agent\"\ndepartment = \"engineering\"\n",
        );
        let drafted = check(&dir);
        let agents = status_of(&drafted, "seeds/agents.toml").unwrap();
        assert_eq!(agents.status, Status::Ok, "{agents:?}");
        assert!(
            agents.detail.contains("role engineering-agent")
                && agents.detail.contains("department engineering"),
            "{agents:?}"
        );
        write_file(
            &seeds.join("agents.toml"),
            "[[agent]]\nid = \"agent-claude\"\ndisplay_name = \"Claude (engineering)\"\n\
             default_model = \"opus-5[1m]\"\nmanager_id = \"emp-david\"\n",
        );
        let stray = check(&dir);
        let agents = status_of(&stray, "seeds/agents.toml").unwrap();
        assert_eq!(agents.status, Status::Invalid, "{agents:?}");
        assert!(
            agents.detail.contains("unknown field") && agents.detail.contains("`manager_id`"),
            "{agents:?}"
        );
        // Three files the product would refuse or silently mis-read
        // are named, with the loader's own words. The workflow's
        // trigger declares `trigger_kind = "sensor"`, a value outside
        // the StepType's `periodic|event|operator|counterparty` — the
        // viability lint refuses it, so the publish would too. This
        // is the first thing `check` found on the real tenant.
        let wf = status_of(&r, "seeds/workflows.toml").unwrap();
        assert_eq!(wf.status, Status::Invalid, "{wf:?}");
        assert!(wf.detail.contains("sensor"), "{wf:?}");
        // And the sensor row above stays OK while this file does not
        // parse: the cross-check on `opens` (b8d8c928) judges against
        // the kinds this file declares, so when it declares NOTHING
        // BECAUSE IT IS BROKEN, the refusal belongs to this row alone.
        // A second one on the sensor would name the wrong defect.
        // A policy file with no grants, and a calendar in a shape the
        // batch endpoint rejects.
        let policy = status_of(&r, "seeds/policy_rules.toml").unwrap();
        assert_eq!(policy.status, Status::Invalid, "{policy:?}");
        assert!(policy.detail.contains("[[rule]]"), "{policy:?}");
        let cal = status_of(&r, "seeds/business_calendars.json").unwrap();
        assert_eq!(cal.status, Status::Invalid, "{cal:?}");
        assert!(cal.detail.contains("code"), "{cal:?}");
        assert!(!r.passed());
        // Prose is not a file the contract judges.
        assert!(status_of(&r, "README.md").is_none());
    }

    /// A sensor declaration is judged by the product's own loader: a
    /// bad row is INVALID naming the row, and rows under the wrong
    /// table name parse to nothing and are refused rather than passed.
    #[test]
    fn a_bad_sensor_row_is_invalid_by_name() {
        let dir = scratch_dir("boss-cli-tenant-check-sensors");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        let seeds = dir.join("seeds");
        boss_testing::scratch::create_dir(&seeds);
        write_file(&seeds.join("workflows.toml"), "");
        write_file(
            &seeds.join("sensors.toml"),
            "[[sensor]]\nid = \"stripe-sponsorships\"\nsource = \"stripe\"\n\
             credential = \"stripe-restricted-read\"\nevery_minutes = 0\n\
             opens = \"receive-a-sponsorship\"\nsubject_kind = \"custom\"\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/sensors.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("stripe-sponsorships"), "{row:?}");
        assert!(row.detail.contains("every_minutes"), "{row:?}");

        write_file(&seeds.join("sensors.toml"), "[[sensors]]\nid = \"x\"\n");
        let r = check(&dir);
        let row = status_of(&r, "seeds/sensors.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("[[sensor]]"), "{row:?}");
    }

    /// One viable tenant protocol — a trigger and a terminal — for the
    /// cross-file cases below. `trigger_kind` is one of the StepType's
    /// own `periodic|event|operator|counterparty`, as the real
    /// tenant's sensor-fed protocols are: the file has to PARSE, or
    /// the cross-check has no roster to judge against.
    const ONE_WORKFLOW: &str = r#"[[workflow]]
kind = "receive-a-sponsorship"
label = "Receive a sponsorship"
category = "sales"
subject_kinds = ["custom"]

[[workflow.step]]
title = "received"
kind = "trigger"
ready_when = "true"
title_template = "Stripe reported a payment"
metadata_defaults = { trigger_kind = "event", trigger_name = "stripe-checkout-completed" }

[[workflow.step]]
title = "sponsored"
kind = "outcome"
ready_when = "steps.received.done"
title_template = "Sponsorship recognized"
metadata_defaults = { outcome_kind = "completed" }
terminal = { outcome = "sponsored" }
"#;

    /// A tenant directory with the two files a sensor references, and
    /// `sensors.toml` written by the caller.
    fn sensor_fixture(tag: &str) -> PathBuf {
        let dir = scratch_dir(tag);
        put(&dir, "tenant.toml", "[meta]\ntenant_id = \"t\"\n");
        put(&dir, "seeds/workflows.toml", ONE_WORKFLOW);
        put(
            &dir,
            "seeds/credentials.toml",
            "[[credential]]\nid = \"stripe-restricted-read\"\nkind = \"stripe-restricted-key\"\n\
             issuer = \"stripe\"\nprincipal = \"the account\"\n\
             storage_location = \"k8s Secret boss/boss-credential-broker-root key stripe\"\n",
        );
        dir
    }

    /// A sensor's `opens` is a reference INTO another file, and until
    /// 2026-09-22 nothing held the two together: the real tenant's
    /// `www-visits` sensor declared `opens = "marketing-weekly"` on
    /// 2026-09-17 against a kind that has never existed, so five days
    /// of live readings opened nothing, silently (backlog b8d8c928).
    /// Every file-local check passed, because the defect is BETWEEN
    /// files. The refusal names the sensor and the reference
    /// (CLAUDE.md §9a).
    #[test]
    fn a_sensor_opening_a_workflow_nobody_declares_is_invalid_naming_the_kind() {
        let dir = sensor_fixture("boss-cli-tenant-check-sensor-opens");
        put(
            &dir,
            "seeds/sensors.toml",
            "[[sensor]]\nid = \"www-visits\"\nsource = \"site\"\n\
             opens = \"marketing-weekly\"\nsubject_kind = \"custom\"\n",
        );
        let row = status_of(&check(&dir), "seeds/sensors.toml")
            .cloned()
            .unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("www-visits") && row.detail.contains("marketing-weekly"),
            "the refusal names the sensor and the kind: {row:?}"
        );
        assert!(
            row.detail.contains("seeds/workflows.toml"),
            "and where to declare it: {row:?}"
        );

        // A kind the TENANT declares is fine.
        put(
            &dir,
            "seeds/sensors.toml",
            "[[sensor]]\nid = \"www-visits\"\nsource = \"site\"\n\
             opens = \"receive-a-sponsorship\"\nsubject_kind = \"custom\"\n",
        );
        assert_eq!(
            status_of(&check(&dir), "seeds/sensors.toml")
                .unwrap()
                .status,
            Status::Ok
        );

        // So is a kind the PRODUCT ships: a tenant opens a platform
        // protocol without redeclaring it.
        put(
            &dir,
            "seeds/sensors.toml",
            "[[sensor]]\nid = \"www-visits\"\nsource = \"site\"\n\
             opens = \"backlog-item\"\nsubject_kind = \"custom\"\n",
        );
        let row = status_of(&check(&dir), "seeds/sensors.toml")
            .cloned()
            .unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");

        // A tenant with NO workflow roster at all declares no kind, so
        // a tenant kind still dangles — the file is required of every
        // tenant, and its own row says MISSING beside this one.
        std::fs::remove_file(dir.join("seeds/workflows.toml")).unwrap();
        put(
            &dir,
            "seeds/sensors.toml",
            "[[sensor]]\nid = \"www-visits\"\nsource = \"site\"\n\
             opens = \"receive-a-sponsorship\"\nsubject_kind = \"custom\"\n",
        );
        let r = check(&dir);
        assert_eq!(
            status_of(&r, "seeds/workflows.toml").unwrap().status,
            Status::Missing
        );
        assert_eq!(
            status_of(&r, "seeds/sensors.toml").unwrap().status,
            Status::Invalid
        );
    }

    /// A GAUGE opens nothing (design 02894662, backlog e955e8e9), so its
    /// row names no workflow and the cross-check has no kind to look
    /// for — Algedonic's `stripe-balance` sensor in the tenant's own
    /// spelling passes. Its credential is still a reference into
    /// another file, and still held.
    #[test]
    fn a_gauge_names_no_workflow_and_still_names_a_declared_credential() {
        let dir = sensor_fixture("boss-cli-tenant-check-sensor-gauge");
        put(
            &dir,
            "seeds/sensors.toml",
            "[[sensor]]\nid = \"stripe-balance\"\nsource = \"stripe-balance\"\n\
             credential = \"stripe-restricted-read\"\nevery_minutes = 15\n",
        );
        let row = status_of(&check(&dir), "seeds/sensors.toml")
            .cloned()
            .unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");

        put(
            &dir,
            "seeds/sensors.toml",
            "[[sensor]]\nid = \"stripe-balance\"\nsource = \"stripe-balance\"\n\
             credential = \"stripe-write-key\"\nevery_minutes = 15\n",
        );
        let row = status_of(&check(&dir), "seeds/sensors.toml")
            .cloned()
            .unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("stripe-write-key"), "{row:?}");
    }

    /// The other reference of the same shape in the same file: the
    /// `credentials` registry id the poller reads the source with.
    /// `boss tenant publish` sends the credentials BEFORE the sensors
    /// for this reason, so a dangling one lands a sensor the poller
    /// cannot run.
    #[test]
    fn a_sensor_naming_a_credential_nobody_declares_is_invalid() {
        let dir = sensor_fixture("boss-cli-tenant-check-sensor-credential");
        put(
            &dir,
            "seeds/sensors.toml",
            "[[sensor]]\nid = \"stripe-sponsorships\"\nsource = \"stripe\"\n\
             credential = \"stripe-write-key\"\nevery_minutes = 15\n\
             opens = \"receive-a-sponsorship\"\nsubject_kind = \"custom\"\n",
        );
        let row = status_of(&check(&dir), "seeds/sensors.toml")
            .cloned()
            .unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("stripe-sponsorships")
                && row.detail.contains("stripe-write-key")
                && row.detail.contains("seeds/credentials.toml"),
            "{row:?}"
        );

        put(
            &dir,
            "seeds/sensors.toml",
            "[[sensor]]\nid = \"stripe-sponsorships\"\nsource = \"stripe\"\n\
             credential = \"stripe-restricted-read\"\nevery_minutes = 15\n\
             opens = \"receive-a-sponsorship\"\nsubject_kind = \"custom\"\n",
        );
        assert_eq!(
            status_of(&check(&dir), "seeds/sensors.toml")
                .unwrap()
                .status,
            Status::Ok
        );

        // And a tenant that wrote NO credentials file is not judged
        // against one: that registry is optional and the instance may
        // hold it on its own (design e187198f). The workflow roster is
        // required of every tenant, so it has no such exemption — the
        // case above still refuses with the file absent.
        std::fs::remove_file(dir.join("seeds/credentials.toml")).unwrap();
        let row = status_of(&check(&dir), "seeds/sensors.toml")
            .cloned()
            .unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");
    }

    /// The compiled roster IS `infra/platform/workflows/` — the
    /// directory, not a hand-kept list (CLAUDE.md §9a) — and the kind
    /// is the file name, which is the rule
    /// `infra/gcp/publish-workflow.sh` applies. It also catches the
    /// shared-target-dir staleness boss-testing's build.rs documents: a
    /// roster linked from a neighbouring checkout's build would
    /// disagree with this checkout's directory.
    #[test]
    fn the_platform_workflow_roster_is_the_directory() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../infra/platform/workflows");
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .expect("infra/platform/workflows/ exists")
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .map(|p| p.file_stem().unwrap().to_string_lossy().into_owned())
            .collect();
        on_disk.sort();
        let mut compiled: Vec<String> = PLATFORM_WORKFLOW_KINDS
            .iter()
            .map(|k| (*k).to_string())
            .collect();
        compiled.sort();
        assert_eq!(
            compiled, on_disk,
            "PLATFORM_WORKFLOW_KINDS is not infra/platform/workflows/*.toml — rebuild"
        );
        for kind in PLATFORM_WORKFLOW_KINDS {
            let text = std::fs::read_to_string(dir.join(format!("{kind}.toml"))).unwrap();
            assert!(
                text.lines()
                    .any(|l| l.trim() == format!("kind = \"{kind}\"")),
                "{kind}.toml declares a kind other than its file name — the roster reads \
                 the name, as publish-workflow.sh does"
            );
        }
    }
    /// A credential declaration (backlog ee368d0c) is judged by the
    /// registry's own loader: a row that smuggles a value under a key
    /// the shape does not name is INVALID naming the KEY and the line —
    /// never the text under it — and a stray table name is refused.
    #[test]
    fn a_credential_row_carrying_a_value_is_invalid_naming_the_key_not_the_value() {
        let dir = scratch_dir("boss-cli-tenant-check-credentials");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        let seeds = dir.join("seeds");
        boss_testing::scratch::create_dir(&seeds);
        write_file(&seeds.join("workflows.toml"), "");
        write_file(
            &seeds.join("credentials.toml"),
            "[[credential]]\nid = \"stripe-restricted-read\"\nkind = \"stripe-restricted-key\"\n\
             issuer = \"stripe\"\nprincipal = \"the account\"\n\
             storage_location = \"k8s Secret boss/x key y\"\n\
             value = \"sk_live_not_a_real_key\"\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/credentials.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("value"), "{row:?}");
        assert!(row.detail.contains("line 7"), "{row:?}");
        assert!(
            !row.detail.contains("sk_live"),
            "the verdict must never echo the text under the key: {row:?}"
        );

        write_file(
            &seeds.join("credentials.toml"),
            "[[credentials]]\nid = \"x\"\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/credentials.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("[[credential]]"), "{row:?}");
    }

    /// The two ledger rule files (backlog a40541cb) are judged by the
    /// ledger's own loaders: an unbalanced posting rule is INVALID
    /// naming the rule, a projection whose `when` key is not a pointer
    /// is INVALID naming the key, and a stray table name is refused.
    #[test]
    fn a_bad_ledger_rule_row_is_invalid_by_name() {
        let dir = scratch_dir("boss-cli-tenant-check-ledger-rules");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        let seeds = dir.join("seeds");
        boss_testing::scratch::create_dir(&seeds);
        write_file(&seeds.join("workflows.toml"), "");
        write_file(
            &seeds.join("posting_rules.toml"),
            "[[posting_rule]]\nfact_kind = \"finance.sponsorship.received\"\nbasis = \"cash\"\n\
             lines = [\n\
               { account_code = \"1010\", side = \"debit\", amount_path = \"/amount_cents\" },\n\
               { account_code = \"4100\", side = \"credit\", amount_path = \"/amount_cents\" },\n\
               { account_code = \"6100\", side = \"debit\", amount_path = \"/fee_cents\" },\n\
             ]\n",
        );
        write_file(
            &seeds.join("fact_projection_rules.toml"),
            "[[projection]]\nevent_kind = \"step.done.task\"\n\
             when = { \"spec_slug\" = \"recognize\" }\n\
             fact_kind = \"finance.sponsorship.received\"\nsource_table = \"jobs\"\n\
             source_id_path = \"/job_id\"\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/posting_rules.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("finance.sponsorship.received v1"),
            "{row:?}"
        );
        assert!(row.detail.contains("not balanced"), "{row:?}");
        let row = status_of(&r, "seeds/fact_projection_rules.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("spec_slug"), "{row:?}");

        // A projection on a family the platform stream does not ingest
        // is dead air live (backlog 94f20e76): INVALID naming the family.
        write_file(
            &seeds.join("fact_projection_rules.toml"),
            "[[projection]]\nevent_kind = \"products.returned\"\n\
             fact_kind = \"finance.return.recognized\"\nsource_table = \"products_return\"\n\
             source_id_path = \"/source_id\"\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/fact_projection_rules.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("products.>"), "{row:?}");
        assert!(row.detail.contains("stream_subjects"), "{row:?}");

        write_file(
            &seeds.join("posting_rules.toml"),
            "[[posting_rules]]\nfact_kind = \"x\"\n",
        );
        write_file(
            &seeds.join("fact_projection_rules.toml"),
            "[[projections]]\nevent_kind = \"x\"\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/posting_rules.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("[[posting_rule]]"), "{row:?}");
        let row = status_of(&r, "seeds/fact_projection_rules.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("[[projection]]"), "{row:?}");
    }

    /// The chart of accounts (backlog 41af5195) is judged by the
    /// ledger door's own validation: the real tenant's chart is OK and
    /// the detail names its rows; a kind outside the table's enum, a
    /// code declared twice and a parent not declared before its child
    /// are INVALID by row, in the door's words; rows under the wrong
    /// table name parse to nothing and are refused rather than passed.
    #[test]
    fn a_chart_of_accounts_is_judged_by_the_ledger_doors_own_validation() {
        let dir = scratch_dir("boss-cli-tenant-check-chart");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        let seeds = dir.join("seeds");
        boss_testing::scratch::create_dir(&seeds);
        write_file(&seeds.join("workflows.toml"), "");
        write_file(
            &seeds.join("chart_of_accounts.toml"),
            "[[account]]\ncode = \"1000\"\nname = \"Bank\"\nkind = \"asset\"\nnormal_balance = \"debit\"\n\
             [[account]]\ncode = \"1010\"\nname = \"Stripe balance\"\nkind = \"asset\"\n\
             normal_balance = \"debit\"\nparent = \"1000\"\n\
             [[account]]\ncode = \"4100\"\nname = \"Sponsorship revenue\"\nkind = \"revenue\"\n\
             normal_balance = \"credit\"\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/chart_of_accounts.toml").unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");
        assert!(
            row.detail.starts_with("3 accounts")
                && row
                    .detail
                    .contains("1010 Stripe balance (asset/debit, under 1000)")
                && row
                    .detail
                    .contains("4100 Sponsorship revenue (revenue/credit)"),
            "{row:?}"
        );

        write_file(
            &seeds.join("chart_of_accounts.toml"),
            "[[account]]\ncode = \"6200\"\nname = \"Infrastructure\"\nkind = \"cost\"\nnormal_balance = \"debit\"\n",
        );
        let row = check(&dir);
        let row = status_of(&row, "seeds/chart_of_accounts.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("account #1 (6200)") && row.detail.contains("cost"),
            "{row:?}"
        );

        write_file(
            &seeds.join("chart_of_accounts.toml"),
            "[[account]]\ncode = \"1010\"\nname = \"Stripe balance\"\nkind = \"asset\"\n\
             normal_balance = \"debit\"\nparent = \"1000\"\n",
        );
        let row = check(&dir);
        let row = status_of(&row, "seeds/chart_of_accounts.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("parent `1000`") && row.detail.contains("earlier"),
            "{row:?}"
        );

        write_file(
            &seeds.join("chart_of_accounts.toml"),
            "[[accounts]]\ncode = \"x\"\n",
        );
        let row = check(&dir);
        let row = status_of(&row, "seeds/chart_of_accounts.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("[[account]]"), "{row:?}");
    }

    /// Every `(invoice, revenue_category)` Class a tenant declares names
    /// the revenue account its invoice lines post to (backlog aa860c6d):
    /// the account lives on the Class as `metadata.gl_account`, so a
    /// Class that names none, or names a code the tenant's chart does
    /// not declare as revenue, is INVALID naming the Class — refused at
    /// check, and so at publish, instead of at the first invoice. With
    /// no chart file the account may be the instance's own, so only its
    /// presence is judged.
    #[test]
    fn every_revenue_category_class_names_a_declared_revenue_account() {
        let dir = scratch_dir("boss-cli-tenant-check-revenue-classes");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        let seeds = dir.join("seeds");
        boss_testing::scratch::create_dir(&seeds);
        write_file(&seeds.join("workflows.toml"), "");
        let class = |code: &str, metadata: &str| {
            format!(
                "{{\"subject_kind\": \"invoice\", \"code\": \"{code}\", \"display_name\": \"{code}\", \
                 \"member_attribute\": \"revenue_category\"{metadata}}}"
            )
        };
        let classes = |rows: &[String]| format!("[{}]", rows.join(",\n"));

        // No chart file: presence is judged, the code is not.
        write_file(
            &seeds.join("classes.json"),
            &classes(&[class(
                "hosting",
                ", \"metadata\": {\"gl_account\": \"4400\"}",
            )]),
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/classes.json").unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");

        write_file(
            &seeds.join("classes.json"),
            &classes(&[class("hosting", "")]),
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/classes.json").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("`hosting`") && row.detail.contains("gl_account"),
            "{row:?}"
        );

        // With a chart: the account must be one it declares as revenue.
        write_file(
            &seeds.join("chart_of_accounts.toml"),
            "[[account]]\ncode = \"1000\"\nname = \"Bank\"\nkind = \"asset\"\nnormal_balance = \"debit\"\n\
             [[account]]\ncode = \"4400\"\nname = \"Hosting revenue\"\nkind = \"revenue\"\n\
             normal_balance = \"credit\"\n",
        );
        write_file(
            &seeds.join("classes.json"),
            &classes(&[class(
                "hosting",
                ", \"metadata\": {\"gl_account\": \"4400\"}",
            )]),
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/classes.json").unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");

        for account in ["4300", "1000"] {
            write_file(
                &seeds.join("classes.json"),
                &classes(&[
                    class("hosting", ", \"metadata\": {\"gl_account\": \"4400\"}"),
                    class(
                        "support",
                        &format!(", \"metadata\": {{\"gl_account\": \"{account}\"}}"),
                    ),
                ]),
            );
            let r = check(&dir);
            let row = status_of(&r, "seeds/classes.json").unwrap();
            assert_eq!(row.status, Status::Invalid, "{account}: {row:?}");
            assert!(
                row.detail.contains("`support`") && row.detail.contains(&format!("`{account}`")),
                "{row:?}"
            );
        }
    }

    /// The tax regime (backlog 7f163e58) is judged by the ledger
    /// loader's own validation AND against the chart: the migration's
    /// regime over a chart that declares its accounts is OK and the
    /// detail names the kinds and states; a kind naming an account the
    /// chart does not declare is INVALID naming the kind and the code;
    /// with no chart file at all any kind naming an account is
    /// refused; an empty file is OK (a tenant with nothing to file
    /// yet); a rate outside the table's CHECK is INVALID by row; and
    /// rows under a wrong table name are refused naming the two this
    /// reads rather than passed as nothing.
    #[test]
    fn a_tax_seed_is_judged_by_the_ledger_loader_and_against_the_chart() {
        let dir = scratch_dir("boss-cli-tenant-check-tax");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        let seeds = dir.join("seeds");
        boss_testing::scratch::create_dir(&seeds);
        write_file(&seeds.join("workflows.toml"), "");
        const TAX: &str = "[[tax_kind]]\nkind = \"sales\"\nliability_account = \"2300\"\n\
             derive_basis = \"period-sales-tax\"\n\
             [[tax_kind]]\nkind = \"income\"\nliability_account = \"2310\"\n\
             expense_account = \"6500\"\n\
             [[sales_tax_rate]]\nstate = \"CA\"\njurisdiction = \"US-CA\"\nrate_bps = 725\n\
             [[sales_tax_rate]]\nstate = \"OR\"\njurisdiction = \"US-OR\"\nrate_bps = 0\n";
        write_file(&seeds.join("tax.toml"), TAX);

        // No chart at all: the first kind's account is refused.
        let r = check(&dir);
        let row = status_of(&r, "seeds/tax.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("tax kind #1 (sales)")
                && row.detail.contains("`2300`")
                && row.detail.contains("no seeds/chart_of_accounts.toml"),
            "{row:?}"
        );

        // A chart missing one of them: refused naming that kind and code.
        write_file(
            &seeds.join("chart_of_accounts.toml"),
            "[[account]]\ncode = \"2300\"\nname = \"Sales tax payable\"\nkind = \"liability\"\n\
             normal_balance = \"credit\"\n\
             [[account]]\ncode = \"2310\"\nname = \"Income tax payable\"\nkind = \"liability\"\n\
             normal_balance = \"credit\"\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/tax.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("tax kind #2 (income)")
                && row.detail.contains("expense_account")
                && row.detail.contains("`6500`")
                && row.detail.contains("does not declare"),
            "{row:?}"
        );
        assert!(
            r.rows
                .iter()
                .any(|x| x.path == "seeds/chart_of_accounts.toml" && x.status == Status::Ok)
        );

        // The chart declaring all three: OK, and the detail reads the regime.
        write_file(
            &seeds.join("chart_of_accounts.toml"),
            "[[account]]\ncode = \"2300\"\nname = \"Sales tax payable\"\nkind = \"liability\"\n\
             normal_balance = \"credit\"\n\
             [[account]]\ncode = \"2310\"\nname = \"Income tax payable\"\nkind = \"liability\"\n\
             normal_balance = \"credit\"\n\
             [[account]]\ncode = \"6500\"\nname = \"Income tax expense\"\nkind = \"expense\"\n\
             normal_balance = \"debit\"\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/tax.toml").unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");
        assert_eq!(
            row.detail,
            "2 tax kinds: sales (2300), income (2310 <- 6500); 2 sales-tax rates: CA OR"
        );
        assert!(r.passed());

        // Empty: OK, and says so.
        write_file(&seeds.join("tax.toml"), "# after the first sellable SKU\n");
        let r = check(&dir);
        let row = status_of(&r, "seeds/tax.toml").unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");
        assert!(
            row.detail.contains("0 tax kinds") && row.detail.contains("nothing to file"),
            "{row:?}"
        );

        // The loader's own refusals, by row.
        write_file(
            &seeds.join("tax.toml"),
            "[[sales_tax_rate]]\nstate = \"CA\"\njurisdiction = \"US-CA\"\nrate_bps = 2500\n",
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/tax.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("sales tax rate #1 (CA)") && row.detail.contains("2500"),
            "{row:?}"
        );
        write_file(&seeds.join("tax.toml"), "[[tax_kinds]]\nkind = \"sales\"\n");
        let r = check(&dir);
        let row = status_of(&r, "seeds/tax.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("tax_kinds") && row.detail.contains("sales_tax_rate"),
            "{row:?}"
        );
    }

    /// The scaffold's tax file is EMPTY with the reason in its comment
    /// (design 18cf4272: filled after the first sellable SKU), and the
    /// demo tenant's carries the migration's regime — five kinds, 27
    /// states — over a chart that declares every account they name.
    #[test]
    fn the_scaffolded_tax_file_is_empty_by_design_and_the_examples_carry_the_migrations() {
        let dir = scratch_dir("boss-cli-tenant-init-tax").join("acme");
        init("acme", Some(&dir)).unwrap();
        let tax = std::fs::read_to_string(dir.join("seeds/tax.toml")).unwrap();
        assert!(
            tax.lines()
                .all(|l| l.trim().is_empty() || l.starts_with('#')),
            "{tax}"
        );
        assert!(
            tax.contains("EMPTY ON PURPOSE")
                && tax.contains("first sellable SKU")
                && tax.contains("18cf4272"),
            "{tax}"
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/tax.toml").unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");

        let demo = boss_testing::repo_root().join("examples/brewery/seeds/tax.toml");
        let seed = boss_ledger::tax_registry::load_tax_toml(&demo).unwrap();
        assert_eq!(seed.tax_kind.len(), 5);
        assert_eq!(seed.sales_tax_rate.len(), 27);
        let codes: Vec<String> = seed.account_codes().into_iter().collect();
        // 6550 joined the five when the per-production kind took the
        // expense account its accruals debit (backlog c0b83e13): the
        // row is the one definition of both of a kind's accounts.
        assert_eq!(codes, ["2150", "2300", "2310", "2320", "6500", "6550"]);
        let r = check(&boss_testing::repo_root().join("examples/brewery"));
        let row = status_of(&r, "seeds/tax.toml").unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");
        assert!(
            row.detail.starts_with("5 tax kinds:") && row.detail.contains("27 sales-tax rates"),
            "{row:?}"
        );
    }

    /// A RULE DECLARATION IS JUDGED BY THE DISPATCHER'S OWN READER
    /// (backlog 458971ef): the product's `[[rule]]` parser, the same
    /// `validate` the publish door applies, and the handler roster the
    /// product's own rules are held to (`cascade::handler_emits`). Each
    /// refusal names the rule and the field, in the loader's words;
    /// the rows under a wrong table name parse to nothing and are
    /// refused rather than passed.
    #[test]
    fn a_bad_rule_row_is_invalid_by_name() {
        let dir = scratch_dir("boss-cli-tenant-check-rules");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        let seeds = dir.join("seeds");
        boss_testing::scratch::create_dir(&seeds);
        write_file(&seeds.join("workflows.toml"), "");
        let rules = |body: &str| {
            write_file(&seeds.join("rules.toml"), body);
            let r = check(&dir);
            status_of(&r, "seeds/rules.toml").unwrap().clone()
        };

        // A handler no build of BOSS has. (This row first named
        // jobs.complete_step_matching, "the sibling car's handler,
        // not yet landed" — it landed on #423 while this car waited,
        // and the row read OK: a fixture must not depend on what a
        // sibling car has not yet done.)
        let row = rules(
            "[[rule]]\nname = \"site-live\"\nwhy = \"\"\"\na reactor\n\"\"\"\n\
             on_event = \"jobs.job.closed\"\n[[rule.do]]\nhandler = \"jobs.no_such_handler\"\n",
        );
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("site-live") && row.detail.contains("jobs.no_such_handler"),
            "{row:?}"
        );
        assert!(row.detail.contains("handler_emits"), "{row:?}");

        // No why: the product's own guard, in its words.
        let row = rules(
            "[[rule]]\nname = \"mute\"\non_event = \"jobs.job.closed\"\n\
             [[rule.do]]\nhandler = \"messages.notify\"\n",
        );
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("`mute`") && row.detail.contains("why"),
            "{row:?}"
        );

        // A predicate that will not parse: the publish door's own gate.
        let row = rules(
            "[[rule]]\nname = \"broken\"\nwhy = \"\"\"\na reactor\n\"\"\"\n\
             on_event = \"jobs.job.closed\"\nwhen = \"kind = (\"\n\
             [[rule.do]]\nhandler = \"messages.notify\"\n",
        );
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("broken"), "{row:?}");

        // The wrong table name is refused by the parser itself, naming
        // both names — it used to parse to zero rules and be caught a
        // step later by the stray guard, until the registry's key set
        // was closed (backlog a2358e7c F3, 2026-09-19).
        let row = rules("[[rules]]\nname = \"x\"\n");
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("`rules`") && row.detail.contains("`rule`"),
            "{row:?}"
        );

        // Empty is a tenant with no reactors, not a defect.
        let row = rules("# none yet\n");
        assert_eq!(row.status, Status::Ok, "{row:?}");
        assert!(row.detail.contains("0 rules"), "{row:?}");
    }

    /// A RULE NAMES ROWS IN ANOTHER FILE, and the check holds the two
    /// together the way it holds a sensor's `opens` (backlog 192d49f1,
    /// the b8d8c928 shape). Observed 2026-09-25 by run 4cb2a8be: a rule
    /// spawning `measure-the-page` passed while no workflow declared that
    /// kind, so every firing would have spawned nothing. The refusal
    /// names the rule and the reference.
    #[test]
    fn a_rule_naming_a_workflow_or_step_nobody_declares_is_invalid_naming_the_rule() {
        let dir = sensor_fixture("boss-cli-tenant-check-rule-refs");
        let rules = |body: &str| {
            put(&dir, "seeds/rules.toml", body);
            status_of(&check(&dir), "seeds/rules.toml")
                .cloned()
                .unwrap()
        };
        let spawn = |kind: &str| {
            format!(
                "[[rule]]\nname = \"measure-on-close\"\nwhy = \"\"\"\na reactor\n\"\"\"\n\
                 on_event = \"jobs.job.closed\"\n[[rule.do]]\nhandler = \"jobs.spawn\"\n\
                 args = {{ kind = '{kind}', subject_kind = '\"custom\"', subject = '\"www\"' }}\n"
            )
        };

        // The observed case: a literal kind no workflow declares.
        let row = rules(&spawn("\"measure-the-page\""));
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("measure-on-close") && row.detail.contains("measure-the-page"),
            "the refusal names the rule and the kind: {row:?}"
        );
        assert!(row.detail.contains("seeds/workflows.toml"), "{row:?}");

        // A kind the tenant declares, and one the product ships, pass.
        assert_eq!(
            rules(&spawn("\"receive-a-sponsorship\"")).status,
            Status::Ok
        );
        assert_eq!(rules(&spawn("\"backlog-item\"")).status, Status::Ok);
        // A kind computed per firing has no fixed value to judge offline.
        assert_eq!(rules(&spawn("kind")).status, Status::Ok);

        let linked = |route: &str| {
            format!(
                "[[rule]]\nname = \"close-the-ask\"\nwhy = \"\"\"\na reactor\n\"\"\"\n\
                 on_event = \"jobs.job.closed\"\n[[rule.do]]\n\
                 handler = \"jobs.complete_linked_step\"\n\
                 args = {{ link = '\"asked_by\"', steps = '\"sponsored\"', route = '{route}' }}\n"
            )
        };
        // A route onto a kind nobody declares.
        let row = rules(&linked(
            r#""[{\"kind\": \"no-such-kind\", \"step\": \"triage\", \"metadata\": {}}]""#,
        ));
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("close-the-ask") && row.detail.contains("no-such-kind"),
            "{row:?}"
        );
        // A route onto a step the tenant's own workflow does not have.
        let row = rules(&linked(
            r#""[{\"kind\": \"receive-a-sponsorship\", \"step\": \"triage\", \"metadata\": {}}]""#,
        ));
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(
            row.detail.contains("close-the-ask")
                && row.detail.contains("`triage`")
                && row.detail.contains("receive-a-sponsorship"),
            "the refusal names the rule, the step and the kind: {row:?}"
        );
        // A route the handler cannot read routes nothing, silently.
        let row = rules(&linked(r#""{\"kind\": \"receive-a-sponsorship\"}""#));
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("close-the-ask"), "{row:?}");
        // A step the tenant's workflow has, the single-object shape the
        // handler still reads, and a platform kind's route all pass.
        let row = rules(&linked(
            r#""{\"kind\": \"receive-a-sponsorship\", \"step\": \"sponsored\", \"metadata\": {}}""#,
        ));
        assert_eq!(row.status, Status::Ok, "{row:?}");
        let row = rules(&linked(
            r#""[{\"kind\": \"backlog-item\", \"step\": \"triage\", \"metadata\": {}}]""#,
        ));
        assert_eq!(row.status, Status::Ok, "{row:?}");
    }

    #[test]
    fn a_linked_step_route_can_name_a_step_in_either_declared_workflow_row() {
        let dir = sensor_fixture("boss-cli-tenant-check-rule-versions");
        let later = ONE_WORKFLOW.replace("sponsored", "recognized");
        put(
            &dir,
            "seeds/workflows.toml",
            &format!("{ONE_WORKFLOW}\n{later}"),
        );

        for (slug, expected) in [
            ("sponsored", Status::Ok),
            ("recognized", Status::Ok),
            ("missing", Status::Invalid),
        ] {
            put(
                &dir,
                "seeds/rules.toml",
                &format!(
                    "[[rule]]\nname = \"close-the-ask\"\nwhy = \"\"\"\ncarries routing evidence\n\"\"\"\n\
                     on_event = \"jobs.job.closed\"\n[[rule.do]]\n\
                     handler = \"jobs.complete_linked_step\"\n\
                     args = {{ link = '\"asked_by\"', steps = '\"sponsored\"', \
                     route = '\"{{\\\"kind\\\": \\\"receive-a-sponsorship\\\", \\\"step\\\": \\\"{slug}\\\", \\\"metadata\\\": {{}}}}\"' }}\n"
                ),
            );
            let report = check(&dir);
            assert_eq!(
                status_of(&report, "seeds/workflows.toml").unwrap().status,
                Status::Ok
            );
            let row = status_of(&report, "seeds/rules.toml").unwrap();
            assert_eq!(row.status, expected, "{row:?}");
        }
    }

    #[test]
    fn completing_steps_checks_literal_kinds_against_the_workflow_roster() {
        let dir = sensor_fixture("boss-cli-tenant-check-completion-kinds");
        for handler in [
            "jobs.complete_step_matching",
            "jobs.complete_step_from_record",
        ] {
            let check_kind = |kind: &str| {
                put(
                    &dir,
                    "seeds/rules.toml",
                    &format!(
                        "[[rule]]\nname = \"test-rule\"\nwhy = \"\"\"\ncloses the step\n\"\"\"\n\
                         on_event = \"jobs.job.closed\"\n[[rule.do]]\n\
                         handler = \"{handler}\"\nargs = {{ kind = '{kind}' }}\n"
                    ),
                );
                status_of(&check(&dir), "seeds/rules.toml").unwrap().clone()
            };
            let row = check_kind("\"missing-kind\"");
            assert_eq!(row.status, Status::Invalid, "{row:?}");
            assert!(
                row.detail.contains(handler) && row.detail.contains("missing-kind"),
                "{row:?}"
            );
            for valid in ["\"receive-a-sponsorship\"", "\"backlog-item\"", "kind"] {
                assert_eq!(check_kind(valid).status, Status::Ok, "{handler}: {valid}");
            }
        }
    }

    #[test]
    fn a_missing_required_file_fails_and_an_absent_optional_one_is_silent() {
        let dir = scratch_dir("boss-cli-tenant-check-missing");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        let r = check(&dir);
        let wf = status_of(&r, "seeds/workflows.toml").unwrap();
        assert_eq!(wf.status, Status::Missing, "{wf:?}");
        assert!(wf.detail.contains("required"), "{wf:?}");
        assert!(status_of(&r, "seeds/policy_rules.toml").is_none());
        assert!(!r.passed());
    }

    #[test]
    fn the_manifest_is_accepted_at_either_spelling_and_needs_a_tenant_id() {
        // N-1 spelling: the examples keep it under seeds/ because the
        // deployment's BOSS_TENANT_MANIFEST_TOML points there (car 2).
        let dir = scratch_dir("boss-cli-tenant-check-manifest-under-seeds");
        put(&dir, "seeds/tenant.toml", "[meta]\ntenant_id = \"t\"\n");
        put(&dir, "seeds/workflows.toml", "");
        let r = check(&dir);
        assert_eq!(
            status_of(&r, "seeds/tenant.toml").unwrap().status,
            Status::Ok
        );
        assert!(status_of(&r, "tenant.toml").is_none());

        let dir = scratch_dir("boss-cli-tenant-check-manifest-no-id");
        write_file(&dir.join("tenant.toml"), "[modules]\nledger = true\n");
        let r = check(&dir);
        let m = status_of(&r, "tenant.toml").unwrap();
        assert_eq!(m.status, Status::Invalid, "{m:?}");
        assert!(m.detail.contains("tenant_id"), "{m:?}");
    }

    #[test]
    fn tenant_check_refuses_a_retired_public_read() {
        let dir = scratch_dir("boss-cli-tenant-check-public-read-retired");
        put(&dir, "seeds/workflows.toml", "");
        put(
            &dir,
            "tenant.toml",
            "[meta]\ntenant_id = \"t\"\n[gateway]\npublic_reads = [\"/api/jobs/live\", \"/api/jobs/summary\"]\n",
        );
        let report = check(&dir);
        let manifest = status_of(&report, "tenant.toml").unwrap();
        assert_eq!(manifest.status, Status::Invalid, "{manifest:?}");
        assert!(!report.passed());
        assert!(
            manifest.detail.contains("`/api/jobs/summary`"),
            "{manifest:?}"
        );
        assert!(manifest.detail.contains("/api/jobs/live"), "{manifest:?}");
    }

    #[test]
    fn tenant_check_accepts_whitespace_and_duplicate_public_reads() {
        let dir = scratch_dir("boss-cli-tenant-check-public-read-valid");
        put(&dir, "seeds/workflows.toml", "");
        put(
            &dir,
            "tenant.toml",
            "[meta]\ntenant_id = \"t\"\n[gateway]\npublic_reads = [\" /api/jobs/live \", \"/api/jobs/live\"]\n",
        );
        let report = check(&dir);
        let manifest = status_of(&report, "tenant.toml").unwrap();
        assert_eq!(manifest.status, Status::Ok, "{manifest:?}");
        assert!(report.passed());
    }

    /// A wrong app id stops at the check: the gateway would start without
    /// the file and say so in its log alone (backlog 3d42567d).
    #[test]
    fn tenant_check_refuses_what_is_not_an_apple_app_id() {
        let dir = scratch_dir("boss-cli-tenant-check-passkey-apps");
        put(&dir, "seeds/workflows.toml", "");
        for (id, want) in [
            ("ABCDE12345.test.app", Status::Ok),
            ("test.app", Status::Invalid),
        ] {
            put(
                &dir,
                "tenant.toml",
                &format!("[meta]\ntenant_id = \"t\"\n[gateway]\npasskey_apps = [\"{id}\"]\n"),
            );
            let report = check(&dir);
            let manifest = status_of(&report, "tenant.toml").unwrap();
            assert_eq!(manifest.status, want, "{manifest:?}");
            assert_eq!(report.passed(), want == Status::Ok);
            assert!(want == Status::Ok || manifest.detail.contains("`test.app`"));
        }
    }

    #[test]
    fn an_invalid_workflow_reports_the_loaders_own_error() {
        let dir = scratch_dir("boss-cli-tenant-check-bad-workflow");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        put(
            &dir,
            "seeds/workflows.toml",
            "[[workflow]]\nkind = \"x\"\nlabel = \"X\"\ncategory = \"c\"\nsubject_kinds = [\"custom\"]\n\
             [[workflow.step]]\ntitle = \"a\"\nkind = \"task\"\nready_when = \"steps.nope.done\"\n",
        );
        let r = check(&dir);
        let wf = status_of(&r, "seeds/workflows.toml").unwrap();
        assert_eq!(wf.status, Status::Invalid, "{wf:?}");
        assert!(!wf.detail.is_empty());
    }

    /// One tenant workflow whose task step is for `station`, and whose
    /// `metadata` is `metadata` (a TOML inline-table body, may be empty).
    fn station_audience_workflow(station: &str, metadata: &str) -> String {
        format!(
            "[[workflow]]\nkind = \"plan-a-campaign\"\nlabel = \"Plan a campaign\"\n\
             category = \"marketing\"\nsubject_kinds = [\"custom\"]\nmetadata = {{ {metadata} }}\n\n\
             [[workflow.step]]\ntitle = \"draft-brief\"\nkind = \"task\"\nready_when = \"true\"\n\
             audience = {{ station = \"{station}\" }}\n\n\
             [[workflow.step]]\ntitle = \"planned\"\nkind = \"outcome\"\n\
             ready_when = \"steps.draft-brief.done\"\n\
             metadata_defaults = {{ outcome_kind = \"completed\" }}\n\
             terminal = {{ outcome = \"planned\" }}\n"
        )
    }

    /// A station audience names a station that exists (backlog e9bb77b3).
    /// Tenant run ad88fe8f's draft declared `{ station = "marketing" }` on
    /// four steps and this check said PASS, though no marketing station
    /// exists anywhere: published, those steps would sit in no queue. The
    /// roster is the platform's own bundle, compiled in, and the tenant's
    /// stations file when it has one (15d97715). The refusal names the
    /// step and the station; a station the bundle declares passes.
    #[test]
    fn a_station_audience_naming_no_station_is_invalid_naming_the_step_and_the_station() {
        let dir = scratch_dir("boss-cli-tenant-check-station-audience-missing");
        put(&dir, "tenant.toml", "[meta]\ntenant_id = \"t\"\n");
        put(
            &dir,
            "seeds/workflows.toml",
            &station_audience_workflow("marketing", ""),
        );
        let wf = status_of(&check(&dir), "seeds/workflows.toml")
            .unwrap()
            .clone();
        assert_eq!(wf.status, Status::Invalid, "{wf:?}");
        assert!(wf.detail.contains("draft-brief"), "{wf:?}");
        assert!(wf.detail.contains("`marketing`"), "{wf:?}");

        let dir = scratch_dir("boss-cli-tenant-check-station-audience-present");
        put(&dir, "tenant.toml", "[meta]\ntenant_id = \"t\"\n");
        put(
            &dir,
            "seeds/workflows.toml",
            &station_audience_workflow("design-review", ""),
        );
        let wf = status_of(&check(&dir), "seeds/workflows.toml")
            .unwrap()
            .clone();
        assert_eq!(wf.status, Status::Ok, "{wf:?}");
    }

    /// The compiled station rows ARE `infra/platform/stations/` as the
    /// seed loads it (CLAUDE.md §9a): a stale build would judge tenant
    /// audiences against a roster the deployment no longer runs.
    #[test]
    fn the_compiled_station_rows_are_the_platform_station_bundle() {
        let bundle = boss_jobs::seed_loader::load_stations(
            boss_jobs::station_seed::platform_stations_path(),
        )
        .expect("the platform station bundle parses");
        let names = |rows: &[boss_jobs::stations::StationSpec]| {
            let mut n: Vec<String> = rows.iter().map(|s| s.name.clone()).collect();
            n.sort();
            n
        };
        let compiled = platform_stations().expect("the compiled rows parse");
        assert_eq!(
            names(&compiled),
            names(&bundle),
            "PLATFORM_STATION_FILES is not infra/platform/stations/*.toml — rebuild"
        );
    }

    /// The owner half, judged by `station_tree::validate_protocol_owners`:
    /// an owner id no active standing station carries is invalid, and the
    /// engineering station's id passes.
    #[test]
    fn an_owner_naming_no_standing_station_is_invalid_naming_the_owner() {
        let ghost = "00000000-0000-4000-8000-000000000000";
        let dir = scratch_dir("boss-cli-tenant-check-owner-missing");
        put(&dir, "tenant.toml", "[meta]\ntenant_id = \"t\"\n");
        put(
            &dir,
            "seeds/workflows.toml",
            &station_audience_workflow("design-review", &format!("owner = \"{ghost}\"")),
        );
        let wf = status_of(&check(&dir), "seeds/workflows.toml")
            .unwrap()
            .clone();
        assert_eq!(wf.status, Status::Invalid, "{wf:?}");
        assert!(wf.detail.contains(ghost), "{wf:?}");

        let engineering = boss_jobs::seed_loader::load_stations(
            boss_jobs::station_seed::platform_stations_path(),
        )
        .expect("the platform station bundle parses")
        .into_iter()
        .find(|s| s.name == "engineering")
        .and_then(|s| s.id)
        .expect("the bundle declares the engineering station with an id");
        let dir = scratch_dir("boss-cli-tenant-check-owner-present");
        put(&dir, "tenant.toml", "[meta]\ntenant_id = \"t\"\n");
        put(
            &dir,
            "seeds/workflows.toml",
            &station_audience_workflow("design-review", &format!("owner = \"{engineering}\"")),
        );
        let wf = status_of(&check(&dir), "seeds/workflows.toml")
            .unwrap()
            .clone();
        assert_eq!(wf.status, Status::Ok, "{wf:?}");
    }

    /// The demo roster had one reader, boss-observability, and it
    /// retired as superseded-by (backlog 467175e7, car B, 2026-09-23):
    /// the contract no longer names `seeds/demo_agents.toml`, so a
    /// bundle that still ships one is told the file is read by nothing
    /// rather than judged OK by a loader for a service no pod starts.
    /// Since 15d97715 it is REFUSED, not reported (the test below).
    #[test]
    fn a_demo_roster_is_no_longer_part_of_the_contract() {
        let dir = scratch_dir("boss-cli-tenant-check-retired-demo-roster");
        write_file(&dir.join("tenant.toml"), "[meta]\ntenant_id = \"t\"\n");
        put(&dir, "seeds/demo_agents.toml", "[[agent]]\nid = \"a\"\n");
        let r = check(&dir);
        let row = status_of(&r, "seeds/demo_agents.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
    }

    /// A seed file nothing publishes fails the check (backlog 15d97715).
    /// On 2026-11-30 a tenant wrote `seeds/stations.toml`, this check
    /// answered `1 unknown - PASS`, and publish wrote nothing from it:
    /// no evidence read as a pass. INVALID rather than a new failing
    /// word, because the converge names the first INVALID or MISSING row
    /// and reads a failure with neither as "not checked"
    /// (infra/forge/cluster-deploy-lib.sh `tenant_check`). A file at the
    /// ROOT that nothing reads is still only reported: the converge
    /// stages none of them (the same function's contract).
    #[test]
    fn a_seed_file_the_contract_does_not_name_fails_the_check() {
        let dir = scratch_dir("boss-cli-tenant-check-unknown-seed").join("acme");
        init("acme", Some(&dir)).unwrap();
        put(&dir, "notes.toml", "a = 1\n");
        let r = check(&dir);
        assert!(r.passed(), "{}", r.render(&dir));
        assert_eq!(status_of(&r, "notes.toml").unwrap().status, Status::Unknown);

        put(&dir, "seeds/teams.toml", "[[team]]\nname = \"a\"\n");
        let r = check(&dir);
        let row = status_of(&r, "seeds/teams.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("docs/tenant-contract.md"), "{row:?}");
        assert!(!r.passed());
        assert!(
            passing_receipt(&r.render(&dir)).is_err(),
            "{}",
            r.render(&dir)
        );
    }

    const MARKETING: &str = "11111111-1111-4111-8111-111111111111";
    const STUDIO: &str = "22222222-2222-4222-8222-222222222222";

    /// Two tenant stations, the second standing in the first and the
    /// first under the platform's root.
    fn two_stations() -> String {
        let root = platform_stations()
            .unwrap()
            .into_iter()
            .find(|s| s.id.is_some() && s.parent.is_none())
            .and_then(|s| s.id)
            .expect("the bundle has a root");
        format!(
            "[[station]]\nname = \"marketing\"\ntitle = \"Marketing\"\nkind = \"group\"\n\
             id = \"{MARKETING}\"\nparent = \"{root}\"\nmode = \"standing\"\n\
             predicate = {{ tags_any = [\"station:marketing\"] }}\n\n\
             [[station]]\nname = \"design-studio\"\ntitle = \"Design Studio\"\n\
             kind = \"group\"\nid = \"{STUDIO}\"\nparent = \"{MARKETING}\"\n\
             mode = \"standing\"\npredicate = {{ tags_any = [\"station:design-studio\"] }}\n"
        )
    }

    /// A tenant declares its stations (backlog 15d97715), and a workflow
    /// owned by one, or with a step for one, is judged against them and
    /// the platform's together. The protocol that could not check was
    /// owned by a station declared only at the live door.
    #[test]
    fn a_tenant_station_owns_a_tenant_workflow() {
        let dir = scratch_dir("boss-cli-tenant-check-own-stations");
        put(&dir, "tenant.toml", "[meta]\ntenant_id = \"t\"\n");
        put(
            &dir,
            "seeds/workflows.toml",
            &station_audience_workflow("marketing", &format!("owner = \"{STUDIO}\"")),
        );
        assert_eq!(
            status_of(&check(&dir), "seeds/workflows.toml")
                .unwrap()
                .status,
            Status::Invalid,
            "control: with no stations file the owner is refused"
        );
        put(&dir, "seeds/stations.toml", &two_stations());
        let r = check(&dir);
        assert!(r.passed(), "{}", r.render(&dir));
        let row = status_of(&r, "seeds/stations.toml").unwrap();
        assert_eq!(row.status, Status::Ok, "{row:?}");
        assert!(row.detail.contains("2 stations"), "{row:?}");
    }

    /// A stations file that does not stand is refused by its own row, and
    /// the workflow it would own is not refused a second time for it.
    #[test]
    fn a_refused_stations_file_is_the_one_refusal() {
        let dir = scratch_dir("boss-cli-tenant-check-bad-stations");
        put(&dir, "tenant.toml", "[meta]\ntenant_id = \"t\"\n");
        put(
            &dir,
            "seeds/workflows.toml",
            &station_audience_workflow("marketing", &format!("owner = \"{STUDIO}\"")),
        );
        put(
            &dir,
            "seeds/stations.toml",
            &format!("{}allocation = {{ \"host:w-1\" = 2 }}\n", two_stations()),
        );
        let r = check(&dir);
        let row = status_of(&r, "seeds/stations.toml").unwrap();
        assert_eq!(row.status, Status::Invalid, "{row:?}");
        assert!(row.detail.contains("allocation"), "{row:?}");
        assert!(row.detail.contains("design-studio"), "{row:?}");
        assert_eq!(
            status_of(&r, "seeds/workflows.toml").unwrap().status,
            Status::Ok
        );
    }

    /// CLAUDE.md §9a: the doc's table and the code's contract are one
    /// fact in two places, so the doc carries the rendered table
    /// between two markers and this test holds them equal.
    #[test]
    fn the_contract_doc_carries_the_codes_table() {
        let doc =
            std::fs::read_to_string(boss_testing::repo_root().join("docs/tenant-contract.md"))
                .expect("docs/tenant-contract.md exists");
        let begin = doc
            .find(TABLE_BEGIN)
            .expect("doc has the contract-table begin marker");
        let end = doc.find(TABLE_END).expect("doc has the end marker");
        let in_doc = doc[begin + TABLE_BEGIN.len()..end].trim();
        assert_eq!(
            in_doc,
            contract_table().trim(),
            "docs/tenant-contract.md's table drifted from CONTRACT in tenant.rs; \
             paste `boss tenant contract` output between the markers"
        );
    }

    /// The publish rule is one fact in two places too (design
    /// e187198f): the constant `boss tenant contract` prints and the
    /// section the doc carries between its markers.
    #[test]
    fn the_contract_doc_carries_the_publish_rule_the_verb_prints() {
        let doc =
            std::fs::read_to_string(boss_testing::repo_root().join("docs/tenant-contract.md"))
                .expect("docs/tenant-contract.md exists");
        let begin = doc
            .find(TRUTH_BEGIN)
            .expect("doc has the contract-truth begin marker");
        let end = doc.find(TRUTH_END).expect("doc has the end marker");
        let in_doc = doc[begin + TRUTH_BEGIN.len()..end].trim();
        assert_eq!(
            in_doc,
            INSTANCE_IS_THE_TRUTH.trim(),
            "docs/tenant-contract.md's publish rule drifted from INSTANCE_IS_THE_TRUTH in \
             tenant.rs; paste `boss tenant contract` output between the markers"
        );
        assert!(
            !doc.contains("## The tenant's declaration wins on declared fields"),
            "the section this rule replaced is still in the doc"
        );
        assert!(
            INSTANCE_IS_THE_TRUTH.contains("--take")
                && INSTANCE_IS_THE_TRUTH.contains("insert-if-absent by default")
        );
    }

    /// The publish rule's `workflows` sentence names the facets a
    /// differing kind is found on, and it is the third copy of that
    /// list (backlog e5dc276d): until 2026-09-28 it said "label,
    /// description, category, step count, titles, required fields,
    /// title templates" while the drift lint had also compared the
    /// agent block for nine days and every other key for one. The doc
    /// follows this constant by the test above; this holds the
    /// constant to `boss_jobs::bootstrap`'s lists, which
    /// `boss-testing/tests/the_drift_facets_are_one_list.rs` holds to
    /// the lint's.
    #[test]
    fn the_publish_rule_names_every_facet_a_workflow_is_compared_on() {
        let text = INSTANCE_IS_THE_TRUTH
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let start = text
            .find("differs on a facet the drift lint compares")
            .expect("the publish rule says what a workflow is compared on");
        let rest = &text[start..];
        let sentence = &rest[..rest.find("is published").expect("…and what then happens")];
        let missing: Vec<&str> = boss_jobs::bootstrap::COMPARED_FIELDS
            .iter()
            .chain(&boss_jobs::bootstrap::NAMED_STEP_FACETS)
            .filter(|f| !sentence.contains(&format!("`{f}`")))
            .copied()
            .collect();
        assert!(
            missing.is_empty(),
            "INSTANCE_IS_THE_TRUTH's workflows sentence does not name {missing:?}, which \
             boss_jobs::bootstrap compares: {sentence}"
        );
        assert!(
            sentence.contains("every other workflow key") && sentence.contains("every other key"),
            "the sentence must say the unnamed keys are compared too: {sentence}"
        );
    }

    #[test]
    fn every_contract_path_is_under_seeds_or_the_manifest() {
        for e in CONTRACT {
            assert!(!e.paths.is_empty());
            for p in e.paths {
                assert!(
                    p.starts_with("seeds/") || *p == "tenant.toml",
                    "{p}: the contract is tenant.toml + seeds/"
                );
            }
        }
        assert!(CONTRACT.iter().any(|e| e.paths[0] == "tenant.toml"));
        assert!(
            CONTRACT
                .iter()
                .any(|e| e.paths[0] == "seeds/workflows.toml")
        );
    }
}
