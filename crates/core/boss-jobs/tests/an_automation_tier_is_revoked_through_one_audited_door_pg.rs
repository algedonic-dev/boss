//! One audited door records or revokes an automation row's read tier
//! (backlog fdc9901d, design 308ccde1, David 2026-11-14) — the half the
//! in-memory door tests cannot prove: that against a real database the
//! revoke writes `access_tier` and no other column of the one row, in ONE
//! transaction with its `automation.tier.revoked` fact on the outbox,
//! that the fact's kind is declared in `event_kinds`, that a refused
//! request — a no-op, a record, an unknown id — leaves the row and the
//! outbox exactly as they were, and that a reader resolved before the
//! revoke stops on its next ask. And the RECORD half (design 308ccde1
//! Q1): a record lands only on the platform owner's passkey approval,
//! read from a record-an-automation-tier packet and spent once; an
//! unapproved, altered or reused approval writes and states nothing.
//!
//! Until this door the only writer of the column was the platform seed's
//! insert-if-absent, so changing a held row's tier was hand SQL that
//! stated no event.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::actor::ActorId;
use boss_core::publisher::EventStamp;
use boss_jobs::agents::http::{AgentsApiState, router};
use boss_jobs::agents::{
    AgentsRegistry, AutomationActor, PgAgents, RecordedTier, reresolve_recorded_reader,
    resolve_recorded_reader,
};
use boss_policy_client::{AccessTier, User};
use boss_testing::TestDb;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn owner() -> String {
    serde_json::to_string(&User {
        id: "emp-david".into(),
        role: "platform-admin".into(),
        access_tier: AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: None,
    })
    .unwrap()
}

async fn post(pool: &sqlx::PgPool, id: &str, body: Value) -> (StatusCode, String) {
    let app = router(AgentsApiState {
        registry: Arc::new(PgAgents::new(pool.clone())) as Arc<dyn AgentsRegistry>,
        classes: None,
        departments: None,
        pools: None,
        stations: None,
    });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/automations/{id}/tier"))
                .header("content-type", "application/json")
                .header("x-boss-user", owner())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn tier_facts(pool: &sqlx::PgPool) -> Vec<(String, Value)> {
    sqlx::query_as(
        "SELECT kind, payload FROM event_outbox WHERE kind LIKE 'automation.tier.%' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoke_is_one_column_one_transaction_one_declared_fact() {
    let db = TestDb::new().await;
    let pg = PgAgents::new(db.pool.clone());
    let observer = AutomationActor {
        id: "automation:movement-observer".into(),
        role: "audit-readonly".into(),
        description: "the movement observer".into(),
        signs_for: None,
        access_tier: Some(RecordedTier::Auditor),
        station: None,
    };
    let untiered = AutomationActor {
        id: "automation:gate-runner".into(),
        access_tier: None,
        ..observer.clone()
    };
    pg.declare_automations(
        &[observer.clone(), untiered.clone()],
        &EventStamp::new("jobs", ActorId::Automation("platform-workflow-seed".into())),
    )
    .await
    .unwrap();
    let reader = resolve_recorded_reader(&pg, "automation:movement-observer")
        .await
        .expect("the observer reads at its recorded tier");

    // Both kinds the design names are declared rows of the registry.
    for kind in ["automation.tier.recorded", "automation.tier.revoked"] {
        let declared: i64 =
            sqlx::query_scalar("SELECT count(*) FROM event_kinds WHERE kind_pattern = $1")
                .bind(kind)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(declared, 1, "{kind} is not a declared event kind");
    }

    // RECORD is a passkey act this door does not judge: nothing lands.
    let (status, body) = post(
        &db.pool,
        "automation:gate-runner",
        json!({"tier": "auditor", "why": "qualify it"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("passkey"), "{body}");
    // An id the registry does not hold.
    let (status, body) = post(
        &db.pool,
        "automation:nobody",
        json!({"tier": null, "why": "narrow it"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // A no-op: the row records no tier to revoke.
    let (status, body) = post(
        &db.pool,
        "automation:gate-runner",
        json!({"tier": null, "why": "narrow it"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        pg.list_automations().await.unwrap(),
        vec![untiered.clone(), observer.clone()],
        "a refused request writes nothing"
    );
    assert!(tier_facts(&db.pool).await.is_empty());

    let (status, body) = post(
        &db.pool,
        "automation:movement-observer",
        json!({"tier": null, "why": "the observer is not qualified yet"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["old"], "auditor", "{answer}");
    assert!(answer["new"].is_null(), "{answer}");
    assert!(answer["row"].get("access_tier").is_none(), "{answer}");

    let after = AutomationActor {
        access_tier: None,
        ..observer.clone()
    };
    assert_eq!(
        pg.list_automations().await.unwrap(),
        vec![untiered, after],
        "only access_tier moved, on only that row"
    );
    let facts = tier_facts(&db.pool).await;
    assert_eq!(facts.len(), 1, "{facts:?}");
    let (kind, p) = &facts[0];
    assert_eq!(kind, "automation.tier.revoked");
    assert_eq!(p["id"], "automation:movement-observer", "{p}");
    assert_eq!(p["old"], "auditor", "{p}");
    assert!(p["new"].is_null(), "{p}");
    assert_eq!(p["actor"], "emp-david", "{p}");
    assert_eq!(p["why"], "the observer is not qualified yet", "{p}");

    let why = reresolve_recorded_reader(&pg, &reader).await.unwrap_err();
    assert!(why.contains("records no access tier"), "{why}");
}

// -- RECORD: the owner's passkey approval, judged and spent once ----------
//
// Design 308ccde1 Q1: recording grants read authority, so the door
// records only on a record-an-automation-tier packet whose approve step
// the platform owner's passkey signed over the row, its old tier and its
// new tier — read from the RECORD in the write's own transaction, never
// from the request — and spends it there.

const APPROVE_TITLE: &str =
    "Approve recording access tier auditor on automation:movement-observer (now none)";

fn plan(decision: &str) -> Value {
    json!({
        "automation_id": "automation:movement-observer",
        "old_tier": "none",
        "new_tier": "auditor",
        "why": "qualify the movement observer",
        "decision": decision,
    })
}

/// A presence stamp as the website's ceremony writes it: by `by`, over
/// `shape`, carrying its nonce.
fn presence_stamp(by: &str, shape: &str) -> Value {
    json!([{
        "authority_id": by,
        "role": "platform-admin",
        "stamped_at": "2026-11-28T12:00:00Z",
        "shape_hash": shape,
        "assurance": "presence",
        "presence_nonce": "nonce-1",
    }])
}

/// File an approval packet on the TestDb: its approve step `status`,
/// carrying `metadata` and `sign_offs` exactly as given.
async fn approval_packet(
    pool: &sqlx::PgPool,
    kind: &str,
    status: &str,
    metadata: &Value,
    sign_offs: &Value,
) -> uuid::Uuid {
    let job = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, priority, \
         opened_on, closed_on) VALUES ($1, $2, 'custom', 'automation:movement-observer', \
         'Record auditor on automation:movement-observer', 'emp-david', 'closed', 'standard', \
         CURRENT_DATE, CURRENT_DATE)",
    )
    .bind(job)
    .bind(kind)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO steps (id, job_id, kind, title, status, spec_slug, assurance_required, \
         sign_offs_required, sign_offs, metadata) VALUES ($1, $2, 'sign-off', $3, $4, 'approve', \
         'presence', '[\"platform-admin\"]'::jsonb, $5, $6)",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(job)
    .bind(APPROVE_TITLE)
    .bind(status)
    .bind(sign_offs)
    .bind(metadata)
    .execute(pool)
    .await
    .unwrap();
    job
}

/// The owner's real approval: approve completed `approved`, stamped by
/// emp-david with a passkey over the step's own shape.
async fn signed_approval(pool: &sqlx::PgPool) -> uuid::Uuid {
    let metadata = plan("approved");
    let shape = boss_core::job::step_shape_hash(APPROVE_TITLE, &metadata);
    approval_packet(
        pool,
        "record-an-automation-tier",
        "completed",
        &metadata,
        &presence_stamp("emp-david", &shape),
    )
    .await
}

async fn untiered_observer(pg: &PgAgents) -> AutomationActor {
    let observer = AutomationActor {
        id: "automation:movement-observer".into(),
        role: "audit-readonly".into(),
        description: "the movement observer".into(),
        signs_for: None,
        access_tier: None,
        station: None,
    };
    pg.declare_automations(
        std::slice::from_ref(&observer),
        &EventStamp::new("jobs", ActorId::Automation("platform-workflow-seed".into())),
    )
    .await
    .unwrap();
    observer
}

async fn spent(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM automation_tier_approvals")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_on_the_owners_passkey_approval_is_one_column_one_fact() {
    let db = TestDb::new().await;
    let pg = PgAgents::new(db.pool.clone());
    let observer = untiered_observer(&pg).await;
    let approval = signed_approval(&db.pool).await;

    let (status, body) = post(
        &db.pool,
        "automation:movement-observer",
        json!({
            "tier": "auditor",
            "why": "qualify the movement observer",
            "approval": approval.to_string(),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert!(answer["old"].is_null(), "{answer}");
    assert_eq!(answer["new"], "auditor", "{answer}");
    assert_eq!(answer["approved_by"], "emp-david", "{answer}");
    assert_eq!(answer["row"]["access_tier"], "auditor", "{answer}");

    // Read back through the registry every resolver uses: only
    // access_tier moved, and the row now reads at the Auditor tier.
    assert_eq!(
        pg.list_automations().await.unwrap(),
        vec![AutomationActor {
            access_tier: Some(RecordedTier::Auditor),
            ..observer
        }],
    );
    let reader = resolve_recorded_reader(&pg, "automation:movement-observer")
        .await
        .expect("the observer reads at its recorded tier");
    assert_eq!(reader.access_tier, AccessTier::Auditor);

    let facts = tier_facts(&db.pool).await;
    assert_eq!(facts.len(), 1, "exactly one fact: {facts:?}");
    let (kind, p) = &facts[0];
    assert_eq!(kind, "automation.tier.recorded");
    assert_eq!(p["id"], "automation:movement-observer", "{p}");
    assert!(p["old"].is_null(), "{p}");
    assert_eq!(p["new"], "auditor", "{p}");
    assert_eq!(p["actor"], "emp-david", "{p}");
    assert_eq!(p["why"], "qualify the movement observer", "{p}");
    assert_eq!(p["approval"], approval.to_string(), "{p}");
    assert_eq!(p["approved_by"], "emp-david", "{p}");
    assert_eq!(spent(&db.pool).await, 1, "the approval is spent");

    // The registry's description of the fact no longer says it is not
    // emitted (20261128131127 updates 20261125084500's row).
    let described: String = sqlx::query_scalar(
        "SELECT description FROM event_kinds WHERE kind_pattern = 'automation.tier.recorded'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(!described.contains("Not emitted"), "{described}");
}

/// An unapproved, altered or reused approval writes nothing and states
/// nothing: each refusal leaves the row, the outbox and the spend table
/// exactly as they were.
#[tokio::test(flavor = "multi_thread")]
async fn an_unapproved_or_reused_approval_writes_nothing_and_states_nothing() {
    let db = TestDb::new().await;
    let pg = PgAgents::new(db.pool.clone());
    let observer = untiered_observer(&pg).await;
    let record = |approval: uuid::Uuid| {
        json!({
            "tier": "auditor",
            "why": "qualify the movement observer",
            "approval": approval.to_string(),
        })
    };
    let approved = plan("approved");
    let shape = boss_core::job::step_shape_hash(APPROVE_TITLE, &approved);
    let edited = {
        let mut m = approved.clone();
        m["why"] = json!("edited after the owner signed");
        m
    };
    let unapproved = [
        // A session stamp: no passkey signed it.
        approval_packet(
            &db.pool,
            "record-an-automation-tier",
            "completed",
            &approved,
            &json!([{
                "authority_id": "emp-david", "role": "platform-admin",
                "stamped_at": "2026-11-28T12:00:00Z", "shape_hash": shape,
                "assurance": "session",
            }]),
        )
        .await,
        // An agent's presence stamp: not an approver.
        approval_packet(
            &db.pool,
            "record-an-automation-tier",
            "completed",
            &approved,
            &presence_stamp("agent-claude-b", &shape),
        )
        .await,
        // The plan edited after the ceremony: the stamp signs the old shape.
        approval_packet(
            &db.pool,
            "record-an-automation-tier",
            "completed",
            &edited,
            &presence_stamp("emp-david", &shape),
        )
        .await,
        // Approve not completed yet.
        approval_packet(
            &db.pool,
            "record-an-automation-tier",
            "active",
            &approved,
            &presence_stamp("emp-david", &shape),
        )
        .await,
        // Signed, but another kind of packet.
        approval_packet(
            &db.pool,
            "approval",
            "completed",
            &approved,
            &presence_stamp("emp-david", &shape),
        )
        .await,
        // Names no packet at all.
        uuid::Uuid::new_v4(),
    ];
    for approval in unapproved {
        let (status, body) = post(&db.pool, "automation:movement-observer", record(approval)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{approval}: {body}");
        assert!(body.contains("nothing was written"), "{body}");
    }
    assert_eq!(pg.list_automations().await.unwrap(), vec![observer.clone()]);
    assert!(tier_facts(&db.pool).await.is_empty());
    assert_eq!(spent(&db.pool).await, 0);

    // A real approval, spent once: record, revoke (the row is back where
    // the plan's old tier says), then the SAME approval again.
    let approval = signed_approval(&db.pool).await;
    let (status, body) = post(&db.pool, "automation:movement-observer", record(approval)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = post(
        &db.pool,
        "automation:movement-observer",
        json!({"tier": null, "why": "narrow it again"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let before = tier_facts(&db.pool).await;
    let (status, body) = post(&db.pool, "automation:movement-observer", record(approval)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("already spent"), "{body}");
    assert_eq!(
        pg.list_automations().await.unwrap(),
        vec![observer],
        "a reused approval writes nothing"
    );
    let after = tier_facts(&db.pool).await;
    assert_eq!(after.len(), before.len(), "and states nothing: {after:?}");
    assert_eq!(spent(&db.pool).await, 1);
}

/// A second connection's cancellation of approval packet `id`, uncommitted,
/// holding what the job update transaction holds when it cancels
/// (`update_job_expecting_at`): the job row `FOR UPDATE` and written
/// cancelled, then the step table reserved and every step of the packet
/// `FOR UPDATE`, in that order.
async fn pending_cancellation(
    pool: &sqlx::PgPool,
    id: uuid::Uuid,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT status FROM jobs WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET status = 'cancelled', closed_on = CURRENT_DATE WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("LOCK TABLE steps IN ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM steps WHERE job_id = $1 ORDER BY id FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// Wait until a session on this private database waits on a lock, read
/// from the server rather than from a sleep.
async fn until_a_lock_waits(pool: &sqlx::PgPool) {
    for _ in 0..200 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no session ever waited on the pending cancellation's locks");
}

/// Review 78c70f85 F1, on the door that shares the observer grant's
/// approval reader (`passkey_approval::read_in`): a cancellation that
/// commits while a record is in flight withdraws the approval, so the
/// record that waited on it is refused and writes no tier, no spend and no
/// fact. The packet is open with its approve step completed. Control: a
/// cancellation rolled back leaves the approval standing, and the waiting
/// record lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_committed_cancellation_leaves_no_tier_and_no_spend() {
    for commit in [true, false] {
        let db = TestDb::new().await;
        let pg = PgAgents::new(db.pool.clone());
        let observer = untiered_observer(&pg).await;
        let approval = signed_approval(&db.pool).await;
        sqlx::query("UPDATE jobs SET status = 'open', closed_on = NULL WHERE id = $1")
            .bind(approval)
            .execute(&db.pool)
            .await
            .unwrap();
        let cancellation = pending_cancellation(&db.pool, approval).await;
        let pool = db.pool.clone();
        let record = tokio::spawn(async move {
            post(
                &pool,
                "automation:movement-observer",
                json!({
                    "tier": "auditor",
                    "why": "qualify the movement observer",
                    "approval": approval.to_string(),
                }),
            )
            .await
        });
        until_a_lock_waits(&db.pool).await;
        assert!(
            !record.is_finished(),
            "a record must wait for the cancellation"
        );
        if commit {
            cancellation.commit().await.unwrap();
            let (status, body) = record.await.unwrap();
            assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
            assert!(body.contains("is cancelled"), "{body}");
            assert_eq!(pg.list_automations().await.unwrap(), vec![observer]);
            assert!(tier_facts(&db.pool).await.is_empty());
            assert_eq!(spent(&db.pool).await, 0);
        } else {
            cancellation.rollback().await.unwrap();
            let (status, body) = record.await.unwrap();
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(tier_facts(&db.pool).await.len(), 1);
            assert_eq!(spent(&db.pool).await, 1);
        }
    }
}
