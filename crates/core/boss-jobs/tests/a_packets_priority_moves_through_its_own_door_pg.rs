//! The priority door's write, held to one contract on both
//! `JobsRepository` adapters (backlog eb26059d): the HTTP suite
//! (`a_packets_priority_moves_through_its_own_door.rs`) drives the
//! in-memory adapter, and production is answered by `PgJobs`, whose
//! write is its own SQL — so the same cases run against each.
//!
//! What both must do: set the column and append the record in one
//! write, `from` read off the row at write time and `by` off the stamp;
//! keep every other metadata key; for the priority the row already has,
//! record a reaffirmation when its band lapses and write nothing when it
//! does not; refuse a finished row; refuse to append to a stored
//! value that is not a list rather than overwrite it.

use boss_core::{
    actor::ActorId,
    job::{Job, JobStatus, Priority, Subject},
    publisher::EventStamp,
};
use boss_jobs::port::JobsError;
use boss_jobs::{InMemoryJobs, JobsRepository};
use serde_json::json;

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("test".into()))
}

async fn open(jobs: &dyn JobsRepository, metadata: serde_json::Value) -> Job {
    let mut job = Job::new(
        "user-feedback",
        Subject::new("custom", "fixture"),
        "Priority",
        "agent-test",
        Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 10, 18).unwrap(),
    );
    job.status = JobStatus::Open;
    job.metadata = metadata;
    jobs.create_job(&job).await.unwrap();
    job
}

async fn priority_contract(jobs: &dyn JobsRepository) {
    let job = open(jobs, json!({"kept": true})).await;
    let moved = jobs
        .set_priority_at(&job.id, Priority::Urgent, "blocked", &stamp())
        .await
        .unwrap();
    assert!(moved.changed);
    assert_eq!(moved.from, Priority::Standard);
    let stored = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(stored.priority, Priority::Urgent);
    assert_eq!(stored, moved.job, "the answer is the row");
    assert_eq!(stored.metadata["kept"], true, "no other key moves");
    let list = stored.metadata["priority_changes"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["from"], 200);
    assert_eq!(list[0]["to"], 800);
    assert_eq!(list[0]["by"], stamp().actor().to_string());
    assert_eq!(list[0]["why"], "blocked");

    // The priority it already has, in a band whose priorities lapse: a
    // reaffirmation, recorded on the same list (design fe4a08fc D5).
    let same = jobs
        .set_priority_at(&job.id, Priority::Urgent, "still blocked", &stamp())
        .await
        .unwrap();
    assert!(same.changed, "the row was written");
    assert_eq!(same.from, Priority::Urgent);
    let stored = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(stored, same.job, "the answer is the row");
    assert_eq!(stored.priority, Priority::Urgent);
    let after = stored.metadata["priority_changes"].as_array().unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], list[0], "the first record stands");
    assert_eq!(
        (&after[1]["from"], &after[1]["to"]),
        (&json!(800), &json!(800))
    );
    assert_eq!(after[1]["why"], "still blocked");

    // The priority it already has, in a band that does not lapse: there
    // is no clock to restart, and nothing is written.
    let plain = open(jobs, json!({})).await;
    let same = jobs
        .set_priority_at(&plain.id, Priority::Standard, "again", &stamp())
        .await
        .unwrap();
    assert!(!same.changed);
    assert_eq!(jobs.get_job(&plain.id).await.unwrap().unwrap(), plain);

    // A finished packet: refused, nothing written.
    let mut closed = stored.clone();
    closed.status = JobStatus::Closed;
    jobs.update_job_at(&closed, JobStatus::Open, chrono::Utc::now(), &[])
        .await
        .unwrap();
    let before = jobs.get_job(&job.id).await.unwrap().unwrap();
    let refused = jobs
        .set_priority_at(&job.id, Priority::Emergency, "late", &stamp())
        .await;
    assert!(
        matches!(&refused, Err(JobsError::TerminalJob { status, .. }) if status == "closed"),
        "{refused:?}"
    );
    assert_eq!(jobs.get_job(&job.id).await.unwrap().unwrap(), before);

    // A stored value the door did not write is not overwritten.
    let odd = open(jobs, json!({"priority_changes": "hand-typed"})).await;
    assert!(
        jobs.set_priority_at(&odd.id, Priority::Urgent, "w", &stamp())
            .await
            .is_err()
    );
    let kept = jobs.get_job(&odd.id).await.unwrap().unwrap();
    assert_eq!(kept.priority, Priority::Standard);
    assert_eq!(kept.metadata["priority_changes"], "hand-typed");
}

#[tokio::test]
async fn memory_moves_a_priority_on_the_record() {
    priority_contract(&InMemoryJobs::new()).await;
}

async fn conditional_priority_contract(jobs: &dyn JobsRepository) {
    use boss_jobs::priority::PriorityExpectation;
    let job = open(jobs, json!({"held_days":7,"kept":true})).await;
    let guard = |priority, metadata| {
        serde_json::from_value::<PriorityExpectation>(
            json!({"priority":priority,"metadata":metadata}),
        )
        .unwrap()
    };
    let expected = guard(
        Priority::Standard,
        json!({"held_days":7,"priority_changes":null}),
    );
    let (left_stamp, right_stamp) = (stamp(), stamp());
    let (left, right) = tokio::join!(
        jobs.set_priority_expecting_at(
            &job.id,
            Priority::Scheduled,
            "hold",
            Some(&expected),
            &left_stamp
        ),
        jobs.set_priority_expecting_at(
            &job.id,
            Priority::Urgent,
            "operator",
            Some(&expected),
            &right_stamp
        )
    );
    assert_eq!(
        [left.is_ok(), right.is_ok()]
            .into_iter()
            .filter(|ok| *ok)
            .count(),
        1
    );
    assert!(
        matches!(left, Err(JobsError::JobChanged { .. }))
            || matches!(right, Err(JobsError::JobChanged { .. }))
    );
    let stored = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(
        stored.metadata["priority_changes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(stored.metadata["kept"], true);
    let result = jobs
        .set_priority_expecting_at(
            &job.id,
            stored.priority,
            "stale no-op",
            Some(&expected),
            &stamp(),
        )
        .await;
    assert!(matches!(result, Err(JobsError::JobChanged { .. })));
    assert_eq!(jobs.get_job(&job.id).await.unwrap().unwrap(), stored);

    let current = guard(
        stored.priority,
        json!({"held_days":7,"priority_changes":stored.metadata["priority_changes"]}),
    );
    jobs.set_priority_expecting_at(
        &job.id,
        Priority::Standard,
        "restore",
        Some(&current),
        &stamp(),
    )
    .await
    .unwrap();
    let restored = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(restored.priority, Priority::Standard);
    let stale = guard(
        Priority::Standard,
        json!({"priority_changes":restored.metadata["priority_changes"]}),
    );
    for priority in [Priority::Urgent, Priority::Standard] {
        jobs.set_priority_at(&job.id, priority, "later operator move", &stamp())
            .await
            .unwrap();
    }
    let changed = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(
        changed.metadata["priority_changes"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert!(matches!(
        jobs.set_priority_expecting_at(
            &job.id,
            Priority::Scheduled,
            "old restore",
            Some(&stale),
            &stamp()
        )
        .await,
        Err(JobsError::JobChanged { .. })
    ));
    let wrong_metadata = guard(Priority::Standard, json!({"held_days":8}));
    assert!(matches!(
        jobs.set_priority_expecting_at(
            &job.id,
            Priority::Scheduled,
            "stale hold",
            Some(&wrong_metadata),
            &stamp()
        )
        .await,
        Err(JobsError::JobChanged { .. })
    ));
    assert_eq!(jobs.get_job(&job.id).await.unwrap().unwrap(), changed);
}

#[tokio::test]
async fn memory_priority_preconditions_are_judged_under_the_write() {
    conditional_priority_contract(&InMemoryJobs::new()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_priority_preconditions_are_judged_under_the_write() {
    let db = boss_testing::TestDb::new().await;
    conditional_priority_contract(&boss_jobs::PgJobs::new(db.pool.clone())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_moves_a_priority_on_the_record() {
    let db = boss_testing::TestDb::new().await;
    priority_contract(&boss_jobs::PgJobs::new(db.pool.clone())).await;
}

// A RAISED BUNDLE MEMBER RAISES ITS WAITING PARENT (backlog 227e8b8a).
// Review 36572ee6 of car 51bd8574 measured that an approved bundle
// parent kept its old rank when a member was raised after approval: the
// door moved one row, and nothing re-judged the parent the member waits
// on. The door now raises that parent in the member's own write, never
// lowering it, and only when the caller names the parent it was
// authorised to raise.

/// A bundle in the shape `boss bundle` writes it: the parent records the
/// member in `bundle.members`; the member names the parent in
/// `bundled_into` and waits on the whole parent through the block door.
async fn bundle(jobs: &dyn JobsRepository, parent_priority: Priority) -> (Job, Job) {
    let mut member = Job::new(
        "user-feedback",
        Subject::new("custom", "member"),
        "Member",
        "agent-test",
        Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 12, 6).unwrap(),
    );
    member.status = JobStatus::Open;
    let mut parent = Job::new(
        "user-feedback",
        Subject::new("custom", "parent"),
        "Parent",
        "agent-test",
        parent_priority,
        chrono::NaiveDate::from_ymd_opt(2026, 12, 6).unwrap(),
    );
    parent.status = JobStatus::Open;
    parent.metadata = json!({"bundle": {
        "members": [member.id.to_string()], "why": "one change",
        "approved_by": "agent-test", "at": "2026-12-06T00:00:00Z"}});
    jobs.create_job(&parent).await.unwrap();
    member.metadata = json!({
        "bundled_into": parent.id.to_string(),
        "waiting_on": parent.id.to_string(),
        "waiting_on_step": "",
    });
    jobs.create_job(&member).await.unwrap();
    (parent, member)
}

async fn row(jobs: &dyn JobsRepository, job: &Job) -> Job {
    jobs.get_job(&job.id).await.unwrap().unwrap()
}

async fn bundle_parent_contract(jobs: &dyn JobsRepository) {
    // The raise: the parent rises with its member, in the same write,
    // with a record of its own naming the member and why.
    let (parent, member) = bundle(jobs, Priority::Standard).await;
    let moved = jobs
        .set_priority_raising_parent_at(
            &member.id,
            Priority::Urgent,
            "operator raised it",
            None,
            Some(&parent.id),
            None,
            &stamp(),
        )
        .await
        .unwrap();
    assert!(moved.changed);
    let raised = moved.parent.expect("the parent rose with its member");
    assert_eq!(raised.from, Priority::Standard);
    let stored = row(jobs, &parent).await;
    assert_eq!(stored, raised.job, "the answer is the parent's row");
    assert_eq!(stored.priority, Priority::Urgent);
    assert_eq!(stored.metadata["bundle"], parent.metadata["bundle"]);
    let list = stored.metadata["priority_changes"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["from"], 200);
    assert_eq!(list[0]["to"], 800);
    assert_eq!(list[0]["by"], stamp().actor().to_string());
    let why = list[0]["why"].as_str().unwrap();
    assert!(
        why.contains(&member.id.to_string()),
        "names the member: {why}"
    );
    assert_eq!(row(jobs, &member).await.priority, Priority::Urgent);

    // A member LOWERED moves nothing on the parent.
    let lowered = jobs
        .set_priority_raising_parent_at(
            &member.id,
            Priority::Scheduled,
            "hold",
            None,
            Some(&parent.id),
            None,
            &stamp(),
        )
        .await
        .unwrap();
    assert!(lowered.changed && lowered.parent.is_none());
    assert_eq!(row(jobs, &parent).await, stored, "never lowered");

    // A raise to a rank the parent already beats moves nothing on it.
    let ahead = jobs
        .set_priority_raising_parent_at(
            &member.id,
            Priority::Standard,
            "back to work",
            None,
            Some(&parent.id),
            None,
            &stamp(),
        )
        .await
        .unwrap();
    assert!(ahead.changed && ahead.parent.is_none());
    assert_eq!(row(jobs, &parent).await, stored);

    // Unauthorised: a raise the parent must follow, with no parent (or
    // another packet) named as authorised, is refused whole.
    let (parent, member) = bundle(jobs, Priority::Standard).await;
    let stranger = open(jobs, json!({})).await;
    for authorised in [None, Some(&stranger.id)] {
        let refused = jobs
            .set_priority_raising_parent_at(
                &member.id,
                Priority::Urgent,
                "w",
                None,
                authorised,
                None,
                &stamp(),
            )
            .await;
        assert!(
            matches!(refused, Err(JobsError::JobChanged { id }) if id == member.id),
            "{refused:?}"
        );
        assert_eq!(row(jobs, &member).await, member, "nothing written");
        assert_eq!(row(jobs, &parent).await, parent, "nothing written");
        assert_eq!(row(jobs, &stranger).await, stranger, "nothing written");
    }
    // The legacy door names no parent, so it refuses the same raise.
    assert!(matches!(
        jobs.set_priority_at(&member.id, Priority::Urgent, "w", &stamp())
            .await,
        Err(JobsError::JobChanged { .. })
    ));
    assert_eq!(row(jobs, &parent).await, parent);

    // A parent already more pressing is not touched, and needs no
    // authority.
    let (parent, member) = bundle(jobs, Priority::Emergency).await;
    let moved = jobs
        .set_priority_at(&member.id, Priority::Urgent, "w", &stamp())
        .await
        .unwrap();
    assert!(moved.changed && moved.parent.is_none());
    assert_eq!(row(jobs, &parent).await, parent);

    // A closed parent is not raised, and nothing is refused.
    let (parent, member) = bundle(jobs, Priority::Standard).await;
    let mut closed = parent.clone();
    closed.status = JobStatus::Closed;
    jobs.update_job_at(&closed, JobStatus::Open, chrono::Utc::now(), &[])
        .await
        .unwrap();
    let closed = row(jobs, &parent).await;
    let moved = jobs
        .set_priority_at(&member.id, Priority::Urgent, "w", &stamp())
        .await
        .unwrap();
    assert!(moved.changed && moved.parent.is_none());
    assert_eq!(row(jobs, &parent).await, closed);

    // A parent whose record does not list the member, and a member
    // waiting on one STEP of its parent, are not bundle waits.
    for stepwise in [false, true] {
        let (parent, member) = bundle(jobs, Priority::Standard).await;
        let parent_before = if stepwise {
            let mut waits_on_a_step = member.clone();
            waits_on_a_step.metadata["waiting_on_step"] = json!("build");
            jobs.update_job_at(&waits_on_a_step, JobStatus::Open, chrono::Utc::now(), &[])
                .await
                .unwrap();
            parent.clone()
        } else {
            let mut unlisted = parent.clone();
            unlisted.metadata = json!({"bundle": {"members": [], "why": "w"}});
            jobs.update_job_at(&unlisted, JobStatus::Open, chrono::Utc::now(), &[])
                .await
                .unwrap();
            row(jobs, &parent).await
        };
        let moved = jobs
            .set_priority_at(&member.id, Priority::Urgent, "w", &stamp())
            .await
            .unwrap();
        assert!(moved.changed && moved.parent.is_none());
        assert_eq!(row(jobs, &parent).await, parent_before);
    }

    // A member raise and a move of its parent, concurrently: the two
    // writes take their locks in one fixed order, so neither deadlocks
    // and both land.
    for _ in 0..8 {
        let (parent, member) = bundle(jobs, Priority::Standard).await;
        let (member_stamp, parent_stamp) = (stamp(), stamp());
        let (left, right) = tokio::join!(
            jobs.set_priority_raising_parent_at(
                &member.id,
                Priority::Urgent,
                "raise",
                None,
                Some(&parent.id),
                None,
                &member_stamp,
            ),
            jobs.set_priority_at(&parent.id, Priority::Emergency, "parent", &parent_stamp)
        );
        left.unwrap();
        right.unwrap();
        assert_eq!(row(jobs, &parent).await.priority, Priority::Emergency);
    }
}

#[tokio::test]
async fn memory_a_raised_bundle_member_raises_its_waiting_parent() {
    bundle_parent_contract(&InMemoryJobs::new()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_a_raised_bundle_member_raises_its_waiting_parent() {
    let db = boss_testing::TestDb::new().await;
    bundle_parent_contract(&boss_jobs::PgJobs::new(db.pool.clone())).await;
}
