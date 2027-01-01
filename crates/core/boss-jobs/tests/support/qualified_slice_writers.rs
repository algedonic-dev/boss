use std::collections::HashMap;
use std::future::Future;

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::events::{JOB_CREATED, STEP_CREATED, step_state_payload};
use boss_jobs::port::StepVersion;
use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};
use boss_jobs::repin::{RepinPlan, Reprojected};
use boss_jobs::{Admission, JobsRepository};
use chrono::SubsecRound;
use serde_json::{Value, json};

/// The rows a move read, here every one the packet holds, as they stand.
async fn read_of(repo: &impl JobsRepository, job: &JobId) -> HashMap<StepId, StepVersion> {
    let rows = repo.list_steps_versioned(job).await.unwrap();
    rows.into_iter().map(|(row, at)| (row.id, at)).collect()
}

/// The same actual runtime-port controls run against both repository adapters.
pub async fn exercise<R, F, Fut>(repo: &R, events: F)
where
    R: JobsRepository,
    F: Fn() -> Fut,
    Fut: Future<Output = Value>,
{
    let mut open_writers = Vec::new();
    for door in [
        "single-step",
        "graph",
        "repin-insert",
        "repin-reproject",
        "materialized-default",
    ] {
        for forged in [true, false] {
            let stamp = EventStamp::new("jobs", ActorId::automation("test"));
            let at = stamp.timestamp.trunc_subsecs(6);
            let stamp = stamp.with_timestamp(at);
            let mut job = Job::new(
                "slice-writer-fixture",
                Subject::new("custom", "writer-fixture"),
                "Writer control",
                "owner",
                Priority::Standard,
                stamp.timestamp.date_naive(),
            );
            job.status = JobStatus::Open;
            let graph = matches!(door, "graph" | "materialized-default");
            let mut existing = Step::new(job.id, "task", "Existing", 0);
            existing.status = StepStatus::Ready;
            if !graph {
                repo.create_job_at(&job, stamp.timestamp, &[])
                    .await
                    .unwrap();
                repo.add_step_at(&existing, stamp.timestamp, &[])
                    .await
                    .unwrap();
            }
            let metadata = if forged {
                json!({"slice_qualification":{"generation":1}})
            } else {
                json!({"note":"ordinary"})
            };
            let mut candidate = Step::new(job.id, "task", "New", 1);
            candidate.status = StepStatus::Ready;
            candidate.metadata = metadata.clone();
            let mut rows = vec![candidate.clone()];
            if door == "materialized-default" {
                let spec = WorkflowSpec::platform_seed(
                    "slice-writer-fixture",
                    "Writer",
                    "test",
                    vec!["custom".into()],
                    vec![
                        StepSpec {
                            title: "start".into(),
                            kind: "trigger".into(),
                            ready_when: "true".into(),
                            ..Default::default()
                        },
                        StepSpec {
                            title: "work".into(),
                            kind: "task".into(),
                            ready_when: "steps.start.done".into(),
                            metadata_defaults: metadata.clone(),
                            ..Default::default()
                        },
                        StepSpec {
                            title: "done".into(),
                            kind: "outcome".into(),
                            ready_when: "steps.work.done".into(),
                            terminal: Some(Terminal {
                                outcome: "done".into(),
                            }),
                            ..Default::default()
                        },
                    ],
                );
                rows = boss_jobs::registry::materialize_steps(
                    &spec,
                    &job.subject,
                    job.id,
                    &job.metadata,
                    StepId::new,
                );
                assert_eq!(
                    rows.iter()
                        .any(|s| s.metadata.get("slice_qualification").is_some()),
                    forged
                );
            }
            let stored = if graph {
                None
            } else {
                repo.get_step(&existing.id).await.unwrap()
            };
            if door == "repin-reproject" {
                candidate = stored.clone().unwrap();
                candidate.metadata = metadata;
                rows = vec![candidate.clone()];
            }
            let before_job = repo.get_job(&job.id).await.unwrap();
            let mut before_steps = Vec::new();
            for id in std::iter::once(existing.id).chain(rows.iter().map(|s| s.id)) {
                before_steps.push((id, repo.get_step(&id).await.unwrap()));
            }
            let before_events = events().await;
            let result = match door {
                "single-step" => repo.add_step_at(&candidate, stamp.timestamp, &[]).await,
                "graph" | "materialized-default" => {
                    let job_events =
                        [stamp.event(JOB_CREATED, serde_json::to_value(&job).unwrap())];
                    let step_events: Vec<_> = rows
                        .iter()
                        .map(|s| stamp.event(STEP_CREATED, step_state_payload(s)))
                        .collect();
                    repo.create_job_with_steps_at(
                        &job,
                        &rows,
                        stamp.timestamp,
                        &job_events,
                        &step_events,
                    )
                    .await
                    .map(|answer| assert_eq!(answer, Admission::Admitted))
                }
                "repin-insert" => repo
                    .repin_workflow_version_at(
                        &job.id,
                        job.workflow_version + 1,
                        &RepinPlan {
                            inserted: vec![candidate.clone()],
                            read: read_of(repo, &job.id).await,
                            ..Default::default()
                        },
                        &json!({}),
                        &stamp,
                    )
                    .await
                    .map(|_| ()),
                "repin-reproject" => repo
                    .repin_workflow_version_at(
                        &job.id,
                        job.workflow_version + 1,
                        &RepinPlan {
                            reprojected: vec![Reprojected {
                                step: candidate.clone(),
                                changed: vec!["metadata".into()],
                                kept: vec![],
                                unskipped: false,
                            }],
                            read: read_of(repo, &job.id).await,
                            ..Default::default()
                        },
                        &json!({}),
                        &stamp,
                    )
                    .await
                    .map(|_| ()),
                _ => unreachable!(),
            };
            if forged {
                match result {
                    Ok(()) => open_writers.push(door),
                    Err(error) => {
                        assert!(
                            error.to_string().contains("slice_qualification"),
                            "{door}: {error}"
                        );
                        assert_eq!(
                            repo.get_job(&job.id).await.unwrap(),
                            before_job,
                            "{door}: envelope changed"
                        );
                        for (id, before) in before_steps {
                            assert_eq!(
                                repo.get_step(&id).await.unwrap(),
                                before,
                                "{door}: step changed"
                            );
                        }
                        assert_eq!(events().await, before_events, "{door}: event changed");
                    }
                }
            } else {
                result.unwrap_or_else(|error| {
                    panic!("ordinary {door} must remain accepted: {error}")
                });
                for step in &rows {
                    assert!(
                        repo.get_step(&step.id).await.unwrap().is_some(),
                        "ordinary {door} must write its step"
                    );
                }
            }
        }
    }
    // Durable creation replays preserve the original graph, even if a
    // later fixture snapshot carries a qualification. Re-pin may retain
    // that exact record while moving protocol-owned text/declarations.
    let stamp = EventStamp::new("jobs", ActorId::automation("test"));
    let mut job = Job::new(
        "slice-writer-replay",
        Subject::new("custom", "replay"),
        "Replay",
        "owner",
        Priority::Standard,
        stamp.timestamp.date_naive(),
    );
    job.status = JobStatus::Open;
    repo.create_job_at(&job, stamp.timestamp, &[])
        .await
        .unwrap();
    let mut stored = Step::new(job.id, "task", "Existing", 0);
    stored.status = StepStatus::Ready;
    repo.add_step_at(&stored, stamp.timestamp, &[])
        .await
        .unwrap();
    stored.metadata = json!({"slice_qualification":{"generation":1}});
    repo.update_step_at(&stored, stamp.timestamp, &[])
        .await
        .unwrap();
    let before_events = events().await;
    repo.add_step_at(
        &stored,
        stamp.timestamp,
        &[stamp.event(STEP_CREATED, step_state_payload(&stored))],
    )
    .await
    .unwrap();
    assert_eq!(
        repo.create_job_with_steps_at(
            &job,
            std::slice::from_ref(&stored),
            stamp.timestamp,
            &[stamp.event(JOB_CREATED, serde_json::to_value(&job).unwrap())],
            &[stamp.event(STEP_CREATED, step_state_payload(&stored))]
        )
        .await
        .unwrap(),
        Admission::AlreadyAdmitted
    );
    assert_eq!(
        events().await,
        before_events,
        "creation replay must write no event"
    );
    let before = repo.get_step(&stored.id).await.unwrap().unwrap();
    let mut moved = before.clone();
    moved.metadata["note"] = json!("ordinary re-pin");
    moved.metadata["claim_contract"] = json!("qualified-slice-v1");
    repo.repin_workflow_version_at(
        &job.id,
        job.workflow_version + 1,
        &RepinPlan {
            reprojected: vec![Reprojected {
                step: moved.clone(),
                changed: vec!["note".into(), "claim_contract".into()],
                kept: vec![],
                unskipped: false,
            }],
            read: read_of(repo, &job.id).await,
            ..Default::default()
        },
        &json!({}),
        &stamp,
    )
    .await
    .unwrap();
    let after = repo.get_step(&stored.id).await.unwrap().unwrap();
    assert_eq!(
        after.metadata.get("slice_qualification"),
        before.metadata.get("slice_qualification")
    );
    assert_eq!(after.metadata.get("note"), moved.metadata.get("note"));
    assert!(
        open_writers.is_empty(),
        "ordinary runtime doors installed a qualification: {open_writers:?}"
    );
}
