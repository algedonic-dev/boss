//! The station registry answers the same on both `StationRegistry`
//! adapters — reliability mechanism C of design 3036296f, "adapters
//! agree" (`boss_testing::adapters_agree!`), on the eighth port it
//! reaches (backlog be459ab9; after the jobs store's list filters, the
//! agent-run log, the Workflow registry, the Class registry, the policy
//! store, and the credentials and agents registries).
//!
//! WHY THIS PORT NEXT. It is routing: a station is the queue a packet
//! waits in, and its row decides who may claim from it. Every door test
//! of `/api/stations` and the station flow asks `InMemoryStations`;
//! production is answered by `PgStations`. `stations::tests` states the
//! contract of the one and `stations_pg.rs` of the other, each in its
//! own words; this file is the one statement both are held to — every
//! method of the port, and every write judged by the fact it leaves.
//!
//! The first run found two disagreements, both in the Postgres adapter
//! against the port's own words, each fixed in this car (production
//! changes to `PgStations`):
//! - ORDER. `list_active` promises "name-ordered". Postgres sorted by
//!   the database's locale, which ignores `-` at first level, so
//!   `suite-ab` listed before `suite-a-z` there and after it in memory.
//!   It now sorts `COLLATE "C"` — byte order, the order the double
//!   holds and the only one both can; the Workflow and credentials
//!   registries' suites found and fixed the same defect the same way.
//!   Case `list_active_is_every_live_name_in_byte_order`.
//! - A WINDOW THE COLUMN CANNOT HOLD. `terminal_window_days` is a `u32`
//!   on the row and an INT column. Postgres clamped a window past
//!   `i32::MAX` to `i32::MAX` on the way in, while the write answered —
//!   and its `draft_saved` / `published` fact recorded — the window it
//!   was handed, and the double stored it as handed: three answers to
//!   one question, where the port promises the fact's payload IS the
//!   stored row. Both adapters now refuse it as `Invalid` before writing
//!   anything (`stations::window_column`, one check for both). Case
//!   `a_window_the_column_cannot_hold_is_refused_whole`.
//!
//! THE SHAPE, the other suites': each case states its answer — as
//! `(version, status)` pairs, names, or whole rows — and each adapter is
//! held to that stated answer, not merely to the other one. Every write
//! is also judged by the FACTS it leaves: the `jobs.station.*` events the
//! in-memory adapter collects and Postgres stages on `event_outbox` in
//! the row's own transaction, because the port promises the event
//! "atomically with the row", payload = the row written. Instants are
//! whole seconds, so Postgres's microseconds and the double's
//! nanoseconds compare equal.
//!
//! Rows the world starts with: the migrations seed the SDLC stations
//! (`loading-dock`, `design-review`, the watchlist, …) straight into
//! every Postgres database, and the in-memory adapter starts empty, so
//! every name this file writes starts `suite-`, and an unfiltered read
//! (`list_active`, the outbox) is judged over those names only.

use boss_core::actor::ActorId;
use boss_core::job::{JobStatus, StepStatus};
use boss_jobs::events::{STATION_DRAFT_SAVED, STATION_PUBLISHED, STATION_RETIRED};
use boss_jobs::registry::WorkflowStatus;
use boss_jobs::station_queue::{DisciplineKey, StationPredicate, StepMatch};
use boss_jobs::stations::{
    FlowMark, StationFlowMarks, StationHostBudget, StationMode, StationTrustBoundary, StillBound,
};
use boss_jobs::{
    InMemoryStations, PgStations, StationCapability, StationError, StationKind, StationLens,
    StationRegistry, StationSpec,
};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;

/// The registry under test and the facts its writes left, read the way
/// each adapter keeps them.
trait World {
    type R: StationRegistry;
    fn repo(&self) -> &Self::R;
    /// Every `jobs.station.*` fact about a `suite-` station recorded so
    /// far, in the order recorded: `(kind, payload)`.
    async fn facts(&self) -> Vec<(String, Value)>;
}

fn is_suite_fact(kind: &str, payload: &Value) -> bool {
    kind.starts_with("jobs.station.")
        && payload["name"]
            .as_str()
            .is_some_and(|n| n.starts_with("suite-"))
}

struct InMemory(InMemoryStations);

impl World for InMemory {
    type R = InMemoryStations;
    fn repo(&self) -> &InMemoryStations {
        &self.0
    }
    async fn facts(&self) -> Vec<(String, Value)> {
        self.0
            .recorded_events()
            .into_iter()
            .filter(|e| is_suite_fact(&e.kind, &e.payload))
            .map(|e| (e.kind, e.payload))
            .collect()
    }
}

struct Postgres {
    repo: PgStations,
    pool: sqlx::PgPool,
}

impl World for Postgres {
    type R = PgStations;
    fn repo(&self) -> &PgStations {
        &self.repo
    }
    async fn facts(&self) -> Vec<(String, Value)> {
        let rows: Vec<(String, Value)> = sqlx::query_as(
            "SELECT kind, payload FROM event_outbox WHERE kind LIKE 'jobs.station.%' ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await
        .expect("read the outbox");
        rows.into_iter()
            .filter(|(k, p)| is_suite_fact(k, p))
            .collect()
    }
}

boss_testing::adapters_agree! {
    adapters {
        in_memory => {
            let pools = boss_jobs::pools::InMemoryPools::default();
            (InMemory(InMemoryStations::new().with_pools(&pools)), ())
        },
        postgres => {
            let db = boss_testing::TestDb::new().await;
            let world = Postgres { repo: PgStations::new(db.pool.clone()), pool: db.pool.clone() };
            (world, db)
        },
    }
    cases {
        a_fresh_registry_holds_no_suite_station,
        a_draft_lands_whole_at_the_next_version_and_is_not_live,
        publish_promotes_the_newest_draft_and_retires_the_active,
        exact_publication_requires_the_latest_draft_and_its_author,
        exact_publication_preserves_the_protected_station_fields,
        a_publish_with_no_draft_refuses_and_records_nothing,
        an_unviable_draft_refuses_publish_and_flips_nothing,
        a_judged_publish_is_shown_both_trees_and_a_refusal_flips_nothing,
        a_judged_retirement_is_shown_both_trees_and_a_refusal_flips_nothing,
        a_new_name_does_not_bring_back_a_retired_stations_id,
        an_edge_to_no_active_station_refuses_publish_and_flips_nothing,
        a_feed_into_no_limit_refuses_publish_and_both_fields_read_back_as_written,
        retire_is_idempotent_and_keeps_history_readable,
        list_active_is_every_live_name_in_byte_order,
        a_declared_version_lands_as_declared_and_is_never_overwritten,
        a_declared_version_at_or_below_the_newest_is_refused,
        a_window_the_column_cannot_hold_is_refused_whole,
        a_new_version_that_changes_or_drops_its_id_is_refused,
        a_station_takes_a_new_name_in_one_write_and_keeps_its_id,
    }
}

// ----- fixtures ------------------------------------------------------------

/// A whole-second instant, `secs` after a fixed origin.
fn at(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_790_000_000 + secs, 0)
        .single()
        .expect("a representable instant")
}

fn author() -> ActorId {
    ActorId::Human("emp-cto".into())
}

/// A minimal VIABLE station: a batch queue over one Workflow kind.
fn viable(name: &str) -> StationSpec {
    StationSpec::draft(
        name,
        format!("The {name} queue"),
        StationKind::Group,
        StationPredicate {
            kind: Some("ship-a-change".into()),
            ..Default::default()
        },
        at(0),
    )
}

/// A viable station with EVERY optional field set, so a column the Pg
/// adapter drops or a JSON shape it bends shows up as a whole-row
/// difference.
fn whole(name: &str) -> StationSpec {
    let mut s = StationSpec::draft(
        name,
        format!("The {name} queue, every field declared"),
        StationKind::Group,
        StationPredicate {
            kind: Some("backlog-item".into()),
            status: Some(JobStatus::Closed),
            tags_any: vec!["suite".into(), "reliability".into()],
            metadata_present: vec!["area".into()],
            metadata_absent: vec!["train".into()],
            metadata_equals: [("software_tier".to_string(), "core".to_string())].into(),
            step: Some(StepMatch {
                slug: Some("build".into()),
                status_in: vec![StepStatus::Ready, StepStatus::Active],
                ..Default::default()
            }),
        },
        at(0),
    );
    s.discipline = vec![DisciplineKey::Due, DisciplineKey::Age];
    // A terminal status is viable only with a retention window.
    s.terminal_window_days = Some(14);
    s.capability = Some(StationCapability {
        roles: vec!["platform-admin".into(), "engineering-agent".into()],
        models: vec!["opus-5[1m]".into()],
    });
    s.rollup_parent = Some("suite-department".into());
    s.id = Some("00000000-0000-4000-8000-00000000fee1".into());
    s.mode = Some(boss_jobs::stations::StationMode::Standing);
    s.feed_limit = Some(6);
    s.feeds = vec!["suite-gates".into(), "suite-deploy".into()];
    s.flow = Some(crossing_marks());
    s.still_bound = Some(boss_jobs::stations::StillBound {
        waiting_hours: Some(72),
        held_hours: None,
        quiet_hours: Some(12),
    });
    s.empty_recheck_minutes = Some(7);
    s.lens = Some(StationLens {
        eyebrow: Some("Suite · Stations".into()),
        title: "Every field".into(),
        subtitle: Some("held to one answer".into()),
        panels: vec!["throughput".into(), "ageing".into()],
        with_steps: true,
    });
    s
}

/// The dock's shape of crossing marks, every key declared on one of them.
fn crossing_marks() -> boss_jobs::stations::StationFlowMarks {
    serde_json::from_value(serde_json::json!({
        "arrived": {"kind": "suite-car", "step": "gate"},
        "departed": {"kind": "suite-train", "step": "collect", "each": "boarded_jobs",
                     "closed_outcome_in": ["arrived"]},
    }))
    .expect("marks read")
}

/// An UNVIABLE station: a key demanded present and absent at once, so
/// no packet can ever match it.
fn unviable(name: &str) -> StationSpec {
    let mut s = viable(name);
    s.predicate.metadata_present = vec!["branch".into()];
    s.predicate.metadata_absent = vec!["branch".into()];
    s
}

/// `spec` as a row of the registry: at `version`, in `status`, stamped
/// `created_at`.
fn row(spec: &StationSpec, version: i32, status: WorkflowStatus, created: i64) -> StationSpec {
    StationSpec {
        version,
        status,
        created_at: at(created),
        ..spec.clone()
    }
}

async fn draft<W: World>(w: &W, spec: StationSpec, secs: i64) -> StationSpec {
    w.repo()
        .create_draft(spec, &author(), at(secs))
        .await
        .expect("a draft lands")
}

async fn publish<W: World>(w: &W, name: &str) -> StationSpec {
    w.repo()
        .publish(name, &author(), at(9_000))
        .await
        .expect("a viable draft publishes")
}

/// `(version, status)` for every row of `name`, oldest first.
async fn history<W: World>(w: &W, name: &str) -> Vec<(i32, WorkflowStatus)> {
    w.repo()
        .list_versions(name)
        .await
        .expect("list_versions answers")
        .into_iter()
        .map(|s| (s.version, s.status))
        .collect()
}

/// `(kind, name, version)` for each fact.
async fn fact_rows<W: World>(w: &W) -> Vec<(String, String, i64)> {
    w.facts()
        .await
        .into_iter()
        .map(|(kind, p)| {
            let name = p["name"].as_str().unwrap_or("").to_string();
            let version = p["version"].as_i64().unwrap_or(-1);
            (kind, name, version)
        })
        .collect()
}

fn facts(v: &[(&str, &str, i64)]) -> Vec<(String, String, i64)> {
    v.iter()
        .map(|(k, n, ver)| (k.to_string(), n.to_string(), *ver))
        .collect()
}

/// The spec a fact's payload describes, and the actor it carries.
fn fact_spec(payload: &Value) -> (StationSpec, String) {
    let mut p = payload.clone();
    let actor = p
        .as_object_mut()
        .and_then(|m| m.remove("_actor"))
        .and_then(|a| a.as_str().map(String::from))
        .unwrap_or_default();
    let spec = serde_json::from_value(p).expect("a station fact's payload is a station row");
    (spec, actor)
}

fn is_not_found(r: &Result<StationSpec, StationError>) -> bool {
    matches!(r, Err(StationError::NotFound(_)))
}

// ----- cases -----------------------------------------------------------------

/// Nothing written: no suite station answers any read, none is listed,
/// and no fact names one. A miss is `NotFound` naming the station, never
/// a storage error.
async fn a_fresh_registry_holds_no_suite_station<W: World>(w: &W, adapter: &str) {
    let got = w.repo().get_active("suite-nothing").await;
    assert!(is_not_found(&got), "{adapter}: {got:?}");
    let got = w.repo().get_version("suite-nothing", 1).await;
    assert!(is_not_found(&got), "{adapter}: {got:?}");
    assert!(history(w, "suite-nothing").await.is_empty(), "{adapter}");
    let listed = w.repo().list_active().await.expect("list_active answers");
    assert!(
        !listed.iter().any(|s| s.name.starts_with("suite-")),
        "{adapter}: {listed:?}"
    );
    assert!(w.facts().await.is_empty(), "{adapter}");
}

/// A draft lands at max(version)+1 — whatever version and status the
/// caller put on it — stamped with the `now` it was handed, and reads
/// back WHOLE through `get_version` and `list_versions`. It is not live:
/// `get_active` misses and `list_active` omits it. It records one
/// `draft_saved` whose payload is the row stored, signed by the author.
async fn a_draft_lands_whole_at_the_next_version_and_is_not_live<W: World>(w: &W, adapter: &str) {
    let mut asked = whole("suite-whole");
    asked.version = 7;
    asked.status = WorkflowStatus::Active;
    let stored = draft(w, asked, 60).await;
    let want = row(&whole("suite-whole"), 1, WorkflowStatus::Draft, 60);
    assert_eq!(
        stored, want,
        "{adapter}: the write answers the row it stored"
    );
    assert_eq!(
        w.repo()
            .get_version("suite-whole", 1)
            .await
            .expect("get_version answers"),
        want,
        "{adapter}: every field reads back as written"
    );
    assert_eq!(
        w.repo()
            .list_versions("suite-whole")
            .await
            .expect("list_versions"),
        vec![want.clone()],
        "{adapter}"
    );

    let second = draft(w, whole("suite-whole"), 120).await;
    assert_eq!(
        (second.version, second.status),
        (2, WorkflowStatus::Draft),
        "{adapter}"
    );
    let got = w.repo().get_active("suite-whole").await;
    assert!(
        is_not_found(&got),
        "{adapter}: a draft is not live: {got:?}"
    );
    let listed = w.repo().list_active().await.expect("list_active");
    assert!(
        !listed.iter().any(|s| s.name == "suite-whole"),
        "{adapter}: {listed:?}"
    );

    let recorded = w.facts().await;
    assert_eq!(
        fact_rows(w).await,
        facts(&[
            (STATION_DRAFT_SAVED, "suite-whole", 1),
            (STATION_DRAFT_SAVED, "suite-whole", 2),
        ]),
        "{adapter}"
    );
    let (spec, actor) = fact_spec(&recorded[0].1);
    assert_eq!(spec, want, "{adapter}: the fact is the row stored");
    assert_eq!(actor, "emp-cto", "{adapter}: signed by the author");
}

/// Publish promotes the NEWEST draft and retires whatever was active;
/// an older draft is left a draft. The promoted row keeps the instant
/// its draft was saved — a publish moves status, not history. Each
/// publish records one `published` whose payload is the promoted row.
async fn publish_promotes_the_newest_draft_and_retires_the_active<W: World>(w: &W, adapter: &str) {
    draft(w, viable("suite-flow"), 60).await;
    let first = publish(w, "suite-flow").await;
    assert_eq!(
        first,
        row(&viable("suite-flow"), 1, WorkflowStatus::Active, 60),
        "{adapter}"
    );
    draft(w, viable("suite-flow"), 120).await;
    let mut newest = viable("suite-flow");
    newest.title = "The newest draft".into();
    draft(w, newest.clone(), 180).await;

    let promoted = publish(w, "suite-flow").await;
    let want = row(&newest, 3, WorkflowStatus::Active, 180);
    assert_eq!(promoted, want, "{adapter}: the newest draft, as saved");
    assert_eq!(
        w.repo().get_active("suite-flow").await.expect("get_active"),
        want,
        "{adapter}"
    );
    assert_eq!(
        history(w, "suite-flow").await,
        vec![
            (1, WorkflowStatus::Retired),
            (2, WorkflowStatus::Draft),
            (3, WorkflowStatus::Active),
        ],
        "{adapter}"
    );

    let recorded = w.facts().await;
    assert_eq!(
        fact_rows(w).await,
        facts(&[
            (STATION_DRAFT_SAVED, "suite-flow", 1),
            (STATION_PUBLISHED, "suite-flow", 1),
            (STATION_DRAFT_SAVED, "suite-flow", 2),
            (STATION_DRAFT_SAVED, "suite-flow", 3),
            (STATION_PUBLISHED, "suite-flow", 3),
        ]),
        "{adapter}: the retirement a publish causes is inside its published fact"
    );
    let (spec, actor) = fact_spec(&recorded[4].1);
    assert_eq!(spec, want, "{adapter}: the fact is the promoted row");
    assert_eq!(actor, "emp-cto", "{adapter}: signed by the author");
}

async fn exact_publication_requires_the_latest_draft_and_its_author<W: World>(
    w: &W,
    adapter: &str,
) {
    let name = "suite-authored";
    let other = ActorId::human("emp-other");
    // A first version is its author's as much as any later one.
    let theirs = w
        .repo()
        .create_draft(viable(name), &other, at(30))
        .await
        .expect("save the other author's first draft");
    let foreign = w
        .repo()
        .publish_draft(name, theirs.version, &author(), at(45))
        .await;
    assert!(
        matches!(foreign, Err(StationError::Conflict(_))),
        "{adapter}: {foreign:?}"
    );
    assert!(w.repo().get_active(name).await.is_err(), "{adapter}");
    draft(w, viable(name), 60).await;
    let active = publish(w, name).await;
    let first = draft(w, viable(name), 120).await;
    let second = w
        .repo()
        .create_draft(viable(name), &other, at(180))
        .await
        .expect("save the other author's draft");
    let facts = w.facts().await;

    let stale = w
        .repo()
        .publish_draft(name, first.version, &author(), at(240))
        .await;
    assert!(
        matches!(stale, Err(StationError::Conflict(_))),
        "{adapter}: {stale:?}"
    );
    let foreign = w
        .repo()
        .publish_draft(name, second.version, &author(), at(240))
        .await;
    assert!(
        matches!(foreign, Err(StationError::Conflict(_))),
        "{adapter}: {foreign:?}"
    );
    assert_eq!(
        w.repo().get_active(name).await.unwrap(),
        active,
        "{adapter}"
    );
    assert_eq!(w.facts().await, facts, "{adapter}: refusals wrote no fact");

    let promoted = w
        .repo()
        .publish_draft(name, second.version, &other, at(300))
        .await
        .expect("the author can promote their latest draft");
    assert_eq!(promoted.version, second.version, "{adapter}");
    assert_eq!(promoted.status, WorkflowStatus::Active, "{adapter}");
    let recorded = w.facts().await;
    assert_eq!(recorded.len(), facts.len() + 1, "{adapter}");
    assert_eq!(recorded.last().unwrap().0, STATION_PUBLISHED, "{adapter}");
    assert_eq!(
        fact_spec(&recorded.last().unwrap().1),
        (promoted, "emp-other".into()),
        "{adapter}"
    );
}

/// A row declaring every protected field an active row may hold, so a
/// case can remove or change each one alone. `admits_with` and
/// `terminal_window_days` are left to the row that declares neither: the
/// one needs a published protocol, the other a closed predicate.
fn declares_every_protected_field(name: &str, id: &str) -> StationSpec {
    let mut spec = viable(name);
    let pool = "host:suite-node";
    spec.kind = StationKind::Equipment;
    spec.automaton = Some("automation:suite-works".into());
    spec.bays = Some(2);
    spec.capacity = Some(2);
    spec.id = Some(id.into());
    spec.parent = Some("suite-parent-id".into());
    spec.mode = Some(StationMode::Standing);
    spec.trust_boundary = Some(StationTrustBoundary::Policy);
    spec.allocation.insert(pool.into(), 4.into());
    spec.host_budgets.insert(pool.into(), budget(512));
    spec.borrow_limit.insert(pool.into(), 3.into());
    spec.feeds = vec!["suite-feeder".into()];
    spec.flow = Some(marks("review"));
    spec.still_bound = Some(still(4));
    spec.empty_recheck_minutes = Some(5);
    spec.gate_move_after_minutes = Some(20);
    spec
}

fn budget(memory: u32) -> StationHostBudget {
    let mib = |n| std::num::NonZeroU32::new(n).expect("a positive budget");
    StationHostBudget {
        memory_mib: mib(memory),
        ephemeral_storage_mib: mib(1024),
    }
}

fn marks(arrived: &str) -> StationFlowMarks {
    let mark = |step: &str| FlowMark {
        kind: "ship-a-change".into(),
        step: step.into(),
        each: None,
        closed_outcome_in: Vec::new(),
    };
    StationFlowMarks {
        arrived: mark(arrived),
        departed: mark("merged"),
    }
}

fn still(waiting: u32) -> StillBound {
    StillBound {
        waiting_hours: Some(waiting),
        held_hours: None,
        quiet_hours: None,
    }
}

/// A publication over a live row holds every field that carries
/// authority or capacity at that row's value, whether the draft adds it,
/// changes it or drops it (2e49ef93; review 3b655861, F1 and F2). The
/// refusal names the field, flips nothing and records nothing. The queue
/// order, the feed limit and what a page draws still publish.
async fn exact_publication_preserves_the_protected_station_fields<W: World>(w: &W, adapter: &str) {
    type Change = fn(&mut StationSpec);
    let pool = "host:suite-node";
    let bare_name = "suite-protected";
    let mut bare = viable(bare_name);
    bare.id = Some("00000000-0000-4000-8000-00000000fee2".into());
    bare.mode = Some(StationMode::Standing);
    bare.feed_limit = Some(6);

    draft(w, bare.clone(), 30).await;
    let bare_live = publish(w, bare_name).await;

    let full_name = "suite-protected-full";
    let mut full =
        declares_every_protected_field(full_name, "00000000-0000-4000-8000-00000000fee3");
    full.version = 1;
    let full_live = w
        .repo()
        .publish_declared(full.clone(), &author(), at(60))
        .await
        .expect("a declared row lands");

    // Each adds one field to a row that holds none of them.
    let added: [(&[&str], Change); 17] = [
        (&["parent"], |s| s.parent = Some("suite-parent-id".into())),
        (&["kind"], |s| s.kind = StationKind::Constraint),
        (&["kind", "automaton", "bays"], |s| {
            s.kind = StationKind::Equipment;
            s.automaton = Some("automation:suite-works".into());
            s.bays = Some(2);
        }),
        (&["predicate"], |s| {
            s.predicate.kind = Some("backlog-item".into());
        }),
        (&["capability"], |s| {
            s.capability = Some(StationCapability {
                roles: vec!["platform-admin".into()],
                models: Vec::new(),
            });
        }),
        (&["admits_with"], |s| {
            s.admits_with = Some("suite-protocol".into());
        }),
        (&["trust_boundary"], |s| {
            s.trust_boundary = Some(StationTrustBoundary::Policy);
        }),
        (&["capacity"], |s| s.capacity = Some(2)),
        (&["allocation"], |s| {
            s.allocation.insert("suite-seats".into(), 1.into());
        }),
        (&["host_budgets"], |s| {
            s.host_budgets.insert("host:suite-node".into(), budget(512));
        }),
        (&["borrow_limit"], |s| {
            s.borrow_limit.insert("suite-seats".into(), 9.into());
        }),
        (&["feeds"], |s| s.feeds = vec!["suite-feeder".into()]),
        (&["terminal_window_days"], |s| {
            s.terminal_window_days = Some(7);
        }),
        (&["empty_recheck_minutes"], |s| {
            s.empty_recheck_minutes = Some(5);
        }),
        (&["flow"], |s| s.flow = Some(marks("review"))),
        (&["still_bound"], |s| s.still_bound = Some(still(4))),
        // Named together: a draft is told of every field it moved.
        (&["trust_boundary", "borrow_limit"], |s| {
            s.trust_boundary = Some(StationTrustBoundary::Money);
            s.borrow_limit.insert("suite-seats".into(), 9.into());
        }),
    ];
    // Each changes or drops one field of a row that holds them all.
    let moved: [(&[&str], Change); 22] = [
        (&["id"], |s| {
            s.id = Some("00000000-0000-4000-8000-00000000fee4".into());
        }),
        (&["id"], |s| s.id = None),
        (&["parent"], |s| s.parent = None),
        (&["mode"], |s| s.mode = None),
        (&["automaton"], |s| {
            s.automaton = Some("automation:suite-other".into());
        }),
        (&["trust_boundary"], |s| s.trust_boundary = None),
        (&["trust_boundary"], |s| {
            s.trust_boundary = Some(StationTrustBoundary::Money);
        }),
        (&["bays"], |s| s.bays = Some(3)),
        (&["capacity"], |s| s.capacity = None),
        (&["allocation"], |s| s.allocation.clear()),
        (&["host_budgets"], |s| s.host_budgets.clear()),
        (&["host_budgets"], |s| {
            s.host_budgets
                .insert("host:suite-node".into(), budget(4096));
        }),
        (&["borrow_limit"], |s| s.borrow_limit.clear()),
        (&["borrow_limit"], |s| {
            s.borrow_limit.insert("host:suite-node".into(), 9.into());
        }),
        (&["feeds"], |s| s.feeds.clear()),
        (&["empty_recheck_minutes"], |s| {
            s.empty_recheck_minutes = None;
        }),
        (&["flow"], |s| s.flow = None),
        (&["flow"], |s| s.flow = Some(marks("gate"))),
        (&["still_bound"], |s| s.still_bound = None),
        (&["still_bound"], |s| s.still_bound = Some(still(400))),
        (&["gate_move_after_minutes"], |s| {
            s.gate_move_after_minutes = None;
        }),
        (&["gate_move_after_minutes"], |s| {
            s.gate_move_after_minutes = Some(1);
        }),
    ];
    let cases = added
        .iter()
        .map(|case| (&bare, &bare_live, case))
        .chain(moved.iter().map(|case| (&full, &full_live, case)));
    for (base, incumbent, (fields, change)) in cases {
        let name = base.name.as_str();
        let mut changed = base.clone();
        change(&mut changed);
        let saved = draft(w, changed, 120).await;
        let before = w.facts().await;
        let got = w
            .repo()
            .publish_draft(name, saved.version, &author(), at(180))
            .await;
        assert!(
            matches!(&got, Err(StationError::Unviable(issues))
                if issues.iter().map(|issue| issue.field.as_str()).eq(fields.iter().copied())
                    && issues.iter().all(|issue| issue.reason.contains("exact publication"))),
            "{adapter}: {name}: {fields:?}: {got:?}"
        );
        assert_eq!(
            &w.repo().get_active(name).await.unwrap(),
            incumbent,
            "{adapter}: {name}: {fields:?}"
        );
        assert_eq!(
            w.repo()
                .get_version(name, saved.version)
                .await
                .unwrap()
                .status,
            WorkflowStatus::Draft,
            "{adapter}: the refused draft stays editable"
        );
        assert_eq!(w.facts().await, before, "{adapter}: refusal wrote no fact");
    }

    // What the route is for: the feed limit, the queue order and the
    // drawing move, over a row whose mark and capacity travel unchanged.
    // A station's first version declares them: there is nothing live to
    // hold them to, and there never was, a draft beside it included.
    let marked_name = "suite-marked";
    let mut marked = StationSpec {
        name: marked_name.into(),
        id: Some("00000000-0000-4000-8000-00000000fee5".into()),
        ..bare.clone()
    };
    marked.trust_boundary = Some(StationTrustBoundary::Policy);
    marked.capacity = Some(2);
    marked.allocation.insert(pool.into(), 4.into());
    marked.host_budgets.insert(pool.into(), budget(512));
    marked.borrow_limit.insert(pool.into(), 3.into());
    draft(w, viable(marked_name), 230).await;
    let first = draft(w, marked.clone(), 240).await;
    assert_eq!(
        publish(w, marked_name).await,
        row(&marked, first.version, WorkflowStatus::Active, 240),
        "{adapter}: a first version declares what it holds"
    );
    let mut edited = marked.clone();
    edited.feed_limit = Some(8);
    edited.discipline = vec![DisciplineKey::Age, DisciplineKey::Priority];
    edited.title = "The renamed queue".into();
    edited.rollup_parent = Some("engineering".into());
    edited.line = Some("it".into());
    let saved = draft(w, edited.clone(), 300).await;
    let published = w
        .repo()
        .publish_draft(marked_name, saved.version, &author(), at(360))
        .await
        .expect("the author can update the feed limit and discipline");
    assert_eq!(
        published,
        row(&edited, saved.version, WorkflowStatus::Active, 300),
        "{adapter}: the edits land and the protected fields travel"
    );
    edited.feed_limit = None;
    let saved = draft(w, edited, 420).await;
    let published = w
        .repo()
        .publish_draft(marked_name, saved.version, &author(), at(480))
        .await
        .expect("the author can lift the feed limit");
    assert_eq!(published.feed_limit, None, "{adapter}");

    // Retiring the station first is not a way round its mark.
    w.repo()
        .retire(marked_name, &author(), at(540))
        .await
        .expect("retire the marked station");
    marked.trust_boundary = None;
    let saved = draft(w, marked, 600).await;
    let before = w.facts().await;
    let got = w
        .repo()
        .publish_draft(marked_name, saved.version, &author(), at(660))
        .await;
    assert!(
        matches!(&got, Err(StationError::Conflict(why)) if why.contains("no active version")),
        "{adapter}: dropping the mark across a retirement: {got:?}"
    );
    assert!(w.repo().get_active(marked_name).await.is_err(), "{adapter}");
    assert_eq!(w.facts().await, before, "{adapter}: refusal wrote no fact");
}

/// Publish with nothing to promote — a name never written, or one whose
/// only row is already live — is `NotFound`, flips nothing and records
/// nothing.
async fn a_publish_with_no_draft_refuses_and_records_nothing<W: World>(w: &W, adapter: &str) {
    let got = w.repo().publish("suite-ghost", &author(), at(60)).await;
    assert!(is_not_found(&got), "{adapter}: {got:?}");

    draft(w, viable("suite-live"), 60).await;
    publish(w, "suite-live").await;
    let before = fact_rows(w).await;
    let got = w.repo().publish("suite-live", &author(), at(120)).await;
    assert!(is_not_found(&got), "{adapter}: {got:?}");
    assert_eq!(
        history(w, "suite-live").await,
        vec![(1, WorkflowStatus::Active)],
        "{adapter}"
    );
    assert_eq!(fact_rows(w).await, before, "{adapter}: no fact");
}

/// A draft the viability lint refuses cannot publish: `Unviable` with
/// its problems, the live row stays live, the draft stays a draft, and
/// no `published` fact is recorded.
async fn an_unviable_draft_refuses_publish_and_flips_nothing<W: World>(w: &W, adapter: &str) {
    draft(w, viable("suite-guarded"), 60).await;
    publish(w, "suite-guarded").await;
    draft(w, unviable("suite-guarded"), 120).await;
    let before = fact_rows(w).await;

    let got = w.repo().publish("suite-guarded", &author(), at(180)).await;
    match got {
        Err(StationError::Unviable(problems)) => {
            assert!(!problems.is_empty(), "{adapter}: the refusal names why")
        }
        other => panic!("{adapter}: an unviable draft must be refused: {other:?}"),
    }
    assert_eq!(
        history(w, "suite-guarded").await,
        vec![(1, WorkflowStatus::Active), (2, WorkflowStatus::Draft)],
        "{adapter}"
    );
    assert_eq!(fact_rows(w).await, before, "{adapter}: no fact");
}

/// A judged publish shows its judge the active rows as they stand and as
/// the promotion would leave them (backlog 2e49ef93), each in the order
/// `list_active` reads. A refusal is a `Conflict` naming the row and why,
/// and flips nothing.
async fn a_judged_publish_is_shown_both_trees_and_a_refusal_flips_nothing<W: World>(
    w: &W,
    adapter: &str,
) {
    draft(w, viable("suite-beside"), 30).await;
    publish(w, "suite-beside").await;
    draft(w, viable("suite-judged"), 60).await;
    publish(w, "suite-judged").await;
    let standing = w.repo().list_active().await.expect("list_active");
    let mut next = viable("suite-judged");
    next.title = "What the promotion leaves".into();
    let saved = draft(w, next, 120).await;
    let left: Vec<StationSpec> = standing
        .iter()
        .map(|live| {
            if live.name == saved.name {
                StationSpec {
                    status: WorkflowStatus::Active,
                    ..saved.clone()
                }
            } else {
                live.clone()
            }
        })
        .collect();
    let facts_before = fact_rows(w).await;

    let refused = w
        .repo()
        .publish_draft_judged(
            "suite-judged",
            saved.version,
            &author(),
            at(180),
            &|before, after, _| {
                assert_eq!(before, standing, "{adapter}: the tree as it stands");
                assert_eq!(after, left, "{adapter}: the tree it would leave");
                Err("a pool overdrawn".into())
            },
        )
        .await;
    match refused {
        Err(StationError::Conflict(why)) => assert!(
            why.contains("suite-judged@v2") && why.contains("a pool overdrawn"),
            "{adapter}: {why}"
        ),
        other => panic!("{adapter}: a judged refusal is a conflict: {other:?}"),
    }
    assert_eq!(
        w.repo().list_active().await.expect("list_active"),
        standing,
        "{adapter}"
    );
    assert_eq!(fact_rows(w).await, facts_before, "{adapter}: no fact");

    w.repo()
        .publish_draft_judged(
            "suite-judged",
            saved.version,
            &author(),
            at(240),
            &|_, _, _| Ok(()),
        )
        .await
        .expect("a judge that agrees lets it land");
    assert_eq!(
        w.repo().list_active().await.expect("list_active"),
        left,
        "{adapter}: the tree the judge was shown is the tree it left"
    );
}

/// A judged retirement shows its judge the tree as it stands and the tree
/// without the station (backlog 2e49ef93). A refusal is a `Conflict` and
/// flips nothing; a name with no active row asks the judge nothing.
async fn a_judged_retirement_is_shown_both_trees_and_a_refusal_flips_nothing<W: World>(
    w: &W,
    adapter: &str,
) {
    for name in ["suite-leaving", "suite-staying"] {
        draft(w, viable(name), 60).await;
        publish(w, name).await;
    }
    let standing = w.repo().list_active().await.expect("list_active");
    let left: Vec<StationSpec> = standing
        .iter()
        .filter(|live| live.name != "suite-leaving")
        .cloned()
        .collect();
    let facts_before = fact_rows(w).await;
    let refused = w
        .repo()
        .retire_judged("suite-leaving", &author(), at(180), &|before, after, _| {
            assert_eq!(before, standing, "{adapter}: the tree as it stands");
            assert_eq!(after, left, "{adapter}: the tree it would leave");
            Err("a child with no parent".into())
        })
        .await;
    match refused {
        Err(StationError::Conflict(why)) => assert!(
            why.contains("cannot retire station suite-leaving")
                && why.contains("a child with no parent"),
            "{adapter}: {why}"
        ),
        other => panic!("{adapter}: a judged refusal is a conflict: {other:?}"),
    }
    assert_eq!(
        w.repo().list_active().await.expect("list_active"),
        standing,
        "{adapter}"
    );
    assert_eq!(fact_rows(w).await, facts_before, "{adapter}: no fact");

    w.repo()
        .retire_judged("suite-leaving", &author(), at(240), &|_, _, _| Ok(()))
        .await
        .expect("a judge that agrees lets it leave");
    assert_eq!(
        w.repo().list_active().await.expect("list_active"),
        left,
        "{adapter}: the tree the judge was shown is the tree it left"
    );
    w.repo()
        .retire_judged("suite-leaving", &author(), at(300), &|_, _, _| {
            Err("asked about nothing".into())
        })
        .await
        .expect("retiring a retired station is a no-op");
}

/// The id is the station (backlog 2e49ef93, review 74914b23 A2): retiring
/// one and publishing a new name with its id would bring it back without
/// its trust mark or its limits, so only a car may. An id never live, and
/// an id of the name's own drafts, publish as before.
async fn a_new_name_does_not_bring_back_a_retired_stations_id<W: World>(w: &W, adapter: &str) {
    let mut old = viable("suite-old-name");
    old.id = Some("00000000-0000-4000-8000-00000000fee2".into());
    old.mode = Some(boss_jobs::stations::StationMode::Standing);
    draft(w, old.clone(), 60).await;
    publish(w, "suite-old-name").await;
    w.repo()
        .retire("suite-old-name", &author(), at(120))
        .await
        .expect("retire");

    let mut new = old.clone();
    new.name = "suite-new-name".into();
    draft(w, new.clone(), 180).await;
    let before = fact_rows(w).await;
    match w.repo().publish("suite-new-name", &author(), at(240)).await {
        Err(StationError::Conflict(why)) => assert!(
            why.contains("suite-new-name v1") && why.contains("`suite-old-name`"),
            "{adapter}: {why}"
        ),
        other => panic!("{adapter}: a retired id under a new name is a conflict: {other:?}"),
    }
    assert_eq!(
        history(w, "suite-new-name").await,
        vec![(1, WorkflowStatus::Draft)],
        "{adapter}"
    );
    assert_eq!(fact_rows(w).await, before, "{adapter}: no fact");

    new.id = Some("00000000-0000-4000-8000-00000000fee3".into());
    draft(w, new, 300).await;
    publish(w, "suite-new-name").await;
}

/// An edge must name a station some ACTIVE row declares — the seed's
/// question, asked by publish itself, against the rows the promotion
/// sees (backlog 5b80b9f4). An edge to no row, or to a retired one, is
/// `Unviable` naming the station and the edge, and flips nothing; once
/// the target is live the same draft publishes.
async fn an_edge_to_no_active_station_refuses_publish_and_flips_nothing<W: World>(
    w: &W,
    adapter: &str,
) {
    let mut from = viable("suite-from");
    from.edges = vec!["suite-to".into()];
    draft(w, from, 60).await;
    let before = fact_rows(w).await;
    let refused = |got: Result<StationSpec, StationError>| match got {
        Err(StationError::Unviable(problems)) => {
            assert_eq!(problems.len(), 1, "{adapter}: {problems:?}");
            let message = problems[0].to_string();
            assert!(
                message.contains("[suite-from]") && message.contains("`suite-to`"),
                "{adapter}: the refusal names both: {message}"
            );
        }
        other => panic!("{adapter}: an edge to no active station must be refused: {other:?}"),
    };
    refused(w.repo().publish("suite-from", &author(), at(120)).await);
    assert_eq!(
        history(w, "suite-from").await,
        vec![(1, WorkflowStatus::Draft)],
        "{adapter}"
    );
    assert_eq!(fact_rows(w).await, before, "{adapter}: no fact");

    // A retired row is not a station an edge may name.
    draft(w, viable("suite-to"), 180).await;
    publish(w, "suite-to").await;
    w.repo()
        .retire("suite-to", &author(), at(240))
        .await
        .expect("retire");
    refused(w.repo().publish("suite-from", &author(), at(300)).await);

    // Live again, and the draft that names it publishes.
    let again = StationSpec {
        version: 2,
        ..viable("suite-to")
    };
    w.repo()
        .publish_declared(again, &author(), at(360))
        .await
        .expect("a declared version is live again");
    let live = publish(w, "suite-from").await;
    assert_eq!(live.edges, vec!["suite-to".to_string()], "{adapter}");
}

/// A feed must name a station some ACTIVE row declares with a limit
/// (backlog 277df300), asked by publish itself against the rows the
/// promotion sees. And the two fields read back as written through every
/// write a row has — a draft promoted, and a declared version — on the row
/// and on its fact, while a row that declares neither reads back with
/// neither.
async fn a_feed_into_no_limit_refuses_publish_and_both_fields_read_back_as_written<W: World>(
    w: &W,
    adapter: &str,
) {
    let placed = |name: &str, feed_limit: Option<i32>, feeds: &[&str]| StationSpec {
        id: Some(format!("id-{name}")),
        mode: Some(boss_jobs::stations::StationMode::Standing),
        feed_limit,
        feeds: feeds.iter().map(ToString::to_string).collect(),
        ..viable(name)
    };
    draft(w, placed("suite-gates", None, &[]), 60).await;
    publish(w, "suite-gates").await;
    let unlimited = w.repo().get_active("suite-gates").await.expect("read");
    assert_eq!(
        (unlimited.feed_limit, unlimited.feeds.len()),
        (None, 0),
        "{adapter}: an absent limit reads absent"
    );
    draft(w, placed("suite-build", None, &["suite-gates"]), 120).await;
    let before = fact_rows(w).await;
    match w.repo().publish("suite-build", &author(), at(180)).await {
        Err(StationError::Unviable(problems)) => {
            assert_eq!(problems.len(), 1, "{adapter}: {problems:?}");
            let message = problems[0].to_string();
            assert!(
                message.contains("[suite-build]") && message.contains("`suite-gates`"),
                "{adapter}: the refusal names both: {message}"
            );
        }
        other => panic!("{adapter}: a feed into no limit must be refused: {other:?}"),
    }
    assert_eq!(fact_rows(w).await, before, "{adapter}: no fact");

    // The limit live, by a declared version as the seed writes one, and the
    // same draft publishes.
    let mut limited = placed("suite-gates", Some(6), &[]);
    limited.version = 2;
    w.repo()
        .publish_declared(limited, &author(), at(240))
        .await
        .expect("a declared limit lands");
    publish(w, "suite-build").await;
    let mut declared = placed("suite-line", Some(1), &["suite-gates", "suite-build"]);
    declared.version = 7;
    w.repo()
        .publish_declared(declared, &author(), at(300))
        .await
        .expect("a declared feed lands");
    for (name, limit, feeds) in [
        ("suite-gates", Some(6), vec![]),
        ("suite-build", None, vec!["suite-gates".to_string()]),
        (
            "suite-line",
            Some(1),
            vec!["suite-gates".to_string(), "suite-build".to_string()],
        ),
    ] {
        let live = w.repo().get_active(name).await.expect("read it back");
        assert_eq!(
            (live.feed_limit, &live.feeds),
            (limit, &feeds),
            "{adapter}: {name}"
        );
        let recorded = w.facts().await;
        let (_, payload) = recorded
            .iter()
            .rev()
            .find(|(kind, p)| kind == STATION_PUBLISHED && fact_spec(p).0.name == name)
            .expect("its published fact");
        let (spec, _) = fact_spec(payload);
        assert_eq!(
            (spec.feed_limit, &spec.feeds),
            (limit, &feeds),
            "{adapter}: the fact of {name}"
        );
    }
}

/// Retire flips the live row to retired and records one `retired`
/// carrying it. Retiring again, or retiring a name with no live row, is
/// `Ok` and SILENT. History stays readable by version.
async fn retire_is_idempotent_and_keeps_history_readable<W: World>(w: &W, adapter: &str) {
    draft(w, viable("suite-gone"), 60).await;
    publish(w, "suite-gone").await;
    for _ in 0..2 {
        w.repo()
            .retire("suite-gone", &author(), at(120))
            .await
            .expect("retire answers");
    }
    w.repo()
        .retire("suite-never", &author(), at(120))
        .await
        .expect("retiring an unknown name is a no-op");

    let got = w.repo().get_active("suite-gone").await;
    assert!(is_not_found(&got), "{adapter}: {got:?}");
    let want = row(&viable("suite-gone"), 1, WorkflowStatus::Retired, 60);
    assert_eq!(
        w.repo()
            .get_version("suite-gone", 1)
            .await
            .expect("history is readable"),
        want,
        "{adapter}"
    );
    let recorded = w.facts().await;
    assert_eq!(
        fact_rows(w).await,
        facts(&[
            (STATION_DRAFT_SAVED, "suite-gone", 1),
            (STATION_PUBLISHED, "suite-gone", 1),
            (STATION_RETIRED, "suite-gone", 1),
        ]),
        "{adapter}: one retirement, one fact"
    );
    let (spec, _) = fact_spec(&recorded[2].1);
    assert_eq!(spec, want, "{adapter}: the fact is the retired row");
}

/// `list_active` is every live station, "name-ordered" as the port
/// says — in BYTE order (`-` sorts before a letter), the order the
/// double holds and the only one both adapters can: a listing whose
/// order depends on the database's locale answers two questions. A
/// draft-only name and a retired one are not listed; a name with a live
/// row AND a newer draft is listed once, at its live version.
async fn list_active_is_every_live_name_in_byte_order<W: World>(w: &W, adapter: &str) {
    for name in ["suite-b", "suite-ab", "suite-a-z"] {
        draft(w, viable(name), 60).await;
        publish(w, name).await;
    }
    draft(w, viable("suite-draft-only"), 60).await;
    draft(w, viable("suite-retired"), 60).await;
    publish(w, "suite-retired").await;
    w.repo()
        .retire("suite-retired", &author(), at(120))
        .await
        .expect("retire");
    draft(w, viable("suite-b"), 180).await;

    let listed: Vec<(String, i32)> = w
        .repo()
        .list_active()
        .await
        .expect("list_active")
        .into_iter()
        .filter(|s| s.name.starts_with("suite-"))
        .map(|s| (s.name, s.version))
        .collect();
    let one = |n: &str| (n.to_string(), 1);
    assert_eq!(
        listed,
        vec![one("suite-a-z"), one("suite-ab"), one("suite-b")],
        "{adapter}: every live name, byte for byte"
    );
}

/// `publish_declared` — the platform bundle's write — lands the row LIVE
/// at the version it declares, stamped `now`, retiring any live row of
/// the name; the next draft counts on from it. A declared version that
/// is already held is `Conflict` and overwrites nothing; an unviable
/// declaration is `Unviable` and lands nothing. Only a landed row
/// records a `published`.
async fn a_declared_version_lands_as_declared_and_is_never_overwritten<W: World>(
    w: &W,
    adapter: &str,
) {
    let mut v3 = viable("suite-bundle");
    v3.version = 3;
    let landed = w
        .repo()
        .publish_declared(v3.clone(), &author(), at(60))
        .await
        .expect("a declared version lands");
    let want3 = row(&v3, 3, WorkflowStatus::Active, 60);
    assert_eq!(landed, want3, "{adapter}");
    assert_eq!(
        w.repo()
            .get_active("suite-bundle")
            .await
            .expect("get_active"),
        want3,
        "{adapter}"
    );

    let next = draft(w, viable("suite-bundle"), 120).await;
    assert_eq!(next.version, 4, "{adapter}: drafts count on from it");

    let mut v5 = viable("suite-bundle");
    v5.version = 5;
    v5.title = "The bundle's next version".into();
    w.repo()
        .publish_declared(v5.clone(), &author(), at(180))
        .await
        .expect("a newer declared version lands");
    assert_eq!(
        history(w, "suite-bundle").await,
        vec![
            (3, WorkflowStatus::Retired),
            (4, WorkflowStatus::Draft),
            (5, WorkflowStatus::Active),
        ],
        "{adapter}"
    );
    let before = fact_rows(w).await;

    let mut again = viable("suite-bundle");
    again.version = 3;
    again.title = "an attempt to overwrite v3".into();
    let got = w.repo().publish_declared(again, &author(), at(240)).await;
    assert!(
        matches!(got, Err(StationError::Conflict(_))),
        "{adapter}: {got:?}"
    );
    let mut bad = unviable("suite-bundle");
    bad.version = 6;
    let got = w.repo().publish_declared(bad, &author(), at(240)).await;
    assert!(
        matches!(got, Err(StationError::Unviable(_))),
        "{adapter}: {got:?}"
    );

    assert_eq!(
        w.repo()
            .get_version("suite-bundle", 3)
            .await
            .expect("v3 is held"),
        row(&v3, 3, WorkflowStatus::Retired, 60),
        "{adapter}: the held row is untouched"
    );
    assert_eq!(
        history(w, "suite-bundle").await,
        vec![
            (3, WorkflowStatus::Retired),
            (4, WorkflowStatus::Draft),
            (5, WorkflowStatus::Active),
        ],
        "{adapter}: nothing landed"
    );
    assert_eq!(
        fact_rows(w).await,
        before,
        "{adapter}: no fact for a refusal"
    );
    assert_eq!(
        before,
        facts(&[
            (STATION_PUBLISHED, "suite-bundle", 3),
            (STATION_DRAFT_SAVED, "suite-bundle", 4),
            (STATION_PUBLISHED, "suite-bundle", 5),
        ]),
        "{adapter}"
    );
}

/// THE FLOOR (backlog df793bd7, the station twin of 1cd85e94). A
/// declared version at or below the newest the lineage holds — the live
/// row, or a draft above it — is `Conflict`: it retires nothing, writes
/// nothing, records nothing. Before, only the EXACT (name, version) was
/// refused, so a bundle's `v4` under a live `v5` retired `v5` and went
/// live in its place — the write the seed's classify, a read taken
/// before it, cannot rule out when two converges overlap.
async fn a_declared_version_at_or_below_the_newest_is_refused<W: World>(w: &W, adapter: &str) {
    let declared = |version: i32| {
        let mut s = viable("suite-floor");
        s.version = version;
        s.title = format!("The floor at v{version}");
        s
    };
    w.repo()
        .publish_declared(declared(5), &author(), at(60))
        .await
        .expect("a declared version lands");
    for below in [4, 1] {
        let got = w
            .repo()
            .publish_declared(declared(below), &author(), at(120))
            .await;
        assert!(
            matches!(got, Err(StationError::Conflict(_))),
            "{adapter}: v{below} under v5: {got:?}"
        );
    }
    let d = draft(w, viable("suite-floor"), 180).await;
    assert_eq!(d.version, 6, "{adapter}");
    let got = w
        .repo()
        .publish_declared(declared(6), &author(), at(240))
        .await;
    assert!(
        matches!(got, Err(StationError::Conflict(_))),
        "{adapter}: v6 is the draft's: {got:?}"
    );

    assert_eq!(
        w.repo()
            .get_active("suite-floor")
            .await
            .expect("get_active"),
        row(&declared(5), 5, WorkflowStatus::Active, 60),
        "{adapter}: the live row is untouched"
    );
    assert_eq!(
        history(w, "suite-floor").await,
        vec![(5, WorkflowStatus::Active), (6, WorkflowStatus::Draft)],
        "{adapter}"
    );
    assert_eq!(
        fact_rows(w).await,
        facts(&[
            (STATION_PUBLISHED, "suite-floor", 5),
            (STATION_DRAFT_SAVED, "suite-floor", 6),
        ]),
        "{adapter}: a refusal records no fact"
    );
    w.repo()
        .publish_declared(declared(7), &author(), at(300))
        .await
        .expect("above the whole lineage lands");
}

/// `terminal_window_days` is a `u32` on the row and an `INT` column in
/// Postgres. A window past `i32::MAX` days cannot be stored as written,
/// so both writes that store one — a draft and a declared version —
/// refuse it as `Invalid`, landing no row and recording no fact. The
/// alternative, storing some other number, leaves a row that differs
/// from the value the write answered and the fact it recorded.
async fn a_window_the_column_cannot_hold_is_refused_whole<W: World>(w: &W, adapter: &str) {
    let mut wide = whole("suite-wide");
    wide.terminal_window_days = Some(u32::try_from(i32::MAX).expect("fits") + 1);
    let got = w.repo().create_draft(wide.clone(), &author(), at(60)).await;
    assert!(
        matches!(got, Err(StationError::Invalid(_))),
        "{adapter}: {got:?}"
    );
    wide.version = 2;
    let got = w.repo().publish_declared(wide, &author(), at(60)).await;
    assert!(
        matches!(got, Err(StationError::Invalid(_))),
        "{adapter}: {got:?}"
    );
    assert!(history(w, "suite-wide").await.is_empty(), "{adapter}");
    assert!(w.facts().await.is_empty(), "{adapter}");

    // The widest window the column holds lands, and reads back as written.
    let mut widest = whole("suite-wide");
    widest.terminal_window_days = Some(u32::try_from(i32::MAX).expect("fits"));
    let stored = draft(w, widest.clone(), 120).await;
    assert_eq!(
        w.repo()
            .get_version("suite-wide", stored.version)
            .await
            .expect("get_version"),
        row(&widest, 1, WorkflowStatus::Draft, 120),
        "{adapter}"
    );
}

/// A station takes a new name in one write and keeps its id (David,
/// 2026-12-03, on design ecea7948): the old name is retired and the new
/// one active together, both facts recorded, the retirement first. A name
/// no row holds, a name already taken, another id, a refusing judge and a
/// station work is claimed at are each refused, and write nothing.
async fn a_station_takes_a_new_name_in_one_write_and_keeps_its_id<W: World>(w: &W, adapter: &str) {
    const ID: &str = "00000000-0000-4000-8000-0000000000c3";
    let named = |name: &str, id: &str| {
        let mut s = viable(name);
        s.id = Some(id.into());
        s.mode = Some(boss_jobs::stations::StationMode::Standing);
        s
    };
    let mut bounded = named("suite-bounded", "00000000-0000-4000-8000-0000000000d4");
    bounded.feed_limit = Some(4);
    for row in [
        named("suite-old", ID),
        bounded.clone(),
        viable("suite-taken"),
    ] {
        w.repo()
            .publish_declared(row, &author(), at(60))
            .await
            .expect("a live row");
    }
    let before = fact_rows(w).await;
    let pass = |_: &[StationSpec]| Ok(());
    let refuse = |_: &[StationSpec]| Err("a break".to_string());

    let renamed_bounded = StationSpec {
        name: "suite-unbounded".into(),
        ..bounded.clone()
    };
    for (spec, from, judge, says) in [
        (
            named("suite-new", ID),
            "suite-nobody",
            &pass as &boss_jobs::stations::TreeJudge<'_>,
            "no active station is named `suite-nobody`",
        ),
        (
            named("suite-taken", ID),
            "suite-old",
            &pass,
            // The name's own floor answers first: it has been published.
            "suite-taken",
        ),
        (
            named("suite-new", "00000000-0000-4000-8000-0000000000e5"),
            "suite-old",
            &pass,
            "different ids",
        ),
        (named("suite-new", ID), "suite-old", &refuse, "a break"),
        (renamed_bounded, "suite-bounded", &pass, "feed_limit"),
    ] {
        match w
            .repo()
            .rename_declared_judged(spec, from, &author(), at(90), judge)
            .await
        {
            Err(StationError::Conflict(why)) => {
                assert!(why.contains(says), "{adapter}: wanted `{says}`: {why}");
            }
            other => panic!("{adapter}: `{says}` must be refused: {other:?}"),
        }
    }
    assert_eq!(
        fact_rows(w).await,
        before,
        "{adapter}: a refusal writes nothing"
    );
    assert_eq!(
        history(w, "suite-old").await,
        vec![(1, WorkflowStatus::Active)],
        "{adapter}"
    );
    assert!(history(w, "suite-new").await.is_empty(), "{adapter}");

    // A refusing judge sees the tree before the write, the old name in it.
    let sees_the_old = |rows: &[StationSpec]| {
        if rows.iter().any(|r| r.name == "suite-old") && !rows.iter().any(|r| r.name == "suite-new")
        {
            Ok(())
        } else {
            Err("not the tree before the write".to_string())
        }
    };
    let stored = w
        .repo()
        .rename_declared_judged(
            named("suite-new", ID),
            "suite-old",
            &author(),
            at(120),
            &sees_the_old,
        )
        .await
        .expect("a container takes a new name");
    assert_eq!(stored.id.as_deref(), Some(ID), "{adapter}");
    assert_eq!(
        history(w, "suite-old").await,
        vec![(1, WorkflowStatus::Retired)],
        "{adapter}"
    );
    assert_eq!(
        history(w, "suite-new").await,
        vec![(1, WorkflowStatus::Active)],
        "{adapter}"
    );
    let holders: Vec<String> = w
        .repo()
        .list_active()
        .await
        .expect("list_active")
        .into_iter()
        .filter(|r| r.id.as_deref() == Some(ID))
        .map(|r| r.name)
        .collect();
    assert_eq!(
        holders,
        vec!["suite-new"],
        "{adapter}: one row holds the id"
    );
    let after = fact_rows(w).await;
    assert_eq!(
        after[before.len()..],
        facts(&[
            (STATION_RETIRED, "suite-old", 1),
            (STATION_PUBLISHED, "suite-new", 1),
        ]),
        "{adapter}"
    );

    // The name it gave up takes a new station from the bundle (review
    // 9b5ff53e F1), over the retired row and beside the renamed one.
    let mut fresh = named("suite-old", "00000000-0000-4000-8000-0000000000e5");
    fresh.version = 2;
    fresh.status = WorkflowStatus::Active;
    let report =
        boss_jobs::station_seed::seed_stations(w.repo(), &[fresh], &[], &author(), at(180), false)
            .await
            .unwrap_or_else(|e| panic!("{adapter}: {e}"));
    assert_eq!(
        report.rows[0].outcome,
        boss_jobs::station_seed::SeedOutcome::Published { superseded: 1 },
        "{adapter}"
    );
    assert_eq!(
        history(w, "suite-old").await,
        vec![(1, WorkflowStatus::Retired), (2, WorkflowStatus::Active)],
        "{adapter}"
    );
    assert_eq!(
        history(w, "suite-new").await,
        vec![(1, WorkflowStatus::Active)],
        "{adapter}: the renamed station is untouched"
    );
}

/// A new version of a station keeps its predecessor's id (backlog
/// a215ade3): a live route or a child row names the station by that id,
/// and a version that changed or dropped it would leave them naming no
/// active station, with no retirement for the retirement guard to refuse.
/// Both writes that replace an active row — a draft promoted and a
/// declared version — refuse it as `Unviable` naming the field, flip
/// nothing and record nothing; the same id publishes on both, and a
/// declared version may give a row its first one.
async fn a_new_version_that_changes_or_drops_its_id_is_refused<W: World>(w: &W, adapter: &str) {
    const OLD: &str = "00000000-0000-4000-8000-0000000000a1";
    const NEW: &str = "00000000-0000-4000-8000-0000000000b2";
    let with_id = |id: Option<&str>| {
        let mut s = viable("suite-keeps");
        s.id = id.map(String::from);
        s.mode = id.map(|_| boss_jobs::stations::StationMode::Standing);
        s
    };
    let declared = |id: Option<&str>, version: i32| StationSpec {
        version,
        ..with_id(id)
    };
    // A row with no id is given its first one: allowed.
    w.repo()
        .publish_declared(declared(None, 1), &author(), at(60))
        .await
        .expect("a row with no id lands");
    w.repo()
        .publish_declared(declared(Some(OLD), 2), &author(), at(90))
        .await
        .expect("a first id on a row that had none lands");
    let before = fact_rows(w).await;

    let refused = |got: Result<StationSpec, StationError>, says: &str| match got {
        Err(StationError::Unviable(problems)) => {
            assert_eq!(problems.len(), 1, "{adapter}: {problems:?}");
            let message = problems[0].to_string();
            assert!(
                message.contains("[suite-keeps]")
                    && message.contains(OLD)
                    && message.contains(says),
                "{adapter}: the refusal names the row and both ids: {message}"
            );
        }
        other => panic!("{adapter}: a version changing its id must be refused: {other:?}"),
    };
    // The declared path, changed and dropped.
    refused(
        w.repo()
            .publish_declared(declared(Some(NEW), 3), &author(), at(120))
            .await,
        NEW,
    );
    refused(
        w.repo()
            .publish_declared(declared(None, 3), &author(), at(150))
            .await,
        "declares none",
    );
    // The draft path, changed and dropped: the id is a protected field.
    for (id, secs) in [(Some(NEW), 180), (None, 240)] {
        draft(w, with_id(id), secs).await;
        let got = w.repo().publish("suite-keeps", &author(), at(270)).await;
        assert!(
            matches!(&got, Err(StationError::Unviable(problems))
                if problems.iter().any(|p| p.field == "id")),
            "{adapter}: {got:?}"
        );
    }
    assert_eq!(
        w.repo()
            .get_active("suite-keeps")
            .await
            .expect("get_active")
            .id
            .as_deref(),
        Some(OLD),
        "{adapter}: the live row keeps its id"
    );
    assert_eq!(
        history(w, "suite-keeps").await,
        vec![
            (1, WorkflowStatus::Retired),
            (2, WorkflowStatus::Active),
            (3, WorkflowStatus::Draft),
            (4, WorkflowStatus::Draft),
        ],
        "{adapter}"
    );
    assert_eq!(
        fact_rows(w).await,
        facts(&[
            (STATION_PUBLISHED, "suite-keeps", 1),
            (STATION_PUBLISHED, "suite-keeps", 2),
            (STATION_DRAFT_SAVED, "suite-keeps", 3),
            (STATION_DRAFT_SAVED, "suite-keeps", 4),
        ]),
        "{adapter}: a refusal records no fact"
    );
    assert_eq!(before.len(), 2, "{adapter}");

    // Keeping the id publishes on both paths.
    draft(w, with_id(Some(OLD)), 300).await;
    assert_eq!(publish(w, "suite-keeps").await.version, 5, "{adapter}");
    w.repo()
        .publish_declared(declared(Some(OLD), 6), &author(), at(330))
        .await
        .expect("a declared version keeping its id lands");
}
