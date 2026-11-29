//! Postgres-backed coverage for the credentials registry.
//!
//! What only a real database can answer: the migrations apply and a
//! FRESH database holds no credential row (backlog ee368d0c: the rows
//! are the instance's declaration, not the platform's); a declaration
//! lands through the port every consumer reads through, keeps a row
//! already there, and leaves one fact per inserted row; the JSON-shape
//! CHECKs refuse the rows they claim to refuse; and the honest-gap
//! posture survives the trip — a fact the declaration cannot verify
//! is declared as marked-unverified, not as a guess.

use boss_core::publisher::EventStamp;
use boss_jobs::credentials::types::{Consumer, CredentialInput, RotationPhase};
use boss_jobs::credentials::{CredentialsError, CredentialsRegistry, PgCredentials};
use boss_testing::TestDb;

#[tokio::test]
async fn a_caller_supplied_event_is_not_a_postgres_reconstruction_door() {
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let before = repo.get("boss-dev-forge-token").await.unwrap().unwrap();
    let event = boss_core::event::Event {
        id: uuid::Uuid::new_v4(),
        timestamp: chrono::Utc::now(),
        source: "jobs".into(),
        kind: RotationPhase::Installed.event_kind().into(),
        payload: serde_json::json!({"credential_id":"boss-dev-forge-token"}),
    };
    assert!(
        repo.restore_rotation(&event).await.is_err(),
        "caller event is not immutable audit membership"
    );
    assert_eq!(
        repo.get("boss-dev-forge-token")
            .await
            .unwrap()
            .unwrap()
            .rotated_at,
        before.rotated_at
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM credential_phase_receipts")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

fn stamp() -> EventStamp {
    EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::Automation(
            "rule:broker-rotates-the-boss-dev-forge-token".into(),
        ),
    )
}

fn seed_stamp() -> EventStamp {
    EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::Automation("tenant-seed".into()),
    )
}

/// The two rows the rotation tests below need, in the shape the
/// instance's `seeds/credentials.toml` declares them: the forge write
/// token the broker rotates, and the broker's root with its scope
/// honestly unverified.
fn declarations() -> Vec<CredentialInput> {
    vec![
        CredentialInput {
            id: "boss-dev-forge-token".into(),
            kind: "forgejo-access-token".into(),
            issuer: "the forge".into(),
            principal: "the operator's forge user".into(),
            scopes: vec!["write:repository".into()],
            storage_location: "k8s Secret boss-dev/boss-dev-forge-token key token".into(),
            consumers: vec![Consumer {
                kind: "secret-mount".into(),
                location: "/etc/boss-train/forge.token in the boss-dev pod".into(),
            }],
            rotation_policy: "on-demand".into(),
            notes: "rotated by the credential broker".into(),
        },
        CredentialInput {
            id: "boss-credential-broker-root".into(),
            kind: "forgejo-access-token".into(),
            issuer: "the forge".into(),
            principal: "the operator's forge user (admin)".into(),
            scopes: vec![],
            storage_location: "k8s Secret boss/boss-credential-broker-root key forgejo-token"
                .into(),
            consumers: vec![Consumer {
                kind: "env".into(),
                location: "dispatcher env BOSS_BROKER_FORGEJO_TOKEN in the boss pod".into(),
            }],
            rotation_policy: "on-demand".into(),
            notes: "scope unverified — audit fills this".into(),
        },
    ]
}

async fn declared(db: &TestDb) -> PgCredentials {
    let repo = PgCredentials::new(db.pool.clone());
    let out = repo
        .publish("acme", &declarations(), &seed_stamp())
        .await
        .expect("the declaration lands");
    assert_eq!((out.received, out.inserted), (2, 2));
    repo
}

/// A fresh database holds NO credential row: the migrations that
/// seeded one operator's ids (202609031700 … 20260917041500) are
/// undone by 20260918063829 where nothing references them, so what an
/// instance reads is what it declared and nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_database_holds_no_credential_until_an_instance_declares_one() {
    let db = TestDb::new().await;
    let repo = PgCredentials::new(db.pool.clone());
    assert!(
        repo.list().await.unwrap().is_empty(),
        "no credential row before any declaration"
    );
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind LIKE 'credential.%'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declaration_lands_readable_through_the_port_ordered_by_id() {
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let rows = repo.list().await.unwrap();
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["boss-credential-broker-root", "boss-dev-forge-token"]);
    for r in &rows {
        assert!(
            r.rotated_at.is_none(),
            "{}: a declaration claims no rotation instant",
            r.id
        );
        assert!(
            r.consumers.as_array().is_some_and(|a| !a.is_empty()),
            "{}: a credential with no recorded consumer is one nobody dares revoke",
            r.id
        );
    }
    // One `credential.declared` per inserted row, staged in the
    // insert's transaction, carrying the declarer and the tenant.
    let facts: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT kind, payload FROM event_outbox WHERE kind = 'credential.declared' ORDER BY payload->>'id'",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0].1["id"], "boss-credential-broker-root");
    assert_eq!(facts[0].1["declared_by"], "automation:tenant-seed");
    assert_eq!(facts[0].1["tenant_id"], "acme");
    assert!(facts[0].1.get("value").is_none());
}

/// The kept-row rule at the adapter: a second declaration of a row the
/// rotation path has since stamped inserts nothing, records nothing,
/// and leaves `rotated_at` exactly as the install wrote it.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_declaration_keeps_a_rotated_row_as_the_rotation_left_it() {
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let s = stamp();
    repo.record_rotation(
        "boss-dev-forge-token",
        RotationPhase::Installed,
        serde_json::json!({ "value_length": 40 }),
        &s,
    )
    .await
    .unwrap();
    let mut again = declarations();
    again[0].notes = "a later declaration with different prose".into();
    let out = repo.publish("acme", &again, &seed_stamp()).await.unwrap();
    assert_eq!((out.received, out.inserted), (2, 0));
    let row = repo.get("boss-dev-forge-token").await.unwrap().unwrap();
    assert_eq!(
        row.rotated_at.map(|t| t.timestamp_micros()),
        Some(s.timestamp.timestamp_micros())
    );
    assert_eq!(row.notes, "rotated by the credential broker");
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = 'credential.declared'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(n, 2, "the second publish records no new fact");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_forge_write_token_row_answers_the_scope_question() {
    // The lookup that used to be an experiment.
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let row = repo.get("boss-dev-forge-token").await.unwrap().unwrap();
    assert_eq!(row.kind, "forgejo-access-token");
    assert_eq!(row.scopes, serde_json::json!(["write:repository"]));
    assert_eq!(
        row.storage_location,
        "k8s Secret boss-dev/boss-dev-forge-token key token"
    );
    assert_eq!(row.rotation_policy, "on-demand");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unverified_scope_is_an_empty_array_with_a_note_not_a_guess() {
    // The broker root is the credential tonight's 403 was about: its
    // scope was never declared beyond "admin". The seed records the
    // gap and points at the audit, rather than inventing a scope
    // string nobody verified.
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let row = repo
        .get("boss-credential-broker-root")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.scopes, serde_json::json!([]));
    assert!(
        row.notes.contains("scope unverified"),
        "the gap must name itself: {}",
        row.notes
    );
    assert!(
        row.notes.contains("audit fills this"),
        "and name what retires it: {}",
        row.notes
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_id_is_none_not_an_error() {
    let db = TestDb::new().await;
    let repo = PgCredentials::new(db.pool.clone());
    assert!(repo.get("no-such-credential").await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn non_array_scopes_and_consumers_are_refused_by_the_schema() {
    let db = TestDb::new().await;
    for (column, value) in [("scopes", "\"write:repository\""), ("consumers", "{}")] {
        let inserted = sqlx::query(&format!(
            "INSERT INTO credentials (id, kind, issuer, principal, {column}, \
             storage_location, rotation_policy) \
             VALUES ('bad-row', 'machine-token', 'x', 'y', '{value}'::jsonb, 'z', 'on-demand')"
        ))
        .execute(&db.pool)
        .await;
        assert!(
            inserted.is_err(),
            "{column} must be a JSON array — a scalar would silently break \
             every reader that iterates it"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_install_stamps_rotated_at_and_lands_one_event() {
    // The rotation door's write, end to end at the adapter: the
    // `credential.installed` event and the `rotated_at` stamp are one
    // transaction, sharing one instant.
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let s = stamp();
    repo.record_rotation(
        "boss-dev-forge-token",
        RotationPhase::Installed,
        serde_json::json!({
            "credential_id": "boss-dev-forge-token",
            "job_id": "7ee101aa-3267-4745-8096-06d07df7e144",
            "value_length": 40,
        }),
        &s,
    )
    .await
    .unwrap();

    let row = repo.get("boss-dev-forge-token").await.unwrap().unwrap();
    // Postgres keeps microseconds; chrono keeps nanoseconds — compare
    // at the storage's own precision.
    assert_eq!(
        row.rotated_at.map(|t| t.timestamp_micros()),
        Some(s.timestamp.timestamp_micros()),
        "the row bind and the event share ONE instant (stamp.timestamp)"
    );

    let (kind, source, payload): (String, String, serde_json::Value) = sqlx::query_as(
        "SELECT kind, source, payload FROM event_outbox WHERE kind LIKE 'credential.%' AND kind <> 'credential.declared'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("exactly one credential.* outbox row beyond the declarations");
    assert_eq!(kind, "credential.installed");
    assert_eq!(
        source, "jobs",
        "the emission path is the jobs service's rotation door — the \
         event_kinds rows declare the source the stamp actually writes"
    );
    assert_eq!(payload["value_length"], 40);
    assert_eq!(
        payload["_actor"],
        "automation:rule:broker-rotates-the-boss-dev-forge-token"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn replaying_one_install_observation_preserves_one_outbox_fact_and_its_original_instant() {
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let evidence = serde_json::json!({
        "observation_id": "917e55fc-f19b-43aa-951f-7d763805b172",
        "host": "forge",
        "last_eight": "fixture1"
    });
    let first = stamp();
    repo.record_rotation(
        "boss-dev-forge-token",
        RotationPhase::Installed,
        evidence.clone(),
        &first,
    )
    .await
    .unwrap();
    let original: (uuid::Uuid, chrono::DateTime<chrono::Utc>, serde_json::Value) = sqlx::query_as(
        "SELECT event_id, timestamp, payload FROM event_outbox WHERE kind = 'credential.installed'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    repo.record_rotation(
        "boss-dev-forge-token",
        RotationPhase::Installed,
        evidence,
        &stamp(),
    )
    .await
    .unwrap();
    let facts: Vec<(uuid::Uuid, chrono::DateTime<chrono::Utc>, serde_json::Value)> = sqlx::query_as(
        "SELECT event_id, timestamp, payload FROM event_outbox WHERE kind = 'credential.installed'",
    ).fetch_all(&db.pool).await.unwrap();
    assert_eq!(
        facts.len(),
        1,
        "replayed observation must preserve one durable outbox fact"
    );
    assert_eq!(facts[0], original);
    assert_eq!(
        repo.get("boss-dev-forge-token")
            .await
            .unwrap()
            .unwrap()
            .rotated_at
            .map(|t| t.timestamp_micros()),
        Some(first.timestamp.timestamp_micros())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_observations_serialize_conflicts_and_outbox_failure_rolls_back_every_fact() {
    use boss_jobs::credentials::receipt::RotationOutcome;
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let evidence = serde_json::json!({"observation_id":"concurrent-original","measured":9.0});
    let (first, second) = (stamp(), stamp());
    let (a, b) = tokio::join!(
        repo.record_rotation(
            "boss-dev-forge-token",
            RotationPhase::Installed,
            evidence.clone(),
            &first
        ),
        repo.record_rotation(
            "boss-dev-forge-token",
            RotationPhase::Installed,
            evidence.clone(),
            &second
        )
    );
    let outcomes = [a.unwrap(), b.unwrap()];
    assert_eq!(
        outcomes
            .iter()
            .filter(|o| matches!(o, RotationOutcome::Recorded { .. }))
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|o| matches!(o, RotationOutcome::Replayed { .. }))
            .count(),
        1
    );
    let original = repo
        .get("boss-dev-forge-token")
        .await
        .unwrap()
        .unwrap()
        .rotated_at;
    let foreign = EventStamp::new("jobs", boss_core::actor::ActorId::automation("different"));
    assert!(matches!(
        repo.record_rotation(
            "boss-dev-forge-token",
            RotationPhase::Installed,
            evidence.clone(),
            &foreign
        )
        .await,
        Err(CredentialsError::ObservationConflict)
    ));
    let changed = serde_json::json!({"observation_id":"concurrent-original","measured":10});
    assert!(matches!(
        repo.record_rotation(
            "boss-dev-forge-token",
            RotationPhase::Installed,
            changed,
            &stamp()
        )
        .await,
        Err(CredentialsError::ObservationConflict)
    ));
    sqlx::raw_sql("CREATE FUNCTION refuse_fixture_outbox() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture outbox unavailable'; END $$; CREATE TRIGGER refuse_fixture_outbox BEFORE INSERT ON event_outbox FOR EACH ROW EXECUTE FUNCTION refuse_fixture_outbox();").execute(&db.pool).await.unwrap();
    assert!(
        repo.record_rotation(
            "boss-dev-forge-token",
            RotationPhase::Installed,
            serde_json::json!({"observation_id":"rolled-back"}),
            &stamp()
        )
        .await
        .is_err()
    );
    assert_eq!(
        repo.get("boss-dev-forge-token")
            .await
            .unwrap()
            .unwrap()
            .rotated_at,
        original
    );
    let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM credential_phase_receipts")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let events: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE kind='credential.installed'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        (receipts, events),
        (1, 1),
        "receipt/state/outbox commit or roll back together"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn actual_owner_rebuild_restores_original_receipts_after_outbox_pruning() {
    use boss_jobs::credentials::{rebuild::rebuild_credentials, receipt::RotationOutcome};
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let evidence =
        serde_json::json!({"observation_id":"restore-actual-owner","measured":[9.0,-0.0]});
    let original = repo
        .record_rotation(
            "boss-dev-forge-token",
            RotationPhase::Installed,
            evidence.clone(),
            &stamp(),
        )
        .await
        .unwrap();
    let RotationOutcome::Recorded { receipt } = original else {
        panic!("fresh original");
    };
    assert!(
        rebuild_credentials(&db.pool).await.is_err(),
        "unrelayed writes must refuse reconstruction"
    );
    sqlx::query("INSERT INTO audit_log(event_id,timestamp,source,kind,payload) SELECT event_id,timestamp,source,kind,payload FROM event_outbox ORDER BY id").execute(&db.pool).await.unwrap();
    sqlx::query("UPDATE event_outbox SET delivered_at=NOW()-INTERVAL '2 days',created_at=NOW()-INTERVAL '2 days'").execute(&db.pool).await.unwrap();
    let pruned = boss_events::outbox::prune_delivered_outbox(
        &db.pool,
        std::time::Duration::from_secs(86400),
        100,
        100,
    )
    .await
    .unwrap();
    assert!(
        pruned.deleted > 0,
        "actual retention prunes delivered originals"
    );
    sqlx::query("INSERT INTO audit_log(event_id,timestamp,source,kind,payload) SELECT event_id,timestamp,source,kind,payload FROM event_outbox ORDER BY id").execute(&db.pool).await.unwrap();
    sqlx::query("UPDATE event_outbox SET delivered_at=NOW()")
        .execute(&db.pool)
        .await
        .unwrap();
    // Model loss of the reconstructible owner projections, not the log.
    sqlx::query("DELETE FROM credential_phase_receipts")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM credentials")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(rebuild_credentials(&db.pool).await.unwrap(), 3);
    assert_eq!(
        rebuild_credentials(&db.pool).await.unwrap(),
        3,
        "repeated reconstruction is identical"
    );
    let replay = repo
        .record_rotation(
            "boss-dev-forge-token",
            RotationPhase::Installed,
            evidence,
            &stamp(),
        )
        .await
        .unwrap();
    assert!(matches!(replay,RotationOutcome::Replayed { receipt: restored } if restored==receipt));
    assert_eq!(
        repo.get("boss-dev-forge-token")
            .await
            .unwrap()
            .unwrap()
            .rotated_at
            .unwrap()
            .timestamp_micros(),
        receipt.timestamp.timestamp_micros()
    );
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE kind='credential.installed'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        count, 0,
        "reconstruction and retry never republish originals"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_mint_leaves_rotated_at_alone() {
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    repo.record_rotation(
        "boss-dev-forge-token",
        RotationPhase::Minted,
        serde_json::json!({ "token_name": "boss-dev-forge-token-7ee101aa" }),
        &stamp(),
    )
    .await
    .unwrap();
    let row = repo.get("boss-dev-forge-token").await.unwrap().unwrap();
    assert!(
        row.rotated_at.is_none(),
        "rotated_at records when the VALUE last changed — the install moment, \
         not the mint"
    );
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = 'credential.minted'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rotation_against_an_unknown_credential_records_nothing() {
    let db = TestDb::new().await;
    let repo = PgCredentials::new(db.pool.clone());
    let err = repo
        .record_rotation(
            "ghost-credential",
            RotationPhase::Installed,
            serde_json::json!({}),
            &stamp(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CredentialsError::UnknownCredential(id) if id == "ghost-credential"));
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind LIKE 'credential.%'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(n, 0, "no event may detach from the row it annotates");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_rotation_phase_kind_is_declared_in_event_kinds() {
    // §9a: the phase → kind mapping lives in Rust
    // (`RotationPhase::event_kind`) and the declarations live in
    // migration 202609031830 — this is the equality test that names
    // the offending entry when the two drift. A kind emitted but
    // undeclared re-arms the audit-integrity warning; a kind declared
    // but never emitted is the maiden rotation's hole in reverse.
    let db = TestDb::new().await;
    let declared: Vec<String> = sqlx::query_scalar(
        "SELECT kind_pattern FROM event_kinds \
         WHERE kind_pattern LIKE 'credential.%' ORDER BY kind_pattern",
    )
    .fetch_all(&db.pool)
    .await
    .expect("read event_kinds");
    let mut expected: Vec<String> = RotationPhase::ALL
        .iter()
        .map(|p| p.event_kind().to_string())
        .chain([
            boss_jobs::credentials::types::CREDENTIAL_DECLARED.to_string(),
            boss_jobs::credentials::types::CREDENTIAL_RETIRED.to_string(),
        ])
        .collect();
    expected.sort();
    assert_eq!(declared, expected);

    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT source FROM event_kinds WHERE kind_pattern LIKE 'credential.%'",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        sources,
        vec!["jobs".to_string()],
        "declared source must be the one the rotation door's stamp writes"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_made_up_rotation_policy_is_refused() {
    let db = TestDb::new().await;
    let inserted = sqlx::query(
        "INSERT INTO credentials (id, kind, issuer, principal, storage_location, \
         rotation_policy) VALUES ('bad-row', 'machine-token', 'x', 'y', 'z', 'whenever')",
    )
    .execute(&db.pool)
    .await;
    assert!(
        inserted.is_err(),
        "rotation_policy is on-demand | scheduled"
    );
}

/// Backlog 2ee29275, S4: a row whose consumer names the deleted
/// `machine_token::attach` door is corrected in place by
/// 20260929231035, run from THE MIGRATION FILE against the row shape
/// the live instance holds (read through GET /api/credentials on
/// 2026-09-29) — the one entry replaced at its position, every other
/// entry and every other row untouched, and a second run a no-op.
#[tokio::test(flavor = "multi_thread")]
async fn a_consumer_naming_the_deleted_attach_door_is_corrected_in_place() {
    const MIGRATION: &str = "infra/postgres/schema/\
        20260929231035-a-credential-row-names-the-stamping-clients-not-attach.sql";
    let sql = std::fs::read_to_string(boss_testing::repo_root().join(MIGRATION))
        .unwrap_or_else(|e| panic!("read {MIGRATION}: {e}"));
    let db = TestDb::new().await;
    let stale = serde_json::json!([
        {"kind": "env", "location": "maintenance CronJobs via secretKeyRef"},
        {"kind": "env", "location": "every service writer via boss_core::machine_token::attach (reads BOSS_MACHINE_TOKEN at process start)", "verified_by": "an operator note"},
        {"kind": "env", "location": "infra/boss-step.sh forwards it when set"}
    ]);
    let other =
        serde_json::json!([{"kind": "secret-mount", "location": "/etc/boss-train/forge.token"}]);
    for (id, consumers) in [("boss-machine-token", &stale), ("a-forge-token", &other)] {
        sqlx::query(
            "INSERT INTO credentials (id, kind, issuer, principal, consumers, \
             storage_location, rotation_policy) \
             VALUES ($1, 'machine-token', 'x', 'y', $2, 'z', 'on-demand')",
        )
        .bind(id)
        .bind(consumers)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let consumers = |id: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT consumers FROM credentials WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    sqlx::raw_sql(&sql).execute(&db.pool).await.unwrap();
    let after = consumers("boss-machine-token").await;
    let rows = after.as_array().unwrap();
    assert_eq!(rows.len(), 3, "{after}");
    assert_eq!(rows[0], stale[0], "the entry before is untouched");
    assert_eq!(rows[2], stale[2], "the entry after is untouched");
    let fixed = rows[1]["location"].as_str().unwrap();
    assert!(!fixed.contains("attach"), "{fixed}");
    assert!(
        fixed.contains("machine_token::Client") && fixed.contains("BOSS_MACHINE_TOKEN_HOSTS"),
        "{fixed}"
    );
    // The review of 54d9a23a: no Service name is stamped by default, so
    // the text must not say so (MEDIUM-1); and a key the entry carried
    // beside kind and location survives the rewrite (LOW-3).
    assert!(!fixed.contains("*.svc.cluster.local"), "{fixed}");
    assert_eq!(rows[1]["kind"], "secret-mount");
    assert_eq!(rows[1]["verified_by"], "an operator note", "{after}");
    assert_eq!(consumers("a-forge-token").await, other);

    // Idempotent: a second run changes nothing.
    sqlx::raw_sql(&sql).execute(&db.pool).await.unwrap();
    assert_eq!(consumers("boss-machine-token").await, after);
}

/// Backlog eb88a82a: a retire through the port stamps `retired_at` and
/// stages ONE `credential.retired` on the outbox in the same
/// transaction; a second retire stages nothing; and after the
/// projection is lost, the rebuild from `audit_log` reproduces the
/// retirement at the fact's own instant — the replay the migration-era
/// retirement could never have.
#[tokio::test(flavor = "multi_thread")]
async fn a_retire_lands_one_fact_and_a_rebuild_reproduces_it() {
    use boss_jobs::credentials::rebuild::rebuild_credentials;
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let s = stamp();
    let done = repo
        .retire("boss-credential-broker-root", "nothing reads it", &s)
        .await
        .unwrap();
    assert!(done.recorded);
    let retired_at = done.row.retired_at.expect("the row reads retired");
    assert_eq!(
        retired_at.timestamp_micros(),
        s.timestamp.timestamp_micros(),
        "the row and the fact share one instant"
    );
    let again = repo
        .retire("boss-credential-broker-root", "again", &stamp())
        .await
        .unwrap();
    assert!(!again.recorded);
    assert_eq!(again.row.retired_at, Some(retired_at));
    let facts: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT kind, payload FROM event_outbox WHERE kind = 'credential.retired' ORDER BY id",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(facts.len(), 1, "one fact per retirement, none for a re-ask");
    assert_eq!(facts[0].1["credential_id"], "boss-credential-broker-root");
    assert_eq!(facts[0].1["reason"], "nothing reads it");
    assert!(matches!(
        repo.retire("ghost", "x", &s).await,
        Err(CredentialsError::UnknownCredential(id)) if id == "ghost"
    ));
    let live = repo.get("boss-dev-forge-token").await.unwrap().unwrap();
    assert_eq!(live.retired_at, None, "only the named row is retired");

    let before = repo.list().await.unwrap();
    sqlx::query("INSERT INTO audit_log(event_id,timestamp,source,kind,payload) SELECT event_id,timestamp,source,kind,payload FROM event_outbox ORDER BY id").execute(&db.pool).await.unwrap();
    sqlx::query("UPDATE event_outbox SET delivered_at=NOW()")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM credentials")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(rebuild_credentials(&db.pool).await.unwrap(), 3);
    assert_eq!(
        repo.list().await.unwrap(),
        before,
        "the rebuild reproduces it"
    );
    assert_eq!(
        rebuild_credentials(&db.pool).await.unwrap(),
        3,
        "a second rebuild is identical"
    );
    assert_eq!(repo.list().await.unwrap(), before);
}

/// The seed door never revives a retired id: a declaration naming it
/// keeps the row retired, leaves no `credential.declared`, and is
/// named in the batch's `kept_retired`.
#[tokio::test(flavor = "multi_thread")]
async fn a_declaration_naming_a_retired_id_keeps_it_retired() {
    let db = TestDb::new().await;
    let repo = declared(&db).await;
    let s = stamp();
    repo.retire("boss-dev-forge-token", "retired", &s)
        .await
        .unwrap();
    let out = repo
        .publish("acme", &declarations(), &seed_stamp())
        .await
        .unwrap();
    assert_eq!((out.received, out.inserted), (2, 0));
    assert_eq!(out.kept_retired, vec!["boss-dev-forge-token".to_string()]);
    let row = repo.get("boss-dev-forge-token").await.unwrap().unwrap();
    assert_eq!(
        row.retired_at.map(|t| t.timestamp_micros()),
        Some(s.timestamp.timestamp_micros())
    );
    let declared: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE kind='credential.declared'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(declared, 2, "the first declaration's two, nothing more");
}

/// The one retirement that predates the door: `dauld-github-token`,
/// in the shape the live instance holds it (the 20260930234959 rewrite
/// applied to a declared row), reads retired at 2026-09-30 after THE
/// MIGRATION FILE runs — and a row whose notes say nothing of the kind
/// stays live, and a second run changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn the_dauld_row_reads_retired_after_the_migration() {
    const RETIRED_BY_PROSE: &str =
        "infra/postgres/schema/20260930234959-the-personal-github-token-is-retired.sql";
    const MIGRATION: &str =
        "infra/postgres/schema/20261121202353-a-retired-credential-has-a-retired-state.sql";
    let read = |path: &str| {
        std::fs::read_to_string(boss_testing::repo_root().join(path))
            .unwrap_or_else(|e| panic!("read {path}: {e}"))
    };
    let db = TestDb::new().await;
    for id in ["dauld-github-token", "a-live-token"] {
        sqlx::query(
            "INSERT INTO credentials (id, kind, issuer, principal, consumers, \
             storage_location, rotation_policy, notes) \
             VALUES ($1, 'github-fine-grained-pat', 'github', 'a person', \
             '[{\"kind\":\"verb\",\"location\":\"boss publish\"}]'::jsonb, \
             'a file on the forge host', 'on-demand', 'minted by hand')",
        )
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    sqlx::raw_sql(&read(RETIRED_BY_PROSE))
        .execute(&db.pool)
        .await
        .unwrap();
    let repo = PgCredentials::new(db.pool.clone());
    assert_eq!(
        repo.get("dauld-github-token")
            .await
            .unwrap()
            .unwrap()
            .retired_at,
        None,
        "before this car the retirement was prose only"
    );
    let sql = read(MIGRATION);
    sqlx::raw_sql(&sql).execute(&db.pool).await.unwrap();
    let dauld = repo.get("dauld-github-token").await.unwrap().unwrap();
    assert_eq!(
        dauld.retired_at.map(|t| t.to_rfc3339()),
        Some("2026-09-30T00:00:00+00:00".to_string())
    );
    assert!(dauld.notes.starts_with("RETIRED 2026-09-30"));
    assert_eq!(
        repo.get("a-live-token").await.unwrap().unwrap().retired_at,
        None
    );
    sqlx::raw_sql(&sql).execute(&db.pool).await.unwrap();
    assert_eq!(repo.get("dauld-github-token").await.unwrap(), Some(dauld));
}
