//! `POST /api/jobs/{id}/release-reservation/corrections`, through the real
//! router (backlog c3e83668, design 2b3a267e Q1): one legacy alias
//! reservation is moved to its own agent, once, on the founder's passkey
//! approval of exactly that case. Everything else answers a refusal that
//! wrote nothing. The approvals here are fixtures; no test asks for, or
//! records, a real one. The same door on Postgres is in
//! `a_legacy_alias_reservation_is_corrected_once_pg.rs`.

use super::*;
use boss_core::job::{Assurance, SignOffStamp, Step, step_shape_hash};
use boss_jobs::agents::InMemoryAgents;

const ALIAS: &str = "codex@login.example";
const OWNER: &str = "agent-codex";
const KIND: &str = "correct-a-release-reservation";

/// People as (id, address), whatever their status, and a read that fails.
struct People {
    rows: Vec<(&'static str, &'static str)>,
    down: bool,
}

#[async_trait::async_trait]
impl boss_jobs::owner_resolution::RosterLookup for People {
    async fn active_holders(&self, _: &str) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
    async fn is_active_employee(&self, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    async fn native_person_exists(&self, id: &str) -> Result<bool, String> {
        if self.down {
            return Err("people is down".into());
        }
        Ok(self.rows.iter().any(|(row, _)| *row == id))
    }
    async fn person_holds_address(&self, address: &str, known: &str) -> Result<bool, String> {
        if !self.native_person_exists(known).await? {
            return Err("the listing was not read whole".into());
        }
        Ok(self
            .rows
            .iter()
            .any(|(_, held)| held.eq_ignore_ascii_case(address)))
    }
}

fn founder() -> (&'static str, &'static str) {
    ("emp-david", "david@login.example")
}

struct World {
    app: Router,
    jobs: Arc<InMemoryJobs>,
    race: ReservationRace,
    car: Uuid,
    run: Uuid,
}

/// A car held at H1 and reserved for `releaser`, its reviewer's RELEASE
/// recorded, and these registries.
async fn world(releaser: &str, agents: InMemoryAgents, people: People, race: Value) -> World {
    let slot: ReservationRace = Arc::new(std::sync::Mutex::new(None));
    let (app, jobs) = app_with_race_patch(
        Some(Arc::new(agents)),
        slot.clone(),
        race,
        Some(Arc::new(people)),
        None,
    );
    let mark = json!({"releaser": releaser, "review_note": "kept", "procedure": "kept"});
    let (car, run) = held_car(&jobs, 2000, mark).await;
    World {
        app,
        jobs,
        race: slot,
        car,
        run,
    }
}

fn registry() -> InMemoryAgents {
    InMemoryAgents::new()
        .with_agent(OWNER, [ALIAS])
        .with_agent("agent-claude", ["claude@login.example"])
}

async fn stuck() -> World {
    let people = People {
        rows: vec![founder()],
        down: false,
    };
    world(ALIAS, registry(), people, json!({})).await
}

impl World {
    async fn step(&self) -> Step {
        self.jobs
            .list_steps(&JobId::from_uuid(self.car))
            .await
            .unwrap()
            .remove(0)
    }

    /// The words an approver signs, as the record serves them now.
    async fn words(&self) -> Value {
        let step = self.step().await;
        let (status, body) = send(
            &self.app,
            "GET",
            &format!("/api/jobs/{}/steps/{}/version", self.car, step.id),
            "agent-claude",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let read: Value = serde_json::from_str(&body).unwrap();
        json!({
            "car_id": self.car.to_string(),
            "review_step_id": step.id.to_string(),
            "old_releaser": read["step"]["metadata"]["releaser"],
            "hold_reason": read["step"]["metadata"]["hold"],
            "hold_sha": read["step"]["metadata"]["hold_sha"],
            "step_version": read["version"],
            "new_releaser": OWNER,
            "expires_at": "2999-01-01T00:00:00Z",
            "why": "a fixture",
            "decision": "approved",
        })
    }

    /// An approval packet signed by `by` at `assurance` over `words`.
    async fn approval(&self, words: &Value, by: &str, assurance: Assurance) -> Uuid {
        self.packet(KIND, JobStatus::Closed, words, by, assurance, |_| {})
            .await
    }

    async fn packet(
        &self,
        kind: &str,
        status: JobStatus,
        words: &Value,
        by: &str,
        assurance: Assurance,
        bend: impl FnOnce(&mut Step),
    ) -> Uuid {
        let id = Uuid::new_v4();
        self.jobs
            .create_job_at(&job(kind, id, status, json!({})), t(NOW), &[])
            .await
            .unwrap();
        let title = "Approve reserving the car";
        let mut step = Step::new(JobId::from_uuid(id), "sign-off", title, 1);
        step.spec_slug = Some("approve".into());
        step.status = StepStatus::Completed;
        step.assurance_required = Some(Assurance::Presence);
        step.sign_offs_required = vec!["platform-admin".into()];
        step.metadata = words.clone();
        step.sign_offs = vec![SignOffStamp {
            authority_id: by.into(),
            role: "platform-admin".into(),
            stamped_at: t(NOW),
            shape_hash: step_shape_hash(title, words),
            assurance,
            presence_nonce: (assurance == Assurance::Presence).then(|| "nonce".into()),
            voided_at: None,
            voided_by_event: None,
        }];
        bend(&mut step);
        self.jobs.add_step_at(&step, t(NOW), &[]).await.unwrap();
        id
    }

    async fn signed(&self) -> Uuid {
        let words = self.words().await;
        self.approval(&words, "emp-david", Assurance::Presence)
            .await
    }

    async fn correct(&self, who: &str, approval: Uuid) -> (StatusCode, String) {
        let uri = format!("/api/jobs/{}/release-reservation/corrections", self.car);
        send(
            &self.app,
            "POST",
            &uri,
            who,
            Some(json!({"approval": approval})),
        )
        .await
    }

    /// `approval` is refused with `status` and a reason saying `says`, and
    /// neither the step nor the record moved.
    async fn refuses(&self, approval: Uuid, status: StatusCode, says: &str) {
        let (before, events) = (self.step().await, self.jobs.recorded_events().len());
        let (got, text) = self.correct("agent-claude", approval).await;
        assert_eq!(got, status, "{says}: {text}");
        assert!(text.contains(says), "{says}: {text}");
        assert_eq!(self.step().await, before, "{says}");
        assert_eq!(self.jobs.recorded_events().len(), events, "{says}");
    }
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    who: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if !who.is_empty() {
        request = request.header("x-boss-user", caller(who));
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let response = app.clone().oneshot(request.body(body).unwrap()).await;
    let response = response.unwrap();
    let status = response.status();
    let raw = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&raw).into_owned())
}

/// The whole path: the agent whose login the car is reserved for cannot
/// release it; the correction moves the reservation and nothing else, and
/// releases nothing; the ordinary door then admits that agent on its
/// review, and still no other agent or person, the approver included.
#[tokio::test]
async fn a_correction_moves_only_the_reservation_and_the_ordinary_door_decides_the_rest() {
    let w = stuck().await;
    let rule = format!("rule:{RULE}");
    for who in [OWNER, "emp-david", "agent-claude", &rule] {
        let (status, text) = release(&w.app, &caller(who), w.car, ask(w.run)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{who}: {text}");
    }
    let before = w.step().await;
    let approval = w.signed().await;
    let events = w.jobs.recorded_events().len();
    let (status, text) = w.correct("agent-claude", approval).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let answer: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(answer["replayed"], false, "{answer}");

    let after = w.step().await;
    let record = after.metadata["releaser_correction"].clone();
    assert_eq!(answer["record"], record);
    assert_eq!(record["approval"], json!(approval));
    assert_eq!(record["approved_by"], json!(["emp-david"]));
    assert_eq!(record["corrected_by"], "agent-claude");
    assert_eq!(record["from"], ALIAS);
    assert_eq!(record["to"], OWNER);
    assert_eq!(record["hold_sha"], H1);
    assert_eq!(record["identity"]["agents_read"], 2);
    let mut expected = before.clone();
    expected.metadata["releaser"] = json!(OWNER);
    expected.metadata["releaser_correction"] = record;
    assert_eq!(after, expected, "no other field of the step moved");
    let kinds: Vec<String> = w.jobs.recorded_events()[events..]
        .iter()
        .map(|e| e.kind.clone())
        .collect();
    assert_eq!(
        kinds,
        ["jobs.step.first_recorded", "jobs.step.updated"],
        "one record and one state"
    );

    // Still held, and only its owner releases it.
    assert_still_held(&after.metadata);
    for who in ["emp-david", "agent-claude", "rule:another"] {
        let (status, text) = release(&w.app, &caller(who), w.car, ask(w.run)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{who}: {text}");
    }
    let (status, text) = release(&w.app, &caller(OWNER), w.car, ask(w.run)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
}

/// David's 3fa58e94: an agent's reservation does not stop the rule that
/// releases a car on its dispatched reviewer's RELEASE. An alias names no
/// agent to that rule, so the correction is what lets it apply; the
/// approval step tells its signer so.
#[tokio::test]
async fn a_corrected_car_is_an_agents_car_to_the_verdict_rule() {
    let w = stuck().await;
    let approval = w.signed().await;
    assert_eq!(w.correct("agent-claude", approval).await.0, StatusCode::OK);
    let (status, text) = release(&w.app, &the_rule(), w.car, ask(w.run)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
}

/// The new owner has the reservation and no verdict of its own: without a
/// review that releases this head it is refused like anyone.
#[tokio::test]
async fn a_corrected_owner_still_needs_a_review_that_releases_the_head() {
    let w = stuck().await;
    let approval = w.signed().await;
    assert_eq!(w.correct(OWNER, approval).await.0, StatusCode::OK);
    let id = JobId::from_uuid(w.run);
    let mut run = w.jobs.get_job(&id).await.unwrap().unwrap();
    run.metadata["review"]["verdict"] = json!("hold");
    w.jobs
        .update_job_at(&run, run.status, t(NOW), &[])
        .await
        .unwrap();
    let (status, text) = release(&w.app, &caller(OWNER), w.car, ask(w.run)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert_still_held(&w.step().await.metadata);
}

/// A lost answer is asked again: the same approval answers its record and
/// writes nothing, registries up or down. Moved on from, it does not.
#[tokio::test]
async fn the_same_approval_answers_again_and_is_never_spent_twice() {
    let w = stuck().await;
    let approval = w.signed().await;
    let (_, first) = w.correct("agent-claude", approval).await;
    let first: Value = serde_json::from_str(&first).unwrap();
    let (step, events) = (w.step().await, w.jobs.recorded_events().len());
    let (status, text) = w.correct("agent-claude-b", approval).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let again: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(again["replayed"], true);
    assert_eq!(again["record"], first["record"]);
    assert_eq!(again["recorded_at"], first["recorded_at"]);
    assert_eq!(w.step().await, step);
    assert_eq!(w.jobs.recorded_events().len(), events);

    // A second approval, of the step as it now stands, is not a second
    // correction.
    let other = w.signed().await;
    w.refuses(other, StatusCode::CONFLICT, "takes one correction")
        .await;

    // The owner clears its reservation; the spent approval does not bring
    // the old answer, or the reservation, back.
    let (status, text) =
        metadata_patch(&w.app, &w.jobs, OWNER, w.car, json!({"releaser": null})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    w.refuses(approval, StatusCode::CONFLICT, "has changed since")
        .await;
}

#[tokio::test]
async fn two_senders_of_one_approval_write_it_once() {
    let w = stuck().await;
    let approval = w.signed().await;
    let events = w.jobs.recorded_events().len();
    let (a, b) = tokio::join!(
        w.correct("agent-claude", approval),
        w.correct(OWNER, approval)
    );
    let replayed = |text: &str| {
        serde_json::from_str::<Value>(text).unwrap()["replayed"]
            .as_bool()
            .unwrap()
    };
    assert_eq!((a.0, b.0), (StatusCode::OK, StatusCode::OK));
    assert!(replayed(&a.1) != replayed(&b.1), "{} {}", a.1, b.1);
    assert_eq!(w.jobs.recorded_events().len(), events + 2);
}

/// What is not the founder's live passkey over these words is no approval.
#[tokio::test]
async fn an_approval_that_is_not_the_founders_passkey_on_this_case_is_refused() {
    let w = stuck().await;
    let words = w.words().await;
    let conflict = StatusCode::CONFLICT;
    for who in ["agent-claude", "agent-codex", "emp-audit"] {
        let by_another = w.approval(&words, who, Assurance::Presence).await;
        w.refuses(by_another, conflict, "not among the approvers")
            .await;
    }
    let session = w.approval(&words, "emp-david", Assurance::Session).await;
    w.refuses(session, conflict, "no passkey signed it").await;
    type Bend = fn(&mut Step);
    let bends: [(Bend, &str); 6] = [
        (|s| s.status = StepStatus::Ready, "not completed"),
        (|s| s.sign_offs.clear(), "no platform-admin sign-off"),
        (|s| s.sign_offs_required.clear(), "requires no sign-off"),
        (|s| s.assurance_required = None, "not presence"),
        (
            |s| s.metadata["new_releaser"] = json!("agent-claude"),
            "not what was signed",
        ),
        (|s| s.sign_offs[0].voided_at = Some(t(NOW)), "was voided at"),
    ];
    for (bend, says) in bends {
        let id = w
            .packet(
                KIND,
                JobStatus::Closed,
                &words,
                "emp-david",
                Assurance::Presence,
                bend,
            )
            .await;
        // An altered agent is stopped at the identity read, before the
        // store reaches the stamp; both refuse.
        let says = if says == "not what was signed" {
            "is an alias of agent-codex"
        } else {
            says
        };
        w.refuses(id, conflict, says).await;
    }
    let other_kind = w
        .packet(
            "publish-a-protocol",
            JobStatus::Closed,
            &words,
            "emp-david",
            Assurance::Presence,
            |_| {},
        )
        .await;
    w.refuses(other_kind, conflict, "not a correct-a-release-reservation")
        .await;
    w.refuses(Uuid::new_v4(), StatusCode::NOT_FOUND, "").await;

    let mut rejected = words.clone();
    rejected["decision"] = json!("rejected");
    let rejected = w
        .approval(&rejected, "emp-david", Assurance::Presence)
        .await;
    w.refuses(rejected, conflict, "records decision rejected")
        .await;
    let cancelled = w
        .packet(
            KIND,
            JobStatus::Cancelled,
            &words,
            "emp-david",
            Assurance::Presence,
            |_| {},
        )
        .await;
    w.refuses(cancelled, conflict, "is cancelled").await;
}

/// Each word of the case is judged against the record, and a signed word
/// that is not the record's refuses.
#[tokio::test]
async fn an_approval_of_another_case_is_refused_word_by_word() {
    let w = stuck().await;
    let words = w.words().await;
    let conflict = StatusCode::CONFLICT;
    for (key, value, says) in [
        (
            "car_id",
            json!(Uuid::new_v4()),
            "the approval names the car",
        ),
        (
            "review_step_id",
            json!(Uuid::new_v4()),
            "names the review step",
        ),
        (
            "old_releaser",
            json!("claude@login.example"),
            "alias of agent-claude",
        ),
        ("hold_reason", json!("another hold"), "names the hold"),
        ("hold_sha", json!("2".repeat(40)), "names the held head"),
        ("step_version", json!("another"), "names the step version"),
        (
            "new_releaser",
            json!("agent-claude"),
            "is an alias of agent-codex",
        ),
        ("expires_at", json!("2020-01-01T00:00:00Z"), "expired at"),
        ("expires_at", json!("soon"), "is not an instant"),
        ("expires_at", json!(null), "names no expires_at"),
        ("hold_sha", json!(""), "names no hold_sha"),
    ] {
        let mut other = words.clone();
        other[key] = value;
        let id = w.approval(&other, "emp-david", Assurance::Presence).await;
        w.refuses(id, conflict, says).await;
    }
}

/// The step moves between the approval and the write, or between the
/// door's read and the store's: nothing is corrected.
#[tokio::test]
async fn a_step_that_moved_since_the_approval_is_not_corrected() {
    for patch in [
        json!({"releaser": "emp-david"}),
        json!({"hold": "a stricter hold"}),
        json!({"hold_sha": "2".repeat(40)}),
        json!({"hold": null}),
        json!({"note": "any write at all"}),
    ] {
        let people = || People {
            rows: vec![founder()],
            down: false,
        };
        let w = world(ALIAS, registry(), people(), patch.clone()).await;
        let approval = w.signed().await;
        let id = w.step().await.id;
        *w.race.lock().unwrap() = Some(id);
        let (status, text) = w.correct("agent-claude", approval).await;
        assert_eq!(status, StatusCode::CONFLICT, "{patch}: {text}");
        assert!(text.contains("a changed case"), "{patch}: {text}");
        assert!(w.race.lock().unwrap().is_none(), "the step did move");
        let after = w.step().await.metadata;
        assert!(after.get("releaser_correction").is_none(), "{after}");
        assert_ne!(after["releaser"], OWNER, "{after}");
    }
}

/// F2 of 7c5487ae, and its neighbours: the old name is corrected only when
/// it is provably one agent's alias and nobody else's anything.
#[tokio::test]
async fn a_name_that_is_not_provably_one_agents_alias_is_never_corrected() {
    let agents = InMemoryAgents::new;
    let people = |rows: Vec<(&'static str, &'static str)>| People { rows, down: false };
    let conflict = StatusCode::CONFLICT;
    for (reserved, agents, people, status, says) in [
        // An agent that lists a person's own id takes nothing of theirs.
        (
            "emp-david",
            agents().with_agent(OWNER, ["emp-david"]),
            people(vec![founder()]),
            conflict,
            "emp-david is a person's own id",
        ),
        // Nor one that lists a person's address, in any letter case.
        (
            "David@login.example",
            agents().with_agent(OWNER, ["David@login.example"]),
            people(vec![founder()]),
            conflict,
            "is a person's address",
        ),
        (
            "automation:release",
            agents().with_agent(OWNER, ["automation:release"]),
            people(vec![founder()]),
            conflict,
            "a machine's own id",
        ),
        (
            "legacy-bot",
            agents()
                .with_agent(OWNER, ["legacy-bot"])
                .with_agent("legacy-bot", []),
            people(vec![founder()]),
            conflict,
            "an agent's own id",
        ),
        (
            ALIAS,
            registry().with_agent("agent-two", ["CODEX@login.example"]),
            people(vec![founder()]),
            conflict,
            "2 agents list",
        ),
        (
            ALIAS,
            agents().with_agent(OWNER, []),
            people(vec![founder()]),
            conflict,
            "0 agents list",
        ),
        // The target is a person's id too: whose it is stays unproved.
        (
            ALIAS,
            registry(),
            people(vec![founder(), (OWNER, "other@login.example")]),
            conflict,
            "agent-codex is a person's own id",
        ),
        // A listing without the founder was not read whole.
        (
            ALIAS,
            registry(),
            people(vec![("emp-audit", "audit@login.example")]),
            StatusCode::SERVICE_UNAVAILABLE,
            "not read whole",
        ),
        (
            ALIAS,
            registry(),
            People {
                rows: vec![],
                down: true,
            },
            StatusCode::SERVICE_UNAVAILABLE,
            "people is down",
        ),
    ] {
        let w = world(reserved, agents, people, json!({})).await;
        let approval = w.signed().await;
        w.refuses(approval, status, says).await;
    }
}

/// The door is no way round who may write the step or be named on it.
#[tokio::test]
async fn an_unnamed_or_malformed_request_is_refused() {
    let w = stuck().await;
    let approval = w.signed().await;
    let before = w.step().await;
    let uri = format!("/api/jobs/{}/release-reservation/corrections", w.car);
    for (who, body, status) in [
        ("", json!({"approval": approval}), StatusCode::UNAUTHORIZED),
        (
            "emp-david",
            json!({"approval": approval, "new_releaser": "emp-david"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        ("emp-david", json!({}), StatusCode::UNPROCESSABLE_ENTITY),
        (
            "emp-david",
            json!({"approval": "2b3a267e"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let (got, text) = send(&w.app, "POST", &uri, who, Some(body)).await;
        assert_eq!(got, status, "{who}: {text}");
    }
    let guest = json!({"id": "agent-claude", "role": "guest", "access_tier": "viewer",
        "territory_account_ids": [], "direct_report_ids": [], "department": null});
    let request = Request::builder()
        .method("POST")
        .uri(&uri)
        .header("content-type", "application/json")
        .header("x-boss-user", guest.to_string())
        .body(Body::from(json!({"approval": approval}).to_string()))
        .unwrap();
    let status = w.app.clone().oneshot(request).await.unwrap().status();
    assert!(status.is_client_error(), "{status}");
    assert_eq!(w.step().await, before);
}

/// The protocol as shipped carries the filer's words, byte for byte, to
/// the step the passkey signs, and the door accepts what it makes.
#[tokio::test]
async fn the_shipped_protocol_makes_an_approval_the_door_accepts() {
    let w = stuck().await;
    let mut words = w.words().await;
    words.as_object_mut().unwrap().remove("decision");
    let spec = boss_jobs::registry::seedable_platform_workflows()
        .into_iter()
        .find(|spec| spec.kind == KIND)
        .expect("the protocol is in the platform bundle");
    let subject = Subject::new("custom", w.car.to_string());
    let steps =
        boss_jobs::registry::materialize_steps(&spec, &subject, JobId::new(), &words, StepId::new);
    let shipped = steps
        .into_iter()
        .find(|step| step.spec_slug.as_deref() == Some("approve"))
        .expect("its approve step");
    for (key, value) in words.as_object().unwrap() {
        assert_eq!(&shipped.metadata[key], value, "{key}");
    }
    assert_eq!(shipped.metadata["human_only"], true);
    let id = w
        .packet(
            KIND,
            JobStatus::Closed,
            &words,
            "emp-david",
            Assurance::Presence,
            |step| {
                step.title = shipped.title.clone();
                step.assurance_required = shipped.assurance_required;
                step.sign_offs_required = shipped.sign_offs_required.clone();
                step.metadata = shipped.metadata.clone();
                step.metadata["decision"] = json!("approved");
                step.sign_offs[0].shape_hash = step_shape_hash(&step.title, &step.metadata);
            },
        )
        .await;
    let (status, text) = w.correct("agent-claude", id).await;
    assert_eq!(status, StatusCode::OK, "{text}");
}
