use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use boss_core::port::EventBus;
use boss_policy_client::CurrentUser;
use serde::Deserialize;

use crate::port::JobsRepository;

use super::JobsApiState;

#[derive(Deserialize)]
pub(super) struct LineageQuery {
    before: Option<i32>,
}

pub(super) async fn show<R: JobsRepository, B: EventBus>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
    Query(query): Query<LineageQuery>,
) -> Response {
    // The active value and the lineage are internal operator data.
    // Reuse the draft author's gate so a workflow reader cannot read
    // the names and versions of another author's unpublished work.
    if !crate::trust::is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match super::kinds::may_read_drafts(&state, &user).await {
        Ok(true) => {}
        Ok(false) => return super::kinds::draft_refusal("operating-rule lineage", &user),
        Err(response) => return response,
    }
    if name.trim().is_empty() || name.len() > 128 {
        return (
            StatusCode::BAD_REQUEST,
            "rule name must have 1 to 128 bytes",
        )
            .into_response();
    }
    if query.before.is_some_and(|version| version < 1) {
        return (StatusCode::BAD_REQUEST, "before must be a positive version").into_response();
    }
    match state.jobs.operating_rule_lineage(&name, query.before).await {
        Ok(lineage) => Json(lineage).into_response(),
        Err(error) => {
            tracing::warn!(%error, "operating-rule lineage read failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "operating-rule lineage unreadable",
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use boss_core::port::EventBus;
    use boss_core::publisher::DomainPublisher;
    use boss_policy_client::{
        AccessTier, FakePolicyClient, PermissivePolicyClient, PolicyClient, User,
    };
    use boss_testing::RecordingEventBus;
    use tower::ServiceExt;

    use crate::{InMemoryJobs, http::JobsApiState};

    async fn status(
        identity: Option<User>,
        policy: Arc<dyn PolicyClient>,
        uri: &str,
    ) -> StatusCode {
        let bus = RecordingEventBus::new();
        let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
        let app = crate::http::router(JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus,
            publisher,
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let mut request = Request::builder().uri(uri);
        if let Some(user) = identity {
            request = request.header("x-boss-user", serde_json::to_string(&user).unwrap());
        }
        app.oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    fn author(tier: AccessTier) -> User {
        User {
            id: "rule-reader".into(),
            role: "platform-admin".into(),
            access_tier: tier,
            territory_account_ids: Vec::new(),
            direct_report_ids: Vec::new(),
            department: None,
        }
    }

    #[tokio::test]
    async fn operating_rule_show_refuses_a_headerless_caller() {
        assert_eq!(
            status(
                None,
                Arc::new(PermissivePolicyClient),
                "/api/rules/seat-limit-wordings"
            )
            .await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn operating_rule_show_requires_workflow_authoring_or_draft_read_authority() {
        assert_eq!(
            status(
                Some(author(AccessTier::Operator)),
                Arc::new(FakePolicyClient::deny_all()),
                "/api/rules/seat-limit-wordings"
            )
            .await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn operating_rule_show_rejects_a_non_positive_cursor_before_reading_storage() {
        assert_eq!(
            status(
                Some(author(AccessTier::Operator)),
                Arc::new(PermissivePolicyClient),
                "/api/rules/seat-limit-wordings?before=0"
            )
            .await,
            StatusCode::BAD_REQUEST
        );
    }

    #[cfg(feature = "postgres")]
    #[tokio::test(flavor = "multi_thread")]
    async fn operating_rule_show_reads_active_and_pages_metadata_from_postgres() {
        use axum::body::to_bytes;
        use serde_json::{Value, json};

        let db = boss_testing::TestDb::new().await;
        sqlx::query(
            "INSERT INTO operating_rules (name, version, status, reader, kind, owner_station, value, why)
             SELECT 'seat-limit-wordings', version,
               CASE version WHEN 1 THEN 'active' WHEN 52 THEN 'draft' ELSE 'retired' END,
               'factory-loop', 'seat-limit-wordings', 'operations',
               jsonb_build_object('fixture-version', version), 'fixture reason'
             FROM generate_series(1, 52) AS versions(version)",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let bus = RecordingEventBus::new();
        let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
        let app = crate::http::router(JobsApiState::minimal(
            Arc::new(crate::PgJobs::new(db.pool.clone())),
            bus,
            publisher,
            Arc::new(PermissivePolicyClient),
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let operator = serde_json::to_string(&author(AccessTier::Operator)).unwrap();
        let get = |uri: &'static str| {
            let app = app.clone();
            let operator = operator.clone();
            async move {
                let request = Request::builder()
                    .uri(uri)
                    .header("x-boss-user", operator)
                    .body(Body::empty())
                    .unwrap();
                let response = app.oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                serde_json::from_slice::<Value>(
                    &to_bytes(response.into_body(), 64 * 1024).await.unwrap(),
                )
                .unwrap()
            }
        };

        let first = get("/api/rules/seat-limit-wordings").await;
        assert_eq!(first["active"]["value"], json!({"fixture-version": 1}));
        assert_eq!(first["versions"].as_array().unwrap().len(), 50);
        assert_eq!(
            first["versions"][0],
            json!({"version": 52, "status": "draft"})
        );
        assert_eq!(first["next_before"], 3);
        let second = get("/api/rules/seat-limit-wordings?before=3").await;
        assert_eq!(second["active"], first["active"]);
        assert_eq!(
            second["versions"],
            json!([{"version":2,"status":"retired"},{"version":1,"status":"active"}])
        );
        assert!(second["next_before"].is_null());
        assert_eq!(
            get("/api/rules/missing").await,
            json!({"active":null,"versions":[],"next_before":null})
        );
    }
}
