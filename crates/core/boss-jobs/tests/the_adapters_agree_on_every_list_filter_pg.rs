//! Every `JobFilter` field narrows a listing, and its `total`, the same
//! way on both `JobsRepository` adapters — reliability mechanism C of
//! design 3036296f, "adapters agree" (backlog 67c15125).
//!
//! WHY IT EXISTS. The Postgres adapter ignored `JobFilter::priority`
//! while the in-memory adapter honoured it (backlog 74569e94), so a
//! listing asked for `urgent` answered every packet. Every earlier test
//! of the filter ran against the in-memory adapter, which was right, so
//! nothing noticed: a filter the store ignores answers instead of
//! erroring. That one field was fixed and pinned alone
//! (`a_priority_filter_narrows_the_list_in_postgres_pg.rs`); eleven
//! more fields were pinned by nothing that held the two adapters to one
//! answer. This file does, for every field, through one body of cases
//! run against both (`boss_testing::adapters_agree!`).
//!
//! THE SHAPE, so a case cannot pass by accident:
//! - Each case states its answer as titles, and each adapter is held to
//!   that stated answer — not merely to the other adapter, which would
//!   let two equally-wrong adapters agree.
//! - Each answer must be a STRICT subset of the seed. A filter the
//!   store ignores answers the whole seed, so an answer that is the
//!   whole seed could not tell a bound filter from an ignored one.
//! - The rows come from the list query and `total` from Postgres's
//!   separate count query, so a field bound in one and not the other
//!   (the count half of 74569e94's fix was a second edit) is caught by
//!   the same assertion.
//! - `every_field_is_a_case` destructures `JobFilter` field by field: a
//!   field added to the port does not compile here until it is named,
//!   and naming it is the moment to give it a case.
//!
//! The first run found a second disagreement: Postgres read
//! `kind_prefix` as a LIKE pattern, so `_` and `%` in it were wildcards
//! and `?kind_prefix=%` answered every packet, while the in-memory
//! adapter (and the port's own doc, "prefix match on kind") treats it
//! as literal text. Case `kind_prefix_is_literal_text`.

use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
use boss_core::partition::Partition;
use boss_jobs::InMemoryJobs;
use boss_jobs::port::{DepartmentFilter, JobFilter, JobScope, JobsRepository};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use uuid::Uuid;

boss_testing::adapters_agree! {
    adapters {
        in_memory => (InMemoryJobs::new(), ()),
        postgres => {
            let db = boss_testing::TestDb::new().await;
            (boss_jobs::PgJobs::new(db.pool.clone()), db)
        },
    }
    cases {
        kind,
        step_completed_since,
        unassigned_ready_step,
        kind_prefix,
        kind_prefix_is_literal_text,
        kinds,
        excluded_kinds,
        oldest_first,
        department,
        status,
        closed_since,
        terminal,
        terminal_inside_the_window,
        priority,
        priority_range,
        owner_id,
        subject_id,
        waiting_on,
        metadata_contains,
        a_non_object_metadata_filter_is_refused,
        metadata_has,
        unawaited_gate_runs,
        answering_item,
        review_car,
        company_outcome,
        scope,
        partition,
        a_page_is_a_window_and_the_total_is_the_world,
        the_named_metadata_keys,
        a_negative_page_limit_is_refused,
        a_negative_page_offset_is_refused,
    }
}

/// A field added to `JobFilter` is a compile error here until it is
/// named — and each name points at the case that covers it.
const _: fn(JobFilter) = |filter| {
    let JobFilter {
        review_car: _,            // case `review_car`
        step_completed_since: _,  // case `step_completed_since`
        unassigned_ready_step: _, // case `unassigned_ready_step`
        kind: _,                  // case `kind`
        kind_prefix: _,           // cases `kind_prefix`, `kind_prefix_is_literal_text`
        kinds: _,                 // case `kinds`
        excluded_kinds: _,        // case `excluded_kinds`
        oldest_first: _,          // case `oldest_first`
        department: _,            // case `department`
        status: _,                // case `status`
        closed_since: _,          // case `closed_since`
        terminal: _,              // cases `terminal`, `terminal_inside_the_window`
        priority: _,              // case `priority`
        priority_range: _,        // case `priority_range`
        owner_id: _,              // case `owner_id`
        subject_id: _,            // case `subject_id`
        waiting_on: _,            // case `waiting_on`
        metadata_contains: _,     // case `metadata_contains`
        metadata_has: _,          // case `metadata_has`
        unawaited_gate_runs: _,   // case `unawaited_gate_runs`
        answering_item: _,        // case `answering_item`
        company_outcome: _,       // case `company_outcome`
        scope: _,                 // case `scope`
        partition: _,             // case `partition`
    } = filter;
};

/// The packet a `waiting_on` filter names — a full id, which a waiter
/// may have written whole or as a >= 8-character prefix.
const BLOCKER: &str = "b10cce5e-0000-4000-8000-000000000001";

fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 9, d).expect("a September day")
}

fn instant(secs: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 20, 12, 0, 0)
        .single()
        .expect("an instant")
        + Duration::seconds(secs)
}

/// A plain open packet; each seed row changes only what its title says.
fn packet(title: &str) -> Job {
    Job {
        id: JobId::new(),
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "s-0"),
            title,
            "emp-a",
            Priority::Standard,
            day(20),
        )
    }
}

fn with(title: &str, change: impl FnOnce(&mut Job)) -> Job {
    let mut job = packet(title);
    change(&mut job);
    job
}

/// The world every filter case narrows. Each row exists to sit on one
/// side of some filter's line; the comment says which.
fn world() -> Vec<Job> {
    let md = |v: serde_json::Value| move |j: &mut Job| j.metadata = v;
    vec![
        // kind / kind_prefix / owner / subject / account scope
        with("field-a", |j| {
            j.kind = "field-service".into();
            j.owner_id = "emp-b".into();
            j.subject = Subject::new("account", "acct-1");
        }),
        // a closed packet inside the retention window; an employee
        // subject counts under an account scope
        with("field-b", |j| {
            j.kind = "field-service".into();
            j.status = JobStatus::Closed;
            j.closed_on = Some(day(15));
            j.subject = Subject::new("employee", "acct-1");
        }),
        // a terminal packet outside the window
        with("field-trip", |j| {
            j.kind = "field-trip".into();
            j.status = JobStatus::Cancelled;
            j.closed_on = Some(day(1));
        }),
        // closed with no close date: no window keeps it
        with("closed-undated", |j| j.status = JobStatus::Closed),
        // a declaring kind whose packet names ANOTHER department
        with("train", |j| {
            j.kind = "pr-train".into();
            j.priority = Priority::Urgent;
            j.metadata = serde_json::json!({"department": "ops"});
        }),
        // a declaring kind, naming no department: in by its kind
        with("train-plain", |j| j.kind = "pr-train".into()),
        // an empty department word is no word: in by its kind
        with("train-blank", |j| {
            j.kind = "pr-train".into();
            j.metadata = serde_json::json!({"department": ""});
        }),
        // a non-declaring kind naming the department itself
        with("sales-own", md(serde_json::json!({"department": "sales"}))),
        with("waits-full", md(serde_json::json!({"waiting_on": BLOCKER}))),
        with(
            "waits-prefix",
            md(serde_json::json!({"waiting_on": "b10cce5e"})),
        ),
        // seven characters is too short to resolve
        with(
            "waits-short",
            md(serde_json::json!({"waiting_on": "b10cce5"})),
        ),
        with(
            "finding",
            md(serde_json::json!({"estate_finding": "disk", "lane": "fast"})),
        ),
        // the key is present; its value does not matter
        with(
            "finding-null",
            md(serde_json::json!({"estate_finding": null})),
        ),
        with("lane-slow", md(serde_json::json!({"lane": "slow"}))),
        with("sim", |j| j.partition = Partition::Simulated),
        with("shadow", |j| j.partition = Partition::Shadow),
        // the account's id on a subject that is not an account
        with("asset-acct", |j| {
            j.subject = Subject::new("asset", "acct-1")
        }),
        with("emergency", |j| {
            j.priority = Priority::Emergency;
            j.owner_id = "emp-c".into();
        }),
        with("draft", |j| j.status = JobStatus::Draft),
    ]
}

async fn seed<R: JobsRepository>(repo: &R, jobs: &[Job], at: impl Fn(usize) -> DateTime<Utc>) {
    for (i, job) in jobs.iter().enumerate() {
        repo.create_job_at(job, at(i), &[])
            .await
            .unwrap_or_else(|e| panic!("seed {}: {e}", job.title));
    }
}

/// Every filter case starts here, on a store of its own.
async fn seed_world<R: JobsRepository>(repo: &R) {
    seed(repo, &world(), |i| instant(i as i64)).await;
}

/// List the seeded world through `filter` and hold the answer to
/// `expect` — rows AND total.
async fn narrows<R: JobsRepository>(repo: &R, adapter: &str, filter: JobFilter, expect: &[&str]) {
    let world = world();
    let titles: Vec<&str> = world.iter().map(|j| j.title.as_str()).collect();
    // The case's own honesty: an answer that is the whole world cannot
    // tell a bound filter from an ignored one.
    assert!(
        expect.len() < titles.len() && expect.iter().all(|t| titles.contains(t)),
        "case error: {expect:?} must be a strict subset of the seed {titles:?}"
    );

    let (rows, total) = repo.list_jobs(&filter, 100, 0).await.expect("list");
    let mut got: Vec<&str> = rows.iter().map(|j| j.title.as_str()).collect();
    got.sort_unstable();
    let mut want = expect.to_vec();
    want.sort_unstable();
    assert_eq!(got, want, "{adapter}: rows for {filter:?}");
    assert_eq!(
        total,
        expect.len() as i64,
        "{adapter}: total for {filter:?} counts the rows' set"
    );
}

async fn kind<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        kind: Some("field-service".into()),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["field-a", "field-b"]).await;
}

async fn step_completed_since<R: JobsRepository>(repo: &R, adapter: &str) {
    use boss_core::job::{Step, StepStatus};
    for (i, (title, at)) in [
        ("before", Some(instant(-1))),
        ("boundary", Some(instant(0))),
        ("future", Some(instant(3600))),
        ("undated", None),
        ("no-steps", None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut job = packet(title);
        job.status = JobStatus::Closed;
        job.closed_on = None;
        repo.create_job_at(&job, instant(i as i64), &[])
            .await
            .unwrap();
        if title != "no-steps" {
            let mut step = Step::new(job.id, "task", "Legacy title only", 0);
            step.status = StepStatus::Completed;
            step.completed_at = at;
            repo.add_step_at(&step, instant(0), &[]).await.unwrap();
            if title == "boundary" {
                let mut other = Step::new(
                    job.id,
                    "task",
                    "Another completion must not duplicate a job",
                    1,
                );
                other.completed_at = Some(instant(1));
                repo.add_step_at(&other, instant(0), &[]).await.unwrap();
            }
        }
    }
    let filter = JobFilter {
        step_completed_since: Some(instant(0)),
        oldest_first: true,
        ..Default::default()
    };
    for (offset, title) in [(0, "boundary"), (1, "future")] {
        let (rows, total) = repo.list_jobs(&filter, 1, offset).await.unwrap();
        assert_eq!(total, 2, "{adapter}: total applies the completion frontier");
        assert_eq!(
            rows.iter()
                .map(|job| job.title.as_str())
                .collect::<Vec<_>>(),
            [title],
            "{adapter}"
        );
    }
    let (_, total) = repo
        .list_jobs(
            &JobFilter {
                scope: JobScope::None,
                ..filter.clone()
            },
            100,
            0,
        )
        .await
        .unwrap();
    assert_eq!(
        total, 0,
        "{adapter}: completion time never widens policy scope"
    );
    let (_, total) = repo.list_jobs(&JobFilter::default(), 100, 0).await.unwrap();
    assert_eq!(
        total, 5,
        "{adapter}: absence of the new filter preserves the whole set"
    );
}

async fn kind_prefix<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        kind_prefix: Some("field".into()),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["field-a", "field-b", "field-trip"]).await;
}

async fn unassigned_ready_step<R: JobsRepository>(repo: &R, adapter: &str) {
    use boss_core::job::{Step, StepStatus};

    for (n, age, slug, status, assignee) in [
        (1, 0, "triage", StepStatus::Active, Some("agent-1")),
        (2, 1, "triage", StepStatus::Ready, Some("agent-2")),
        (3, 2, "build", StepStatus::Ready, None),
        (4, 3, "triage", StepStatus::Ready, None),
        (6, 4, "triage", StepStatus::Ready, None),
        (5, 4, "triage", StepStatus::Ready, None),
    ] {
        let mut job = packet(&format!("packet-{n}"));
        job.id = JobId::from_uuid(Uuid::from_u128(n));
        let admitted = instant(age);
        job.opened_at = Some(admitted);
        if n == 4 {
            job.owner_id = "outside-scope".into();
        }
        repo.create_job_at(&job, admitted, &[]).await.unwrap();
        let mut step = Step::new(job.id, "task", "Step display title", 0);
        step.spec_slug = Some(slug.into());
        step.status = status;
        step.assignee_id = assignee.map(str::to_owned);
        repo.add_step_at(&step, admitted, &[]).await.unwrap();
    }
    let filter = JobFilter {
        kind: Some("backlog-item".into()),
        status: Some(JobStatus::Open),
        scope: JobScope::OwnerIs("emp-a".into()),
        oldest_first: true,
        unassigned_ready_step: Some("triage".into()),
        ..Default::default()
    };
    for (offset, expected) in [(0, vec!["packet-5"]), (1, vec!["packet-6"]), (2, vec![])] {
        let (rows, total) = repo.list_jobs(&filter, 1, offset).await.unwrap();
        assert_eq!(
            total, 2,
            "{adapter}: total applies the step predicate and scope"
        );
        let titles: Vec<_> = rows.iter().map(|job| job.title.as_str()).collect();
        assert_eq!(
            titles, expected,
            "{adapter}: order and page at offset {offset}"
        );
    }
}

/// A prefix is text, not a pattern: `_` and `%` match only themselves.
async fn kind_prefix_is_literal_text<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    for prefix in ["fi_ld", "%", "field%", "\\"] {
        let filter = JobFilter {
            kind_prefix: Some(prefix.into()),
            ..Default::default()
        };
        narrows(repo, adapter, filter, &[]).await;
    }
}

async fn kinds<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        kinds: Some(vec!["pr-train".into(), "field-trip".into()]),
        ..Default::default()
    };
    narrows(
        repo,
        adapter,
        filter,
        &["train", "train-plain", "train-blank", "field-trip"],
    )
    .await;
    // An empty set keeps nothing — never "no filter" (cc76f755).
    let filter = JobFilter {
        kinds: Some(vec![]),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &[]).await;
}

async fn excluded_kinds<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    narrows(
        repo,
        adapter,
        JobFilter {
            excluded_kinds: Some(vec![
                "backlog-item".into(),
                "pr-train".into(),
                "field-trip".into(),
            ]),
            ..Default::default()
        },
        &["field-a", "field-b"],
    )
    .await;
    narrows(
        repo,
        adapter,
        JobFilter {
            kinds: Some(vec!["field-service".into(), "pr-train".into()]),
            excluded_kinds: Some(vec!["pr-train".into()]),
            owner_id: Some("emp-b".into()),
            scope: JobScope::OwnerIs("emp-b".into()),
            ..Default::default()
        },
        &["field-a"],
    )
    .await;
    let (rows, total) = repo
        .list_jobs(
            &JobFilter {
                excluded_kinds: Some(vec![]),
                ..Default::default()
            },
            1,
            0,
        )
        .await
        .expect("empty complement");
    assert_eq!(rows.len(), 1, "{adapter}");
    assert_eq!(total as usize, world().len(), "{adapter}");
}

async fn oldest_first<R: JobsRepository>(repo: &R, adapter: &str) {
    let mut first = packet("first");
    first.opened_at = Some(instant(1));
    let mut second = packet("second");
    second.opened_at = Some(instant(2));
    let legacy = packet("legacy");
    // Different insertion times exercise recorded admission over created_at,
    // with an honest created_at fallback for the legacy row.
    repo.create_job_at(&second, instant(10), &[])
        .await
        .expect("second");
    repo.create_job_at(&first, instant(20), &[])
        .await
        .expect("first");
    repo.create_job_at(&legacy, instant(3), &[])
        .await
        .expect("legacy");
    let filter = JobFilter {
        oldest_first: true,
        ..Default::default()
    };
    for (offset, expected) in [(0, "first"), (1, "second"), (2, "legacy")] {
        let (rows, total) = repo
            .list_jobs(&filter, 1, offset)
            .await
            .expect("oldest page");
        assert_eq!(
            rows.iter()
                .map(|job| job.title.as_str())
                .collect::<Vec<_>>(),
            [expected],
            "{adapter}"
        );
        assert_eq!(total, 3, "{adapter}");
    }
}

async fn department<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        department: Some(DepartmentFilter {
            code: "sales".into(),
            declaring_kinds: vec!["pr-train".into()],
        }),
        ..Default::default()
    };
    narrows(
        repo,
        adapter,
        filter,
        &["train-plain", "train-blank", "sales-own"],
    )
    .await;
    // No kind declares it: only the packets naming it.
    let filter = JobFilter {
        department: Some(DepartmentFilter {
            code: "sales".into(),
            declaring_kinds: vec![],
        }),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["sales-own"]).await;
}

async fn status<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    for (status, expect) in [
        (JobStatus::Closed, &["field-b", "closed-undated"][..]),
        (JobStatus::Cancelled, &["field-trip"][..]),
        (JobStatus::Draft, &["draft"][..]),
    ] {
        let filter = JobFilter {
            status: Some(status),
            ..Default::default()
        };
        narrows(repo, adapter, filter, expect).await;
    }
}

/// Live OR closed on/after the date — and it replaces the status
/// equality rather than ANDing with it.
async fn closed_since<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let all: Vec<String> = world().into_iter().map(|j| j.title).collect();
    let kept: Vec<&str> = all
        .iter()
        .map(String::as_str)
        .filter(|t| !matches!(*t, "field-trip" | "closed-undated"))
        .collect();
    for status in [None, Some(JobStatus::Open), Some(JobStatus::Closed)] {
        let filter = JobFilter {
            status,
            closed_since: Some(day(10)),
            ..Default::default()
        };
        narrows(repo, adapter, filter, &kept).await;
    }
}

/// Live (draft or open) or terminal (closed or cancelled) — ANDed with
/// every other field, the status equality included. The department
/// jobs view reads its live packets and its departures as two reads
/// (backlog a22311a1): one page holding both let ~1,230 chores a day
/// push the open work off it.
async fn terminal<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let departed = ["field-b", "field-trip", "closed-undated"];
    let all: Vec<String> = world().into_iter().map(|j| j.title).collect();
    let live: Vec<&str> = all
        .iter()
        .map(String::as_str)
        .filter(|t| !departed.contains(t))
        .collect();
    let filter = JobFilter {
        terminal: Some(true),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &departed).await;
    let filter = JobFilter {
        terminal: Some(false),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &live).await;
    // AND, not OR: a live status asked for among the terminal is none.
    let filter = JobFilter {
        terminal: Some(true),
        status: Some(JobStatus::Open),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &[]).await;
    let filter = JobFilter {
        terminal: Some(false),
        status: Some(JobStatus::Draft),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["draft"]).await;
}

/// The departures read: terminal AND inside the retention window — the
/// window's "live OR closed since" with the live half taken away. An
/// undated close and one before the cut are not recent departures.
async fn terminal_inside_the_window<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        terminal: Some(true),
        closed_since: Some(day(10)),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["field-b"]).await;
    // And the department's departures are the department's: field-b is
    // no pr-train and names no department.
    let filter = JobFilter {
        terminal: Some(true),
        closed_since: Some(day(10)),
        department: Some(DepartmentFilter {
            code: "sales".into(),
            declaring_kinds: vec!["field-service".into()],
        }),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["field-b"]).await;
    let filter = JobFilter {
        terminal: Some(true),
        closed_since: Some(day(10)),
        department: Some(DepartmentFilter {
            code: "sales".into(),
            declaring_kinds: vec!["pr-train".into()],
        }),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &[]).await;
}

async fn priority<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    for (priority, expect) in [
        (Priority::Urgent, &["train"][..]),
        (Priority::Emergency, &["emergency"][..]),
        (Priority::Scheduled, &[][..]),
    ] {
        let filter = JobFilter {
            priority: Some(priority),
            ..Default::default()
        };
        narrows(repo, adapter, filter, expect).await;
    }
}

/// An inclusive `(floor, ceiling)` over the priority NUMBER (backlog
/// 9ca42fe5): the top board's read asks for a band's floor and ceiling.
/// Both ends are inside it, and a range no seeded number falls in
/// answers none. The seed holds only the legacy numbers (urgent 800,
/// emergency 900, the rest standard 200), because the store refuses a
/// number between them until the writers car;
/// `a_priority_filter_narrows_the_list_in_postgres_pg.rs` sets one below
/// the door.
///
/// EMPTY keeps nothing on both adapters (review b6a8944d F1). The port
/// took a `RangeInclusive` until then, and an exhausted `800..=800`
/// (`is_empty()` true, endpoints still 800 and 800) listed the urgent
/// train in Postgres and nothing in memory; this case caught it at
/// 7d16c28a. A pair cannot be exhausted, so the one empty spelling left
/// is a floor above its ceiling, pinned here together with the two
/// bounds past SMALLINT that Postgres clamps.
async fn priority_range<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    for (range, expect) in [
        ((700, 1000), &["train", "emergency"][..]),
        ((800, 800), &["train"][..]),
        ((801, 900), &["emergency"][..]),
        ((201, 799), &[][..]),
        ((801, 800), &[][..]),
        ((u16::MAX, 800), &[][..]),
        ((1001, u16::MAX), &[][..]),
    ] {
        let filter = JobFilter {
            priority_range: Some(range),
            ..Default::default()
        };
        narrows(repo, adapter, filter, expect).await;
    }
}

async fn owner_id<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        owner_id: Some("emp-b".into()),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["field-a"]).await;
}

/// The subject's id, whatever its kind.
async fn subject_id<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        subject_id: Some("acct-1".into()),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["field-a", "field-b", "asset-acct"]).await;
}

async fn waiting_on<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        waiting_on: Some(BLOCKER.into()),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["waits-full", "waits-prefix"]).await;
}

async fn metadata_contains<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        metadata_contains: Some(serde_json::json!({"lane": "fast"})),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["finding"]).await;
}

async fn a_non_object_metadata_filter_is_refused<R: JobsRepository>(repo: &R, adapter: &str) {
    for value in [
        serde_json::json!(null),
        serde_json::json!(true),
        serde_json::json!(7),
        serde_json::json!("fast"),
        serde_json::json!(["fast"]),
    ] {
        let filter = JobFilter {
            metadata_contains: Some(value.clone()),
            ..Default::default()
        };
        let error = repo
            .list_jobs(&filter, 100, 0)
            .await
            .expect_err("metadata_contains must refuse a non-object");
        assert_eq!(
            error.to_string(),
            "storage failure: metadata_contains must be a JSON object",
            "{adapter}: {value}"
        );
    }
}

async fn metadata_has<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    let filter = JobFilter {
        metadata_has: Some("estate_finding".into()),
        ..Default::default()
    };
    narrows(repo, adapter, filter, &["finding", "finding-null"]).await;
}

/// The gate-runs a row by itself shows no lane awaits are left out, and
/// nothing else is (backlog aad6c5db). The rule is stated in Rust
/// (`yard::unawaited_on_its_row`) and in SQL, so each row below names its
/// answer and both adapters are held to it; most rows are the odd
/// metadata on which the two languages could part.
///
/// The second half is the reason the filter may exist: over the same
/// rows, the yard's two whole rules keep the same runs, in the same
/// order, from the narrowed read as from the whole one.
async fn unawaited_gate_runs<R: JobsRepository>(repo: &R, adapter: &str) {
    use JobStatus::{Cancelled, Closed, Draft, Open};
    use boss_jobs::{stranded::is_train_gate, yard};
    use serde_json::{Value, json};

    // `spent` landed; `odd ` is a settled name a car carries trimmed;
    // `moved` was re-railed off and no car carries it; `live` is a car's
    // that has not settled; `7` is text a number must not match.
    let claimed = ["spent", "odd", "live", "7"].into_iter().collect();
    let settled = ["spent", "odd ", "moved", "7"].into_iter().collect();
    let spent = yard::spent_branches(&claimed, &settled);
    assert_eq!(spent, ["7", "odd ", "spent"]);

    // A run with a submission: `row` is its own metadata, `source` what
    // it was accepted with. Neither door here writes the first-write
    // binding, so no source is readable; the bound runs are held to the
    // whole rules beside them in `yard.rs`. Neither adapter reads it.
    let resident = |row: Value, source: Value| {
        let mut metadata = row;
        metadata["gate_submission"] = json!({"contract_version": 1, "source": source});
        metadata
    };
    let b = |branch: &str| json!({"branch": branch});
    let train = json!({"branch": "t", "train_gate": true});
    // (title, status, metadata, whether the read answers with it)
    let rows: Vec<(&str, JobStatus, Value, bool)> = vec![
        ("landed", Closed, b("spent"), false),
        ("landed, spaced name", Closed, b("odd "), false),
        ("spaced differently", Closed, b(" spent"), true),
        ("case differs", Closed, b("Spent"), true),
        ("unclaimed", Closed, b("moved"), true),
        ("car open", Closed, b("live"), true),
        ("no car", Closed, b("nobody"), true),
        ("landed, still runs", Open, b("spent"), true),
        ("landed, draft", Draft, b("spent"), true),
        ("landed, cancelled", Cancelled, b("spent"), true),
        ("train", Closed, train.clone(), false),
        ("train, still runs", Open, train.clone(), false),
        (
            "train word is text",
            Closed,
            json!({"train_gate": "true"}),
            true,
        ),
        (
            "train word is a number",
            Closed,
            json!({"train_gate": 1}),
            true,
        ),
        (
            "train word is false",
            Closed,
            json!({"train_gate": false}),
            true,
        ),
        (
            "train word is null",
            Closed,
            json!({"train_gate": null}),
            true,
        ),
        (
            "train word is a list",
            Closed,
            json!({"train_gate": [true]}),
            true,
        ),
        (
            "train word nested",
            Closed,
            json!({"a": {"train_gate": true}}),
            true,
        ),
        (
            "landed, train word null",
            Closed,
            json!({"branch": "spent", "train_gate": null}),
            false,
        ),
        ("no branch", Closed, json!({}), true),
        ("branch is null", Closed, json!({"branch": null}), true),
        ("branch is empty", Closed, b(""), true),
        ("branch is a number", Closed, json!({"branch": 7}), true),
        (
            "branch is a list",
            Closed,
            json!({"branch": ["spent"]}),
            true,
        ),
        (
            "branch is an object",
            Closed,
            json!({"branch": {"spent": 1}}),
            true,
        ),
        (
            "resident, landed",
            Closed,
            resident(b("spent"), b("spent")),
            false,
        ),
        (
            "resident, still runs",
            Open,
            resident(b("spent"), b("spent")),
            true,
        ),
        (
            "resident, unclaimed",
            Closed,
            resident(b("moved"), b("moved")),
            true,
        ),
        // The whole rules judge these.
        (
            "resident train",
            Closed,
            resident(train.clone(), train),
            true,
        ),
        (
            "resident, moved name",
            Closed,
            resident(b("spent"), b("nobody")),
            true,
        ),
        (
            "resident, source name spaced",
            Closed,
            resident(b("spent"), b("spent ")),
            true,
        ),
        (
            "resident, no source name",
            Closed,
            resident(b("spent"), json!({})),
            true,
        ),
        (
            "resident, source is text",
            Closed,
            resident(b("spent"), json!("branch")),
            true,
        ),
        (
            "resident, no row name",
            Closed,
            resident(json!({}), b("spent")),
            true,
        ),
        (
            "resident, both null",
            Closed,
            resident(json!({"branch": null}), json!({"branch": null})),
            true,
        ),
        (
            "submission is null",
            Closed,
            json!({"branch": "spent", "train_gate": true, "gate_submission": null}),
            true,
        ),
        (
            "submission is text",
            Closed,
            json!({"branch": "spent", "train_gate": true, "gate_submission": "spent"}),
            true,
        ),
        (
            "submission is a list",
            Closed,
            json!({"branch": "spent", "gate_submission": [{"source": {"branch": "spent"}}]}),
            true,
        ),
        ("metadata is null", Closed, Value::Null, true),
        (
            "metadata is a list",
            Closed,
            json!(["branch", "spent", "train_gate"]),
            true,
        ),
        ("metadata is text", Closed, json!("gate_submission"), true),
        ("metadata is a number", Closed, json!(1), true),
    ];
    for (i, (title, status, metadata, _)) in rows.iter().enumerate() {
        let job = with(title, |j| {
            j.kind = "gate-run".into();
            j.status = *status;
            j.metadata = metadata.clone();
        });
        repo.create_job_at(&job, instant(i as i64), &[])
            .await
            .unwrap_or_else(|e| panic!("{adapter}: seed {title}: {e}"));
    }

    let whole = JobFilter {
        kind: Some("gate-run".into()),
        ..Default::default()
    };
    let list = async |spent: Option<Vec<String>>| {
        let filter = JobFilter {
            unawaited_gate_runs: spent,
            ..whole.clone()
        };
        let (jobs, total) = repo.list_jobs(&filter, 100, 0).await.expect("list");
        assert_eq!(total, jobs.len() as i64, "{adapter}: the total is the set");
        jobs
    };
    // Newest first, so the seed's order reversed.
    let narrowed = list(Some(spent.clone())).await;
    let got: Vec<&str> = narrowed.iter().map(|j| j.title.as_str()).collect();
    let want: Vec<&str> = rows.iter().rev().filter(|r| r.3).map(|r| r.0).collect();
    assert_eq!(got, want, "{adapter}");

    // The total is the set's on every page, one that holds it all, one
    // that ends it, one that stops short of it and one past its end: with
    // this filter Postgres counts only where the page cannot say.
    let set = want.len();
    for limit in [0, 1, 7, set, set + 1] {
        for offset in [0, 1, set - 7, set - 1, set, set + 5] {
            let filter = JobFilter {
                unawaited_gate_runs: Some(spent.clone()),
                ..whole.clone()
            };
            let (page, total) = repo
                .list_jobs(&filter, limit as i64, offset as i64)
                .await
                .expect("page");
            let page: Vec<&str> = page.iter().map(|j| j.title.as_str()).collect();
            let at = format!("{adapter}: {limit} from {offset}");
            let rows: Vec<&str> = want.iter().skip(offset).take(limit).copied().collect();
            assert_eq!((page, total), (rows, set as i64), "{at}");
        }
    }

    let every = list(None).await;
    assert_eq!(every.len(), rows.len(), "{adapter}: None is no filter");
    let kept = |jobs: &[Job]| -> Vec<String> {
        jobs.iter()
            .filter(|j| !is_train_gate(&j.metadata))
            .filter(|j| !yard::awaits_nothing(j, &claimed, &settled))
            .map(|j| j.title.clone())
            .collect()
    };
    assert_eq!(
        kept(&narrowed),
        kept(&every),
        "{adapter}: the yard keeps the same runs"
    );
    assert!(
        kept(&every).len() < narrowed.len(),
        "case error: no row is left for the whole rules to judge"
    );

    // No branch is spent: the train gates still go, and only they do.
    let no_cars = list(Some(vec![])).await;
    assert_eq!(no_cars.len(), rows.len() - 2, "{adapter}: {no_cars:?}");
}

/// `list_jobs_keeping`: the whole read's rows, order and total, each row
/// the same but for its metadata, which holds the named keys it carries
/// and nothing else. The filter still reads the keys that are left out.
async fn the_named_metadata_keys<R: JobsRepository>(repo: &R, adapter: &str) {
    use serde_json::{Value, json};
    let keys = ["branch", "origins", "o'dd \"key\""];
    let rows = [
        (
            "the kept and the left out",
            json!({"branch": "b", "receipt": "long", "origins": [{"branch": "a", "n": 1.5}]}),
            json!({"branch": "b", "origins": [{"branch": "a", "n": 1.5}]}),
        ),
        (
            "a null is a value",
            json!({"branch": null, "receipt": 1}),
            json!({"branch": null}),
        ),
        (
            "an odd name",
            json!({"o'dd \"key\"": {"branch": true}, "receipt": 1}),
            json!({"o'dd \"key\"": {"branch": true}}),
        ),
        (
            "only another level names it",
            json!({"receipt": {"branch": "b"}, "Branch": "b"}),
            json!({}),
        ),
        ("nothing", json!({}), json!({})),
        ("metadata is null", Value::Null, json!({})),
        ("metadata is a list", json!(["branch"]), json!({})),
        ("metadata is text", json!("branch"), json!({})),
    ];
    for (i, (title, metadata, _)) in rows.iter().enumerate() {
        let job = with(title, |j| {
            j.metadata = metadata.clone();
            j.tags = vec!["kept".into()];
            j.owner_id = format!("emp-{i}");
        });
        repo.create_job_at(&job, instant(i as i64), &[])
            .await
            .unwrap_or_else(|e| panic!("{adapter}: seed {title}: {e}"));
    }
    let same = |jobs: &[Job]| serde_json::to_value(jobs).expect("jobs serialize");
    let receipts = JobFilter {
        metadata_has: Some("receipt".into()),
        ..Default::default()
    };
    let none = JobFilter {
        scope: JobScope::None,
        ..Default::default()
    };
    for (filter, matched) in [(JobFilter::default(), 8), (receipts, 4), (none, 0)] {
        for (limit, offset) in [(100, 0), (3, 0), (3, 2), (3, 7), (0, 0)] {
            let at = format!("{adapter}: {filter:?} {limit} {offset}");
            let (whole, total) = repo.list_jobs(&filter, limit, offset).await.expect("list");
            assert_eq!(total, matched, "{at}");
            let mut want = whole.clone();
            for job in &mut want {
                let row = rows.iter().find(|r| r.0 == job.title).expect("a seed row");
                assert_eq!(job.metadata, row.1, "{at}: the plain list keeps it whole");
                job.metadata = row.2.clone();
            }
            let read = async |keys: Option<&[&str]>| {
                repo.list_jobs_keeping(&filter, keys, limit, offset)
                    .await
                    .unwrap_or_else(|e| panic!("{at}: {e}"))
            };
            let (kept, kept_total) = read(Some(&keys)).await;
            assert_eq!(same(&kept), same(&want), "{at}");
            assert_eq!(kept_total, total, "{at}");
            let (every, _) = read(None).await;
            assert_eq!(same(&every), same(&whole), "{at}: None keeps every key");
            let (bare, _) = read(Some(&[])).await;
            assert_eq!(bare.len(), whole.len(), "{at}: no key named, no row lost");
            assert!(bare.iter().all(|j| j.metadata == json!({})), "{at}");
        }
    }
}

async fn answering_item<R: JobsRepository>(repo: &R, adapter: &str) {
    let item = JobId::new();
    let other = JobId::new();
    let case = |title, kind: &str, metadata| {
        with(title, |job| {
            job.kind = kind.into();
            job.metadata = metadata;
        })
    };
    let cases = [
        case(
            "primary",
            "ship-a-change",
            serde_json::json!({"backlog_item": item}),
        ),
        case(
            "also",
            "ship-a-change",
            serde_json::json!({"also_answers": [other, item]}),
        ),
        case(
            "other",
            "ship-a-change",
            serde_json::json!({"also_answers": [other]}),
        ),
        case(
            "wrong-kind",
            "backlog-item",
            serde_json::json!({"backlog_item": item}),
        ),
        case(
            "partial",
            "ship-a-change",
            serde_json::json!({"partial_item": item}),
        ),
        case(
            "scalar",
            "ship-a-change",
            serde_json::json!({"also_answers": item}),
        ),
    ];
    for job in &cases {
        repo.create_job(job).await.expect("seed answering-car case");
    }
    let filter = JobFilter {
        answering_item: Some(item),
        ..Default::default()
    };
    let (rows, total) = repo.list_jobs(&filter, 1, 0).await.expect("first page");
    assert_eq!(
        total, 2,
        "{adapter}: count includes exactly the answering cars"
    );
    assert_eq!(rows.len(), 1, "{adapter}: page limit still applies");
    let (next, total) = repo.list_jobs(&filter, 1, 1).await.expect("second page");
    assert_eq!(total, 2, "{adapter}: count is independent of paging");
    let mut titles: Vec<_> = rows
        .iter()
        .chain(&next)
        .map(|job| job.title.as_str())
        .collect();
    titles.sort_unstable();
    assert_eq!(titles, ["also", "primary"], "{adapter}: exact answer links");
}

async fn review_car<R: JobsRepository>(repo: &R, adapter: &str) {
    let from = |title, metadata| {
        with(title, |job| {
            job.kind = "agent-run".into();
            job.metadata = metadata;
        })
    };
    let world = [
        from(
            "dispatched",
            serde_json::json!({"packet": BLOCKER, "step": "review"}),
        ),
        from(
            "hand-filed",
            serde_json::json!({"review": {"car": BLOCKER}}),
        ),
        from(
            "another step",
            serde_json::json!({"packet": BLOCKER, "step": "build"}),
        ),
        from(
            "another car",
            serde_json::json!({"review": {"car": "another-car"}}),
        ),
    ];
    seed(repo, &world, |i| instant(i as i64)).await;
    let filter = JobFilter {
        kind: Some("agent-run".into()),
        review_car: Some(BLOCKER.into()),
        ..Default::default()
    };
    let (rows, total) = repo.list_jobs(&filter, 200, 0).await.unwrap();
    let mut titles: Vec<&str> = rows.iter().map(|row| row.title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(
        (titles, total),
        (vec!["dispatched", "hand-filed"], 2),
        "{adapter}"
    );
}

async fn company_outcome<R: JobsRepository>(repo: &R, adapter: &str) {
    let bare = packet("untagged");
    let explicit = with("explicit upkeep", |j| {
        j.metadata = serde_json::json!({"company_outcome": "upkeep"});
    });
    let old_null = with("null metadata", |j| j.metadata = serde_json::Value::Null);
    let tagged = with("front door", |j| {
        j.metadata = serde_json::json!({"company_outcome": "public-front-door"});
    });
    let other_kind = with("other kind", |j| {
        j.kind = "field-service".into();
        j.metadata = serde_json::json!({"company_outcome": "upkeep"});
    });
    let outside_scope = with("outside scope", |j| j.owner_id = "emp-b".into());
    for (i, job) in [bare, explicit, old_null, tagged, other_kind, outside_scope]
        .iter()
        .enumerate()
    {
        repo.create_job_at(job, instant(i as i64), &[])
            .await
            .expect("seed company outcomes");
    }
    let upkeep = JobFilter {
        company_outcome: Some("upkeep".into()),
        scope: JobScope::OwnerIs("emp-a".into()),
        ..Default::default()
    };
    let (rows, total) = repo.list_jobs(&upkeep, 100, 0).await.expect("upkeep list");
    let mut titles: Vec<_> = rows.iter().map(|job| job.title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(total, 3, "{adapter}");
    assert_eq!(
        titles,
        ["explicit upkeep", "null metadata", "untagged"],
        "{adapter}"
    );
    let (page, total) = repo.list_jobs(&upkeep, 1, 1).await.expect("upkeep page");
    assert_eq!(total, 3, "{adapter}");
    assert_eq!(page.len(), 1, "{adapter}");
    assert_eq!(page[0].title, "explicit upkeep", "{adapter}");
    let tagged = JobFilter {
        company_outcome: Some("public-front-door".into()),
        ..upkeep
    };
    let (rows, total) = repo.list_jobs(&tagged, 100, 0).await.expect("tagged list");
    assert_eq!(total, 1, "{adapter}");
    assert_eq!(rows.len(), 1, "{adapter}");
    assert_eq!(rows[0].title, "front door", "{adapter}");
}

async fn scope<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    for (scope, expect) in [
        (JobScope::OwnerIs("emp-b".into()), &["field-a"][..]),
        (
            JobScope::OwnerIn(vec!["emp-b".into(), "emp-c".into()]),
            &["field-a", "emergency"][..],
        ),
        // Account and employee subjects only: the asset carrying the
        // same id is outside the territory.
        (
            JobScope::AccountIn(vec!["acct-1".into()]),
            &["field-a", "field-b"][..],
        ),
        (JobScope::None, &[][..]),
    ] {
        let filter = JobFilter {
            scope,
            ..Default::default()
        };
        narrows(repo, adapter, filter, expect).await;
    }
}

async fn partition<R: JobsRepository>(repo: &R, adapter: &str) {
    seed_world(repo).await;
    for (partition, expect) in [
        (Partition::Simulated, &["sim"][..]),
        (Partition::Shadow, &["shadow"][..]),
    ] {
        let filter = JobFilter {
            partition: Some(partition),
            ..Default::default()
        };
        narrows(repo, adapter, filter, expect).await;
    }
}

/// `limit`/`offset` choose a window; `total` is always the size of the
/// filtered world, never of the window — the number a reader compares
/// its rows to before trusting a count (a limit is not a filter). And
/// the window is the same on both adapters, because the order is:
/// `opened_on` desc, then the admission instant desc, then id asc.
async fn a_page_is_a_window_and_the_total_is_the_world<R: JobsRepository>(repo: &R, adapter: &str) {
    let fixed = |n: u128| JobId::from_uuid(Uuid::from_u128(n));
    let rows = [
        // (title, opened day, admitted at, id, kind)
        ("oldest-day", 20, 40, fixed(6), "pr-train"),
        ("early", 21, 10, fixed(5), "backlog-item"),
        ("tie-high-id", 21, 20, fixed(2), "pr-train"),
        ("tie-low-id", 21, 20, fixed(1), "backlog-item"),
        ("late", 21, 30, fixed(4), "pr-train"),
        ("newest-day", 22, 0, fixed(3), "backlog-item"),
    ];
    for (title, opened, at, id, kind) in rows {
        let job = with(title, |j| {
            j.id = id;
            j.opened_on = day(opened);
            j.kind = kind.into();
        });
        repo.create_job_at(&job, instant(at), &[])
            .await
            .expect("seed");
    }
    let order = [
        "newest-day",
        "late",
        "tie-low-id",
        "tie-high-id",
        "early",
        "oldest-day",
    ];
    let titles = |jobs: Vec<Job>| jobs.into_iter().map(|j| j.title).collect::<Vec<_>>();
    let everything = JobFilter::default();

    let (all, total) = repo.list_jobs(&everything, 100, 0).await.expect("list");
    assert_eq!(titles(all), order, "{adapter}: the order");
    assert_eq!(total, 6, "{adapter}");

    let (rows, total) = repo.list_jobs(&everything, 0, 0).await.expect("zero limit");
    assert!(rows.is_empty(), "{adapter}: a zero limit draws no rows");
    assert_eq!(total, 6, "{adapter}: a zero limit still counts the world");

    let mut walked = Vec::new();
    for offset in [0, 2, 4] {
        let (page, total) = repo.list_jobs(&everything, 2, offset).await.expect("list");
        assert_eq!(page.len(), 2, "{adapter}: page at {offset}");
        assert_eq!(total, 6, "{adapter}: a page's total is the world's");
        walked.extend(titles(page));
    }
    assert_eq!(walked, order, "{adapter}: the pages tile the list");

    for offset in [6, 100] {
        let (page, total) = repo.list_jobs(&everything, 2, offset).await.expect("list");
        assert!(page.is_empty(), "{adapter}: past the end at {offset}");
        assert_eq!(total, 6, "{adapter}: past the end still counts the world");
    }

    // Filtered: the total is the filter's world, not the page and not
    // the store.
    let trains = JobFilter {
        kind: Some("pr-train".into()),
        ..Default::default()
    };
    let (page, total) = repo.list_jobs(&trains, 1, 0).await.expect("list");
    assert_eq!(titles(page), ["late"], "{adapter}");
    assert_eq!(total, 3, "{adapter}: the filtered total");
    let (page, _) = repo.list_jobs(&trains, 1, 2).await.expect("list");
    assert_eq!(titles(page), ["oldest-day"], "{adapter}");
}

async fn a_negative_page_limit_is_refused<R: JobsRepository>(repo: &R, adapter: &str) {
    assert!(
        repo.list_jobs(&JobFilter::default(), -1, 0).await.is_err(),
        "{adapter}: a negative limit must fail"
    );
}

async fn a_negative_page_offset_is_refused<R: JobsRepository>(repo: &R, adapter: &str) {
    assert!(
        repo.list_jobs(&JobFilter::default(), 1, -1).await.is_err(),
        "{adapter}: a negative offset must fail"
    );
}
