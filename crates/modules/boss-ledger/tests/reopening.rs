use boss_core::job::{Assurance, JobId, JobStatus, SignOffStamp, Step, StepStatus};
use boss_ledger::reopening::{
    ApprovalError, ApprovalEvidence, HttpReopenApprovals, ReopenApprovals, ReopenRequest,
    ReviewedReopening,
};
use chrono::{Duration, Utc};
use serde_json::json;
use uuid::Uuid;

fn decision() -> (Uuid, ReopenRequest, Step) {
    let now = Utc::now();
    let period = Uuid::new_v4();
    let mut step = Step::new(JobId::new(), "sign-off", "Review reopening", 1);
    let request = ReopenRequest {
        approval_job: *step.job_id.inner().as_uuid(),
        approval_step: *step.id.inner().as_uuid(),
        reason: "Correct the bank reconciliation".into(),
        locked_at: now - Duration::hours(2),
        locked_checksum: "sha256:locked-ledger".into(),
    };
    step.metadata = json!({
        "operation": "ledger-period-reopen", "period_id": period,
        "reason": request.reason, "locked_at": request.locked_at,
        "locked_checksum": request.locked_checksum, "decision": "approved",
    });
    step.status = StepStatus::Completed;
    step.completed_at = Some(now);
    step.sign_offs_required = vec!["platform-admin".into()];
    step.sign_offs.push(SignOffStamp {
        authority_id: "emp-founder".into(),
        role: "platform-admin".into(),
        stamped_at: now - Duration::minutes(1),
        shape_hash: step.shape_hash(),
        assurance: Assurance::Presence,
        presence_nonce: Some("nonce".into()),
        voided_at: None,
        voided_by_event: None,
    });
    (period, request, step)
}

fn review(
    request: &ReopenRequest,
    period: Uuid,
    step: &Step,
    owner: &str,
    now: chrono::DateTime<Utc>,
) -> Result<ReviewedReopening, ApprovalError> {
    request.reviewed(
        period,
        &ApprovalEvidence {
            step: step.clone(),
            owner: owner.into(),
            job_status: JobStatus::Open,
        },
        now,
    )
}

#[test]
fn an_exact_signed_decision_authorizes_its_lock() {
    let (period, request, step) = decision();
    review(&request, period, &step, "emp-founder", Utc::now()).unwrap();
}

#[test]
fn a_signed_reopening_decision_is_not_bound_to_a_step_kind_name() {
    let (period, request, mut step) = decision();
    step.kind = "acknowledgment".into();
    review(&request, period, &step, "emp-founder", Utc::now()).unwrap();
}

#[test]
fn body_values_do_not_substitute_for_the_signed_decision() {
    let (period, request, step) = decision();
    for changed in [
        ReopenRequest {
            reason: "Another reason".into(),
            ..request.clone()
        },
        ReopenRequest {
            locked_checksum: "sha256:other".into(),
            ..request.clone()
        },
        ReopenRequest {
            locked_at: request.locked_at + Duration::seconds(1),
            ..request.clone()
        },
        ReopenRequest {
            approval_job: Uuid::new_v4(),
            ..request.clone()
        },
        ReopenRequest {
            approval_step: Uuid::new_v4(),
            ..request.clone()
        },
        ReopenRequest {
            reason: "  ".into(),
            ..request.clone()
        },
    ] {
        assert!(review(&changed, period, &step, "emp-founder", Utc::now()).is_err());
    }
    assert!(review(&request, Uuid::new_v4(), &step, "emp-founder", Utc::now()).is_err());
}

#[test]
fn forged_stale_voided_and_nonpresence_approvals_are_refused() {
    let (period, request, step) = decision();
    for mutation in 0..14 {
        let mut changed = step.clone();
        match mutation {
            0 => changed.sign_offs.clear(),
            1 => changed.sign_offs[0].authority_id = "emp-another".into(),
            2 => changed.sign_offs[0].assurance = Assurance::Session,
            3 => changed.sign_offs[0].voided_at = Some(Utc::now()),
            4 => changed.metadata["reason"] = json!("Edited after signing"),
            5 => changed.status = StepStatus::Active,
            6 => changed.completed_at = None,
            7 => changed.sign_offs[0].stamped_at = Utc::now() + Duration::minutes(1),
            8 => changed.sign_offs[0].role = "bookkeeper".into(),
            9 => changed.sign_offs[0].presence_nonce = None,
            10 => changed.metadata["another_field"] = json!("edited after signing"),
            11 => {
                changed.metadata["operation"] = json!("another-operation");
                changed.sign_offs[0].shape_hash = changed.shape_hash();
            }
            12 => {
                changed.job_id = JobId::new();
                changed.sign_offs[0].shape_hash = changed.shape_hash();
            }
            _ => {
                changed.metadata["decision"] = json!("rejected");
                changed.sign_offs[0].shape_hash = changed.shape_hash();
            }
        }
        assert!(
            review(&request, period, &changed, "emp-founder", Utc::now()).is_err(),
            "mutation {mutation}"
        );
    }
    assert!(
        review(
            &request,
            period,
            &step,
            "emp-founder",
            Utc::now() + Duration::hours(73)
        )
        .is_err()
    );
    assert!(review(&request, period, &step, "", Utc::now()).is_err());
}

#[tokio::test]
async fn the_http_adapter_reads_the_exact_packet_and_a_whole_owner_roster() {
    for (cut, wrong_packet, status) in [
        (false, false, "open"),
        (true, false, "open"),
        (false, true, "open"),
        (false, false, "closed"),
        (false, false, "cancelled"),
        (false, false, "draft"),
    ] {
        let (period, request, step) = decision();
        let packet = json!({ "id": if wrong_packet { Uuid::new_v4() } else { request.approval_job }, "status": status, "steps": [step] });
        let holders = json!([{ "id": "emp-founder", "hire_date": "2026-01-01" }]);
        let roster = if cut {
            json!({ "data": holders, "total": 2, "truncated": true })
        } else {
            holders
        };
        let app = axum::Router::new()
            .route(
                "/api/jobs/{id}",
                axum::routing::get(move || {
                    let body = packet.clone();
                    async move { axum::Json(body) }
                }),
            )
            .route(
                "/api/people",
                axum::routing::get(move || {
                    let body = roster.clone();
                    async move { axum::Json(body) }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let port = HttpReopenApprovals::new(base.clone(), base).unwrap();
        let result = port.read(request.approval_job, request.approval_step).await;
        if cut || wrong_packet {
            assert!(result.is_err(), "an incomplete or wrong reader must refuse");
        } else {
            let evidence = result.unwrap();
            assert_eq!(
                request.reviewed(period, &evidence, Utc::now()).is_ok(),
                status == "open",
                "packet status {status}"
            );
        }
        stop.send(()).unwrap();
        server.await.unwrap();
    }
}
