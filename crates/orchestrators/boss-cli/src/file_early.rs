//! `boss job early <rule> --why '<reason>'` files the packet of an
//! unguarded clock rule before its scheduled firing.
//!
//! It reads the active dispatcher rule and uses
//! `cadence_roster::clock_cadences` to derive its scheduled packet
//! identity. A rule qualifies if its sole action is `jobs.spawn` and
//! its arguments are supported string literals. It files through
//! `job::file_on` and records the rule, version and reason in
//! `opened_early`.
//!
//! A GUARDED rule files early only through the admission its own
//! clock firing uses (review cf3c665f; backlog 66304b06). Its guard
//! must be the open-packet question `cadence_roster::parse_guard`
//! reads, about the very `(kind, subject)` it spawns, and its spawn
//! must pass `if_no_open_subject = true`. Then the clock's `jobs.spawn`
//! and this verb both ask the jobs API for its open-subject fence
//! (`boss_jobs::open_subject`), which asks and admits under one lock:
//! racing, exactly one packet is admitted, and a filing while one is
//! open is refused naming it. Any other guard is a condition this verb
//! cannot hold for the clock, and refuses.
//!
use anyhow::{Context, Result, bail};
use boss_dispatcher::rules::authoring::RuleVersion;
use boss_dispatcher::rules::registry::RawRule;
use boss_dispatcher_handlers::handlers::cadence_roster::{
    Guard, JOBS_SPAWN, clock_cadences, parse_guard, string_literal,
};
use serde_json::{Map, Value, json};

/// The key an early filing records on its packet.
pub(crate) const OPENED_EARLY_KEY: &str = "opened_early";

/// The subject kind `job::envelope` files under. A rule spawning any
/// other kind is refused rather than filed under the wrong one.
const ENVELOPE_SUBJECT_KIND: &str = "custom";

/// What one early filing sends, derived from the rule row alone.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plan {
    pub rule: String,
    pub version: u32,
    pub kind: String,
    pub subject: String,
    pub title: String,
    pub metadata: Map<String, Value>,
    /// Filed under the open-subject fence: the rule's spawn asks for it,
    /// as every guarded rule this verb files must.
    pub fenced: bool,
}

/// Derive the filing from the rule row: pure, so every refusal is
/// pinned without a socket.
pub(crate) fn plan(rule: &RawRule, why: &str) -> Result<Plan> {
    let why = why.trim();
    if why.is_empty() {
        bail!("--why is empty: an early filing records why it could not wait for the clock");
    }
    let name = &rule.name;
    if rule.schedule.is_none() {
        bail!(
            "{name} is an event rule: its packet is caused by the event it reacts to, and \
             filing it early would invent that event. Only a clock rule's packet files early."
        );
    }
    let spawn = match rule.do_steps.as_slice() {
        [only] if only.handler == JOBS_SPAWN => only,
        steps => bail!(
            "{name} runs [{}]: this verb files the packet of a rule whose only step is \
             {JOBS_SPAWN}, because filing the packet alone would run part of any other",
            steps
                .iter()
                .map(|s| s.handler.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let (cadences, skipped) = clock_cadences(std::slice::from_ref(rule));
    let Some(cadence) = cadences.into_iter().next() else {
        bail!(
            "{name} declares no packet identity this verb can read: {:?}",
            skipped.first()
        );
    };
    let literal = |key: &str, src: &str| -> Result<String> {
        string_literal(src).with_context(|| {
            format!(
                "{name}'s {key} = {src} is computed per firing; this verb files only what it \
                 can read literally off the row, and will not guess the rest"
            )
        })
    };
    let mut title = None;
    let mut metadata = Map::new();
    let mut fenced = false;
    let mut args: Vec<_> = spawn.args.iter().collect();
    args.sort();
    for (key, src) in args {
        match key.as_str() {
            // The identity: already read literally by the derivation.
            "kind" | "subject" => {}
            k if k == boss_jobs::open_subject::SPAWN_ARG => {
                fenced = bool_literal(src).with_context(|| {
                    format!(
                        "{name}'s {key} = {src} is not a literal true or false; this verb \
                         files only what it can read literally off the row"
                    )
                })?
            }
            "subject_kind" => {
                let sk = literal(key, src)?;
                if sk != ENVELOPE_SUBJECT_KIND {
                    bail!(
                        "{name} spawns subject_kind {sk:?}; this verb files under \
                         {ENVELOPE_SUBJECT_KIND:?} only, and will not file under the wrong one"
                    );
                }
            }
            "title" => title = Some(literal(key, src)?),
            _ => match key.strip_prefix("metadata.") {
                Some(field) => {
                    metadata.insert(field.to_string(), json!(literal(key, src)?));
                }
                None => bail!(
                    "{name} passes {key} to {JOBS_SPAWN}, which this verb does not file; \
                     it files kind, subject, subject_kind, title and metadata.* only"
                ),
            },
        }
    }
    // A GUARD IS HELD BY THE FENCE OR NOT AT ALL (backlog 66304b06).
    // The only guard the open-subject fence can hold for the clock is
    // the open-packet question about this rule's own packet, and only
    // when the rule's own firing asks the fence too: otherwise the
    // clock still admits on its read alone, beside this filing.
    if let Some(when) = &rule.when {
        match parse_guard(when) {
            Guard::OpenPacket { kind, subject, .. }
                if kind == cadence.kind && subject == cadence.subject =>
            {
                if !fenced {
                    bail!(
                        "{name}'s guard {when:?} is read apart from its admission, and its \
                         {JOBS_SPAWN} does not pass {} = true, so its clock firing would not \
                         share the open-subject fence with an early filing; refusing to file \
                         beside it",
                        boss_jobs::open_subject::SPAWN_ARG
                    );
                }
            }
            Guard::OpenPacket { kind, subject, .. } => bail!(
                "{name}'s guard {when:?} asks about an open {kind} packet for {subject}, not \
                 the {} packet for {} it files; the fence holds only a packet's own subject",
                cadence.kind,
                cadence.subject
            ),
            Guard::Unreadable(_) => bail!(
                "{name}'s guard {when:?} is a condition the open-subject fence cannot hold; \
                 filing early would skip it"
            ),
        }
    }
    if !spawn.args.contains_key("subject_kind") {
        bail!("{name} names no subject_kind, so its own firing would be refused");
    }
    let title = title.with_context(|| {
        format!("{name} names no title; an early filing carries the rule's own, never a guess")
    })?;
    // Review 20c63813: jobs.spawn substitutes only the empty string.
    // Whitespace is a title to that handler, so do not trim it here.
    let title = if title.is_empty() {
        format!("Auto-spawn from rule {name}")
    } else {
        title
    };
    if metadata.contains_key(OPENED_EARLY_KEY) {
        bail!("{name} already sets metadata.{OPENED_EARLY_KEY}, the key this verb records");
    }
    metadata.insert(
        OPENED_EARLY_KEY.to_string(),
        json!({ "rule": name, "version": rule.version, "why": why }),
    );
    Ok(Plan {
        rule: name.clone(),
        version: rule.version,
        kind: cadence.kind,
        subject: cadence.subject,
        title,
        metadata,
        fenced,
    })
}

/// A rule arg's DSL source read as the dispatcher reads a literal bool.
fn bool_literal(src: &str) -> Option<bool> {
    use boss_dispatcher::rules::expr::{Expr, Value as DslValue, parse};
    match parse(src) {
        Ok(Expr::Literal(DslValue::Bool(b))) => Some(b),
        _ => None,
    }
}

/// The one ACTIVE row of a rule, out of its versions as the dispatcher
/// serves them.
pub(crate) fn active_row(rule: &str, versions: Value) -> Result<RawRule> {
    let rows: Vec<RuleVersion> = serde_json::from_value(versions)
        .with_context(|| format!("the dispatcher's versions of {rule} did not parse"))?;
    let active: Vec<&RuleVersion> = rows.iter().filter(|r| r.status == "active").collect();
    match active.as_slice() {
        [row] => Ok(row.to_raw()),
        [] => bail!(
            "{rule} has no active version in the dispatcher's registry ({} row(s) read), \
             so the clock fires nothing to file early",
            rows.len()
        ),
        many => bail!(
            "{rule} has {} active versions; refusing to choose",
            many.len()
        ),
    }
}

/// The verb on explicit wires: `jobs` is the system of record, `rules`
/// the dispatcher's registry. Answers the report it prints.
pub(crate) async fn early_on(
    jobs: &crate::steps::Wire,
    rules: &crate::steps::Wire,
    rule: &str,
    why: &str,
) -> Result<String> {
    let encoded = percent_encoding::utf8_percent_encode(rule, percent_encoding::NON_ALPHANUMERIC);
    let versions = rules
        .call(
            reqwest::Method::GET,
            &format!("/api/dispatcher/rules/{encoded}/versions"),
            None,
        )
        .await?
        .with_context(|| format!("the dispatcher returned no versions of {rule}"))?;
    let plan = plan(&active_row(rule, versions)?, why)?;
    let filing = crate::job::Filing {
        kind: &plan.kind,
        title: &plan.title,
        priority: None,
        subject_id: Some(&plan.subject),
        channel: None,
        metadata: Some(Value::Object(plan.metadata.clone())),
    };
    let origin = crate::job::Origin {
        source: None,
        area: None,
        defect_class: None,
        not_duplicate: Default::default(),
    };
    if plan.fenced {
        let report = crate::job::file_admitted_on(
            jobs,
            filing,
            origin,
            crate::job::Admission::IfNoOpenSubject,
        )
        .await?;
        return Ok(format!(
            "{report}\n  filed early from rule {} v{} under the open-subject fence its clock \
             firing shares: while this packet is open, that firing files nothing",
            plan.rule, plan.version
        ));
    }
    let report = crate::job::file_on(jobs, filing, origin).await?;
    Ok(format!(
        "{report}\n  filed early from rule {} v{}: it fires unguarded, so its next firing files beside this one",
        plan.rule, plan.version
    ))
}

/// `boss job early`: the live system of record and the dispatcher on
/// the same host, signed as the caller.
pub async fn run(rule: &str, why: &str) -> Result<()> {
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let rules = crate::steps::Wire::at(
        crate::tenant_publish::service_on_door(&base, "dispatcher")?,
        crate::identity::caller(),
    )?;
    let jobs = crate::steps::Wire::at(base, crate::identity::caller())?;
    println!("{}", early_on(&jobs, &rules, rule, why).await?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAILY: &str = "publish-to-github-daily";

    /// The SHIPPED rule, read from its file: the case that asked for
    /// the verb is held to the row that actually fires.
    fn shipped() -> RawRule {
        let path = boss_testing::repo_root().join(format!("infra/dispatcher/rules/{DAILY}.toml"));
        let src = std::fs::read_to_string(&path).expect("the shipped rule file");
        boss_dispatcher::rules::registry::parse_raw(&src)
            .expect("the shipped rule parses")
            .rules
            .into_iter()
            .next()
            .expect("one rule")
    }

    /// The shipped rule with no guard and no fence: an ordinary clock
    /// rule, filed through ordinary admission.
    fn unguarded_fixture() -> RawRule {
        let mut rule = shipped();
        rule.name = "unguarded-clock-fixture".into();
        rule.when = None;
        rule.do_steps[0]
            .args
            .remove(boss_jobs::open_subject::SPAWN_ARG);
        rule
    }

    fn with_args(
        mut rule: RawRule,
        edit: impl FnOnce(&mut std::collections::HashMap<String, String>),
    ) -> RawRule {
        edit(&mut rule.do_steps[0].args);
        rule
    }

    /// Backlog 66304b06: the shipped daily publish files early, under
    /// the fence its own clock firing asks for.
    #[test]
    fn the_guarded_daily_publish_plans_a_fenced_filing() {
        let p = plan(&shipped(), "local validation fixture").expect("guarded rule plans");
        assert!(p.fenced, "a guarded rule files under the fence: {p:?}");
        assert_eq!(p.kind, "publish-to-github");
        assert_eq!(p.subject, "github-mirror");
        assert!(!p.metadata.contains_key(boss_jobs::open_subject::SPAWN_ARG));
    }

    /// A guard whose clock firing does NOT ask the fence would still
    /// admit on its read alone, beside an early filing.
    #[test]
    fn a_guard_without_the_fence_on_its_own_firing_is_refused() {
        let r = with_args(shipped(), |a| {
            a.insert(boss_jobs::open_subject::SPAWN_ARG.into(), "false".into());
        });
        let err = plan(&r, "x").expect_err("unfenced firing");
        assert!(format!("{err}").contains("open-subject fence"), "{err}");
        let mut r = shipped();
        r.do_steps[0]
            .args
            .remove(boss_jobs::open_subject::SPAWN_ARG);
        assert!(plan(&r, "x").is_err(), "no fence arg at all");
    }

    /// The fence holds a packet's OWN subject; a guard about another
    /// one is a condition it cannot hold.
    #[test]
    fn a_guard_about_another_subject_is_refused() {
        let mut r = shipped();
        r.when = Some(r#"NOT open_publish_exists("another-mirror")"#.into());
        let err = plan(&r, "x").expect_err("another subject");
        assert!(format!("{err}").contains("another-mirror"), "{err}");
    }

    #[test]
    fn a_fence_arg_that_is_not_a_literal_bool_is_refused() {
        let r = with_args(shipped(), |a| {
            a.insert(boss_jobs::open_subject::SPAWN_ARG.into(), "\"true\"".into());
        });
        assert!(plan(&r, "x").is_err());
    }

    #[test]
    fn an_unguarded_rule_uses_its_own_packet_fields() {
        let rule = unguarded_fixture();
        let p = plan(&rule, "local validation fixture").expect("plans");
        assert_eq!(p.kind, "publish-to-github");
        assert_eq!(p.subject, "github-mirror");
        assert_eq!(p.title, "Publish to the public GitHub mirror");
        assert_eq!(p.metadata["target"], "origin/main");
        assert_eq!(p.metadata["area"], "platform");
        assert_eq!(
            p.metadata[OPENED_EARLY_KEY],
            json!({"rule": rule.name, "version": p.version, "why": "local validation fixture"})
        );
    }

    #[test]
    fn an_empty_why_is_refused() {
        let err = plan(&shipped(), "  ").expect_err("no reason");
        assert!(format!("{err}").contains("--why"), "{err}");
    }

    #[test]
    fn an_event_rule_is_refused_by_name() {
        let mut r = shipped();
        r.schedule = None;
        r.on_event = Some("jobs.job.closed".into());
        let err = plan(&r, "x").expect_err("event rule");
        assert!(format!("{err}").contains("event rule"), "{err}");
    }

    #[test]
    fn a_rule_that_runs_more_than_its_spawn_is_refused() {
        let mut r = shipped();
        let mut other = r.do_steps[0].clone();
        other.handler = "ops.request".into();
        r.do_steps.push(other);
        let err = plan(&r, "x").expect_err("two steps");
        assert!(format!("{err}").contains("ops.request"), "{err}");
    }

    #[test]
    fn a_guard_it_cannot_ask_is_refused_never_skipped() {
        let mut r = shipped();
        r.when = Some("metadata.x = \"y\"".into());
        let err = plan(&r, "x").expect_err("unreadable guard");
        assert!(format!("{err}").contains("cannot hold"), "{err}");
    }

    #[test]
    fn a_computed_arg_is_refused_never_guessed() {
        let r = with_args(unguarded_fixture(), |a| {
            a.insert("metadata.day".into(), "_day".into());
        });
        let err = plan(&r, "x").expect_err("computed");
        assert!(format!("{err}").contains("metadata.day"), "{err}");
    }

    #[test]
    fn another_subject_kind_or_an_unknown_arg_is_refused() {
        let r = with_args(unguarded_fixture(), |a| {
            a.insert("subject_kind".into(), "\"asset\"".into());
        });
        assert!(format!("{}", plan(&r, "x").expect_err("kind")).contains("asset"));
        let r = with_args(unguarded_fixture(), |a| {
            a.insert("parent_step_id".into(), "\"s\"".into());
        });
        assert!(format!("{}", plan(&r, "x").expect_err("arg")).contains("parent_step_id"));
    }

    /// What the dispatcher's own parser makes of one arg's source: the
    /// clock evaluates THIS, so an early filing must carry it too.
    fn as_the_dispatcher_reads(src: &str) -> String {
        use boss_dispatcher::rules::expr::{Expr, Value as DslValue, parse};
        match parse(src) {
            Ok(Expr::Literal(DslValue::String(s))) => s,
            other => panic!("{src} is not a string literal to the DSL: {other:?}"),
        }
    }

    /// An arg is DSL source and the dispatcher decodes its escapes
    /// (boss-expr's parse_string). Review 2cc8b1cd measured the early
    /// filing carrying a backslash and an `n` where the clock's packet
    /// carries a newline: the same rule, two different packets.
    #[test]
    fn an_escaped_title_or_metadata_files_as_the_clock_would_file_it() {
        let note = r#""line\nnext""#;
        let title = r#""Publish\tnow""#;
        let r = with_args(unguarded_fixture(), |a| {
            a.insert("metadata.note".into(), note.into());
            a.insert("title".into(), title.into());
        });
        let p = plan(&r, "x").expect("plans");
        assert_eq!(as_the_dispatcher_reads(note), "line\nnext");
        assert_eq!(p.metadata["note"], json!(as_the_dispatcher_reads(note)));
        assert_eq!(p.title, as_the_dispatcher_reads(title));
    }

    #[test]
    fn an_escaped_identity_reads_as_the_clock_reads_it() {
        let subject = r#""github\-mirror""#;
        let r = with_args(unguarded_fixture(), |a| {
            a.insert("subject".into(), subject.into());
        });
        let p = plan(&r, "x").expect("plans");
        assert_eq!(p.subject, as_the_dispatcher_reads(subject));
        assert_eq!(p.subject, "github-mirror");
    }

    /// Review 20c63813: a literal empty title makes jobs.spawn choose
    /// its automatic title. Compare with the REAL handler's POST, not
    /// another copy of that choice. Whitespace is nonempty to the
    /// handler and must survive without trimming.
    #[tokio::test]
    async fn literal_titles_match_the_real_spawn_including_empty_and_whitespace() {
        use boss_dispatcher::rules::expr::{Expr, parse};
        use boss_dispatcher::rules::handler::{Handler, InvocationContext};
        use std::sync::{Arc, Mutex};

        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let capture = seen.clone();
        let app = axum::Router::new().route(
            "/api/jobs",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let capture = capture.clone();
                async move {
                    capture.lock().unwrap().push(body);
                    axum::Json(json!({"id": "fixture"}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let handler = boss_dispatcher::rules::jobs_spawn::JobsSpawn::new(format!("http://{addr}"));

        for title in ["", " \t\n", "  Publish now  "] {
            let r = with_args(unguarded_fixture(), |a| {
                a.insert("title".into(), serde_json::to_string(title).unwrap());
            });
            boss_dispatcher::rules::registry::Rule::from_raw(r.clone()).expect("valid rule");
            let p = plan(&r, "local contract fixture").expect("literal title");
            let args = r.do_steps[0]
                .args
                .iter()
                .map(|(key, src)| match parse(src).unwrap() {
                    Expr::Literal(v) => (key.clone(), v),
                    _ => panic!("fixture args are literals"),
                })
                .collect::<Vec<_>>();
            let ctx = InvocationContext {
                rule_name: r.name.clone(),
                triggering_event_id: "fixture".into(),
                triggering_topic: "fixture".into(),
                event_payload: json!({}),
                event_timestamp: None,
            };
            handler.invoke(&args, &ctx).await.expect("loopback POST");
            let body = seen.lock().unwrap().last().unwrap().clone();
            if title.is_empty() {
                assert_eq!(body["title"], format!("Auto-spawn from rule {}", r.name));
            } else {
                assert_eq!(body["title"], title, "the handler does not trim");
            }
            assert_eq!(json!(p.title), body["title"], "early title for {title:?}");
        }
        server.abort();
    }

    #[test]
    fn only_the_one_active_row_is_read() {
        let row = |version: i32, status: &str| {
            json!({"name": DAILY, "version": version, "status": status,
                   "schedule": {"cadence": "daily", "anchor_date": "2026-08-15"},
                   "when": null, "do": [], "delay": null, "created_by": null,
                   "published_by": null, "retired_by": null,
                   "created_at": "2026-09-16T23:54:53Z"})
        };
        let raw = active_row(DAILY, json!([row(1, "retired"), row(2, "active")])).expect("one");
        assert_eq!(raw.version, 2);
        assert!(active_row(DAILY, json!([row(1, "retired")])).is_err());
        assert!(active_row(DAILY, json!([row(1, "active"), row(2, "active")])).is_err());
    }

    // ------------------------------------------------------------------
    // The whole verb, through the REAL jobs router and admission (the
    // `job::file_on` harness) and a dispatcher serving the shipped row.
    // ------------------------------------------------------------------
    mod through_the_router {
        use boss_jobs::{InMemoryJobs, JobFilter, JobsRepository};
        use serde_json::json;

        use super::super::{OPENED_EARLY_KEY, early_on};
        use super::{DAILY, RawRule, shipped, unguarded_fixture};
        use crate::job::tests::filing_meets_admission::{AGENT, serve, wire};

        /// The dispatcher's versions answer, with a retired v1 beside
        /// the active row.
        async fn dispatcher(raw: RawRule) -> String {
            let active = json!({
                "name": raw.name, "version": raw.version, "status": "active",
                "schedule": raw.schedule, "when": raw.when, "do": raw.do_steps,
                "delay": null, "created_by": null, "published_by": null,
                "retired_by": null, "created_at": "2026-09-16T23:54:54Z",
            });
            let mut retired = active.clone();
            retired["version"] = json!(1);
            retired["status"] = json!("retired");
            retired["when"] = json!(null);
            let body = json!([retired, active]);
            let app = axum::Router::new().route(
                "/api/dispatcher/rules/{name}/versions",
                axum::routing::get(move || {
                    let body = body.clone();
                    async move { axum::Json(body) }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            format!("http://{addr}")
        }

        async fn seed_closed_publish(jobs: &InMemoryJobs) {
            let mut job = boss_core::job::Job::new(
                "publish-to-github",
                boss_core::job::Subject::new("custom", "github-mirror"),
                "Publish to the public GitHub mirror",
                AGENT,
                boss_core::job::Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 11, 18).expect("a date"),
            );
            job.status = boss_core::job::JobStatus::Closed;
            let stamp = boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::Automation("test".into()),
            );
            let _admitted = jobs
                .create_job_with_steps_at(&job, &[], stamp.timestamp, &[], &[])
                .await
                .expect("seeded");
        }

        async fn publishes(jobs: &InMemoryJobs) -> Vec<boss_core::job::Job> {
            let filter = JobFilter {
                kind: Some("publish-to-github".into()),
                ..JobFilter::default()
            };
            jobs.list_jobs(&filter, 50, 0).await.unwrap().0
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn an_unguarded_rule_files_through_ordinary_admission() {
            let (base, jobs) = serve().await;
            let raw = unguarded_fixture();
            let name = raw.name.clone();
            let rules = wire(dispatcher(raw).await);
            let report = early_on(&wire(base), &rules, &name, "local admission fixture")
                .await
                .expect("filed");
            assert!(
                report.contains(&format!("filed early from rule {name}")),
                "{report}"
            );
            let open: Vec<_> = publishes(&jobs)
                .await
                .into_iter()
                .filter(|j| j.status == boss_core::job::JobStatus::Open)
                .collect();
            assert_eq!(open.len(), 1, "one new packet");
            let md = &open[0].metadata;
            assert_eq!(md["target"], "origin/main", "{md}");
            assert_eq!(md["area"], "platform", "{md}");
            assert_eq!(md["opened_by"], AGENT, "admission names the filer: {md}");
            assert_eq!(md[OPENED_EARLY_KEY]["rule"], name, "{md}");
            assert_eq!(open[0].title, "Publish to the public GitHub mirror");
        }

        fn open(all: Vec<boss_core::job::Job>) -> Vec<boss_core::job::Job> {
            all.into_iter()
                .filter(|j| j.status == boss_core::job::JobStatus::Open)
                .collect()
        }

        /// The clock's own firing of the SHIPPED rule, through the
        /// real `jobs.spawn` handler, with its args as the dispatcher
        /// evaluates them.
        async fn clock_fires(base: &str) -> Result<(), String> {
            use boss_dispatcher::rules::expr::{Expr, parse};
            use boss_dispatcher::rules::handler::{Handler, InvocationContext};
            let rule = shipped();
            let args = rule.do_steps[0]
                .args
                .iter()
                .map(|(key, src)| match parse(src).unwrap() {
                    Expr::Literal(v) => (key.clone(), v),
                    _ => panic!("the shipped args are literals"),
                })
                .collect::<Vec<_>>();
            let ctx = InvocationContext {
                rule_name: rule.name.clone(),
                triggering_event_id: "clock".into(),
                triggering_topic: "schedule".into(),
                event_payload: json!({}),
                event_timestamp: None,
            };
            boss_dispatcher::rules::jobs_spawn::JobsSpawn::new(base)
                .invoke(&args, &ctx)
                .await
                .map_err(|e| e.to_string())
        }

        /// Backlog 66304b06, the finish line's live probe in miniature:
        /// with no open publish packet the early filing files one (a
        /// CLOSED one does not occupy), and repeated it is refused
        /// naming the open packet, writing nothing.
        #[tokio::test(flavor = "multi_thread")]
        async fn the_daily_publish_files_early_once_and_then_refuses_naming_the_open_packet() {
            let (base, jobs) = serve().await;
            let rules = wire(dispatcher(shipped()).await);
            seed_closed_publish(&jobs).await;
            let report = early_on(&wire(base.clone()), &rules, DAILY, "red PR closed")
                .await
                .expect("files once");
            assert!(report.contains("open-subject fence"), "{report}");
            let first = open(publishes(&jobs).await);
            assert_eq!(first.len(), 1, "one open packet");
            assert_eq!(first[0].metadata[OPENED_EARLY_KEY]["rule"], DAILY);

            let err = early_on(&wire(base.clone()), &rules, DAILY, "again")
                .await
                .expect_err("a second early filing while one is open");
            let message = format!("{err:#}");
            assert!(message.contains("refused"), "{message}");
            assert!(message.contains(&first[0].id.to_string()), "{message}");
            assert_eq!(publishes(&jobs).await.len(), 2, "nothing more was written");

            // The clock's own firing is suppressed by the same fence, Ok
            // and nothing written, as its guard would have suppressed it.
            clock_fires(&base).await.expect("suppressed, not an error");
            assert_eq!(publishes(&jobs).await.len(), 2, "the clock wrote nothing");
        }

        /// The finish line's race: early filings and the clock's
        /// scheduled firing of publish-to-github-daily, all at once,
        /// admit EXACTLY ONE open packet for github-mirror. Every loser
        /// is refused (early) or suppressed (clock), never a second
        /// packet. Run over many rounds so the interleaving varies.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn an_early_filing_racing_the_clock_admits_exactly_one_publish() {
            for round in 0..12 {
                let (base, jobs) = serve().await;
                let rules = dispatcher(shipped()).await;
                let early = (0..3).map(|n| {
                    let (base, rules) = (base.clone(), rules.clone());
                    tokio::spawn(async move {
                        early_on(&wire(base), &wire(rules), DAILY, &format!("race {n}"))
                            .await
                            .is_ok()
                    })
                });
                let early: Vec<_> = early.collect();
                let clock = {
                    let base = base.clone();
                    tokio::spawn(async move { clock_fires(&base).await })
                };
                let mut filed = 0;
                for e in early {
                    filed += usize::from(e.await.unwrap());
                }
                clock
                    .await
                    .unwrap()
                    .expect("the clock is admitted or suppressed");
                let open = open(publishes(&jobs).await);
                assert_eq!(
                    open.len(),
                    1,
                    "round {round}: exactly one open publish packet"
                );
                assert!(
                    filed <= 1,
                    "round {round}: {filed} early filings reported filed"
                );
                assert_eq!(
                    publishes(&jobs).await.len(),
                    1,
                    "round {round}: no other packet was written"
                );
            }
        }

        /// The HTTP create route itself is fenced for this protocol: a
        /// hand `boss job file` of publish-to-github while one is open is
        /// refused, because the Workflow row declares one open packet
        /// per subject (`open_per_subject = "one"`).
        #[tokio::test(flavor = "multi_thread")]
        async fn a_hand_filing_beside_an_open_publish_is_refused_by_the_protocol() {
            let (base, jobs) = serve().await;
            let rules = wire(dispatcher(shipped()).await);
            early_on(&wire(base.clone()), &rules, DAILY, "first")
                .await
                .expect("files");
            let filing = crate::job::Filing {
                kind: "publish-to-github",
                title: "Publish to the public GitHub mirror",
                priority: None,
                subject_id: Some("github-mirror"),
                channel: None,
                metadata: Some(json!({"target": "origin/main", "area": "platform"})),
            };
            let origin = crate::job::Origin {
                source: None,
                area: None,
                defect_class: None,
                not_duplicate: Default::default(),
            };
            let err = crate::job::file_on(&wire(base), filing, origin)
                .await
                .expect_err("a second open publish packet");
            assert!(
                format!("{err:#}").contains(boss_jobs::open_subject::OCCUPIED),
                "{err:#}"
            );
            assert_eq!(open(publishes(&jobs).await).len(), 1);
        }
    }
}
