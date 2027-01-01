use std::path::PathBuf;
use std::sync::Arc;

use boss_jobs::JobsRepository;
use boss_jobs::registry::{InMemoryWorkflows, WorkflowRegistry};
use boss_policy_client::{FakePolicyClient, PolicyClient, Scope, controls};

use super::*;

/// One tenant block. `presence` puts a passkey on its sign-off step.
fn block(kind: &str, label: &str, presence: bool, last: &str) -> String {
    let assurance = if presence {
        "assurance_required = \"presence\"\n"
    } else {
        ""
    };
    format!(
        r#"[[workflow]]
kind = "{kind}"
label = "{label}"
category = "finance"
subject_kinds = ["custom"]

[[workflow.step]]
title = "filed"
kind = "task"
ready_when = "true"
fields = [{{ name = "change", field_type = "string", required = true }}]

[[workflow.step]]
title = "approve"
kind = "sign-off"
ready_when = "steps.filed.done"
{assurance}sign_offs_required = ["platform-admin"]
authority_role = "platform-admin"
metadata_defaults = {{ procedure = "Read the change, then decide.", change = "{{metadata.change}}" }}
fields = [{{ name = "decision", field_type = "approved|rejected", required = true }}, {{ name = "change", field_type = "string", required = true }}]

[[workflow.step]]
title = "{last}"
kind = "outcome"
ready_when = "steps.approve.done"
metadata_defaults = {{ outcome_kind = "completed" }}
terminal = {{ outcome = "{last}" }}
"#
    )
}

fn row(text: &str, owner: &str) -> WorkflowSpec {
    boss_jobs::seed_loader::parse_workflows(text, owner, "fixture")
        .expect("the fixture parses")
        .remove(0)
}

/// A tenant checkout holding `text` as its protocols.
fn tenant(name: &str, id: &str, text: &str) -> PathBuf {
    let dir = boss_testing::scratch_dir(&format!("boss-cli-workflow-request-{name}"));
    std::fs::create_dir_all(dir.join("seeds")).unwrap();
    std::fs::write(
        dir.join("tenant.toml"),
        format!("[meta]\ntenant_id = \"{id}\"\n"),
    )
    .unwrap();
    std::fs::write(dir.join(TENANT_ROWS), text).unwrap();
    dir.join(TENANT_ROWS)
}

async fn serve(rows: Vec<WorkflowSpec>) -> (crate::steps::Wire, Arc<boss_jobs::InMemoryJobs>) {
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .with_default_rules()
            .allow(
                "platform-admin",
                controls::READ_WORKFLOW.action(),
                controls::READ_WORKFLOW.resource(),
                Scope::All,
            )
            .build(),
    );
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    for spec in rows {
        kinds.seed(spec).expect("seed a row");
    }
    let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
    let bus = boss_testing::RecordingEventBus::new();
    let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
    let state = boss_jobs::http::JobsApiState {
        stations: Some(Arc::new(boss_jobs::InMemoryStations::new())),
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        ..boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus,
            boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, boss_jobs::http::router(state))
            .await
            .unwrap();
    });
    let named = Some(crate::identity::Caller {
        id: "agent-claude".into(),
        source: crate::identity::Source::Env,
    });
    let wire = crate::steps::Wire::at(format!("http://{addr}"), named).unwrap();
    (wire, jobs)
}

fn request_row() -> WorkflowSpec {
    boss_jobs::registry::seedable_platform_workflows()
        .into_iter()
        .find(|w| w.kind == REQUEST_KIND)
        .expect("publish-a-protocol ships in the platform bundle")
}

#[test]
fn a_block_is_taken_byte_for_byte_without_the_next_ones_comments() {
    let first = block("first", "First", false, "done");
    let second = block("second", "Second", true, "done");
    let text = format!("# The company's own.\n\n{first}\n# ---\n# Second.\n\n{second}");
    assert_eq!(block_of(&text, "first").unwrap(), first);
    assert_eq!(block_of(&text, "second").unwrap(), second);
    let err = block_of(&text, "third").unwrap_err().to_string();
    assert!(
        err.contains("no [[workflow]] block of kind `third`"),
        "{err}"
    );
    let err = block_of(&format!("{text}\n{first}"), "first").unwrap_err();
    assert!(err.to_string().contains("two [[workflow]] blocks"), "{err}");
}

#[test]
fn the_difference_names_the_step_and_a_step_that_is_dropped() {
    let live = row(&block("k", "Old", true, "done"), "acme");
    let next = row(&block("k", "New", false, "closed"), "acme");
    let said = difference(&live, &next).unwrap();
    for needle in [
        "step done: REMOVED",
        "label: live \"Old\" -> row \"New\"",
        "step approve, assurance_required: live \"presence\" -> row null",
        "step closed, title: live (absent) -> row \"closed\"",
    ] {
        assert!(said.contains(needle), "{needle}\n{said}");
    }
}

/// Filed through the real router over the tree's publish-a-protocol row:
/// one packet, carrying the block exactly and every fact on the step the
/// passkey signs.
#[tokio::test(flavor = "multi_thread")]
async fn a_protected_tenant_row_files_one_packet_and_publishes_nothing() {
    let live = row(&block("reopening", "Reopening v1", true, "done"), "acme");
    let next = block("reopening", "Reopening v2", true, "done");
    let other = block("other", "Other", false, "done");
    let path = tenant("files", "acme", &format!("{other}\n# Next.\n{next}"));
    let (wire, jobs) = serve(vec![live, request_row()]).await;

    let out = request_on(&wire, "reopening", &path).await.unwrap();
    assert!(out.contains("filed publish-a-protocol"), "{out}");
    let all = boss_jobs::JobFilter::default();
    let (filed, _) = jobs.list_jobs(&all, 100, 0).await.unwrap();
    assert_eq!(filed.len(), 1, "one packet");
    let md = &filed[0].metadata;
    assert_eq!(md["row_toml"], json!(next));
    assert_eq!(md["spec_sha256"], json!(hex_sha256(next.as_bytes())));
    let steps = jobs.list_steps(&filed[0].id).await.unwrap();
    let step = |slug: &str| {
        steps
            .iter()
            .find(|s| s.spec_slug.as_deref() == Some(slug))
            .unwrap_or_else(|| panic!("the packet has a `{slug}` step"))
    };
    for (key, want) in [
        ("registry", "workflow"),
        ("row_name", "reopening"),
        ("spec_path", TENANT_ROWS),
        ("live_version", "1"),
    ] {
        assert_eq!(step("approve").metadata[key], json!(want), "{key}");
    }
    assert_eq!(step("approve").metadata["spec_sha256"], md["spec_sha256"]);
    // What the rule files the machine publish from.
    assert_eq!(step("publish").metadata["protocol_kind"], "reopening");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_this_road_is_not_for_files_nothing() {
    let v1 = |kind: &str, presence| row(&block(kind, "v1", presence, "done"), "acme");
    let rows = vec![v1("plain", false), v1("guarded", true), request_row()];
    let (wire, jobs) = serve(rows).await;
    let text = [
        block("plain", "v2", false, "done"),
        block("guarded", "v2", true, "done"),
    ]
    .join("\n");
    let ours = tenant("refused", "acme", &text);
    let theirs = tenant("other-tenant", "elsewhere", &text);
    let same = tenant("same", "acme", &block("guarded", "v1", true, "done"));
    let platform = PathBuf::from("infra/platform/workflows/guarded.toml");
    for (kind, path, why) in [
        ("plain", &ours, "asks for no passkey"),
        ("guarded", &theirs, "belongs to `acme`"),
        ("guarded", &same, "already says what the file says"),
        (
            "guarded",
            &platform,
            "is not a tenant's seeds/workflows.toml",
        ),
    ] {
        let err = format!("{:#}", request_on(&wire, kind, path).await.unwrap_err());
        assert!(err.contains(why), "{kind}: {err}");
    }
    let all = boss_jobs::JobFilter::default();
    assert!(jobs.list_jobs(&all, 100, 0).await.unwrap().0.is_empty());
}

/// The path is spelled in the CLI, which files it, and in the script,
/// which holds the signature to it (CLAUDE.md §9a).
#[test]
fn the_publish_script_takes_the_same_path() {
    let script = boss_testing::repo_root().join("infra/gcp/publish-workflow.sh");
    let text = std::fs::read_to_string(script).unwrap();
    assert!(text.contains(&format!("TENANT_ROWS_REL=\"{TENANT_ROWS}\"\n")));
}
