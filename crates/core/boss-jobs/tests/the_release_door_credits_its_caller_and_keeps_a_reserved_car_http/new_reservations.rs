//! A NEW reservation names a native actor, through the real router
//! (backlog c3e83668, design 2b3a267e): an alias is refused with its
//! agent's id offered and never substituted, an unread registry refuses,
//! and a refusal writes nothing, the hold sent beside it included. Drawn
//! from Codex's branch `fix/fence-release-reservation-corrections`.

use super::*;

/// c3e83668: accepting an alias here creates a reservation which the
/// preserved native-owner release check correctly refuses forever.
#[tokio::test]
async fn a_new_alias_reservation_is_refused_before_any_hold_field_is_written() {
    let actors = Arc::new(
        boss_jobs::agents::InMemoryAgents::new()
            .with_agent("agent-owner", ["owner@example.invalid"]),
    );
    let (app, jobs) = app_with_race_and_roster(
        Some(actors),
        Arc::new(std::sync::Mutex::new(None)),
        Some(Arc::new(NativeReservationRoster { person: Ok(false) })),
    );
    let (car, _) = held_car(&jobs, 1501, json!({})).await;
    let before = review_md(&jobs, car).await;
    let events = jobs.recorded_events().len();
    let (status, text) = metadata_patch(
        &app,
        &jobs,
        "emp-david",
        car,
        json!({"releaser":"owner@example.invalid", "hold":"a new hold"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(
        text.contains("agent-owner"),
        "suggest the native id: {text}"
    );
    assert_eq!(review_md(&jobs, car).await, before);
    assert_eq!(jobs.recorded_events().len(), events);
}

pub(super) struct NativeReservationRoster {
    pub(super) person: Result<bool, String>,
}

struct NativeIdentityRace {
    placement: AliasRace,
}

#[async_trait::async_trait]
impl boss_jobs::owner_resolution::RosterLookup for NativeIdentityRace {
    async fn active_holders(&self, _: &str) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
    async fn is_active_employee(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    async fn native_person_exists(&self, _: &str) -> Result<bool, String> {
        let target = self.placement.lock().unwrap().take();
        if let Some((jobs, step)) = target {
            jobs.merge_step_metadata_at(
                &step,
                json!({"releaser":"emp-concurrent"}).as_object().unwrap(),
                &boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::Automation("identity-race".into()),
                ),
            )
            .await
            .unwrap();
        }
        Ok(true)
    }
}

#[tokio::test]
async fn native_identity_lookup_does_not_open_a_reservation_write_race() {
    let placement = Arc::new(std::sync::Mutex::new(None));
    let (app, jobs) = app_with_race_and_roster(
        Some(no_aliases()),
        Arc::new(std::sync::Mutex::new(None)),
        Some(Arc::new(NativeIdentityRace {
            placement: placement.clone(),
        })),
    );
    let (car, _) = held_car(&jobs, 1509, json!({})).await;
    let step = jobs
        .list_steps(&JobId::from_uuid(car))
        .await
        .unwrap()
        .remove(0);
    *placement.lock().unwrap() = Some((jobs.clone(), step.id));
    let events = jobs.recorded_events().len();
    let (status, text) = metadata_patch(
        &app,
        &jobs,
        "emp-david",
        car,
        json!({"releaser":"emp-native", "note":"must not land"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(text.contains("step_changed"), "{text}");
    assert!(
        placement.lock().unwrap().is_none(),
        "identity read was reached"
    );
    let after = review_md(&jobs, car).await;
    assert_eq!(after["releaser"], "emp-concurrent");
    assert!(after.get("note").is_none());
    assert_eq!(jobs.recorded_events().len(), events + 1);
}

#[async_trait::async_trait]
impl boss_jobs::owner_resolution::RosterLookup for NativeReservationRoster {
    async fn active_holders(&self, _: &str) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
    async fn is_active_employee(&self, _: &str) -> Result<bool, String> {
        Ok(false) // Deliberately inactive: not an identity absence.
    }
    async fn native_person_exists(&self, _: &str) -> Result<bool, String> {
        self.person.clone()
    }
}

#[tokio::test]
async fn native_reservations_keep_their_bytes_and_people_outrank_unrelated_aliases() {
    use boss_jobs::agents::AgentsRegistry;
    for (actor, person) in [
        ("agent-owner", false),
        ("emp-inactive", true),
        ("person@example.invalid", true),
        ("automation:fixture", false),
    ] {
        let actors = Arc::new(
            boss_jobs::agents::InMemoryAgents::new()
                .with_agent("agent-owner", ["person@example.invalid"]),
        );
        actors
            .declare_automations(
                &[boss_jobs::agents::AutomationActor {
                    id: "automation:fixture".into(),
                    role: "platform-admin".into(),
                    description: "native reservation fixture".into(),
                    signs_for: None,
                    access_tier: None,
                    station: None,
                }],
                &boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::Automation("fixture".into()),
                ),
            )
            .await
            .unwrap();
        let (app, jobs) = app_with_race_and_roster(
            Some(actors),
            Arc::new(std::sync::Mutex::new(None)),
            Some(Arc::new(NativeReservationRoster { person: Ok(person) })),
        );
        let (car, _) = held_car(&jobs, 1502, json!({})).await;
        let (status, text) =
            metadata_patch(&app, &jobs, "emp-david", car, json!({"releaser":actor})).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{actor}: {text}");
        assert_eq!(review_md(&jobs, car).await["releaser"], actor);
    }
}

#[tokio::test]
async fn unknown_identity_refuses_new_reservations_but_not_unchanged_legacy_metadata() {
    for person in [None, Some(Err("person service unavailable".into()))] {
        let actors = Arc::new(
            boss_jobs::agents::InMemoryAgents::new()
                .with_agent("agent-owner", ["owner@example.invalid"]),
        );
        let (app, jobs) = app_with_race_and_roster(
            Some(actors),
            Arc::new(std::sync::Mutex::new(None)),
            person.map(|person| {
                Arc::new(NativeReservationRoster { person })
                    as Arc<dyn boss_jobs::owner_resolution::RosterLookup>
            }),
        );
        let (car, _) = held_car(&jobs, 1503, json!({"releaser":"legacy@example.invalid"})).await;
        // Unrelated annotations and identical legacy bytes are not a
        // correction act and never ask the unavailable person adapter.
        for patch in [
            json!({"note":"retained"}),
            json!({"releaser":"legacy@example.invalid", "note":"same"}),
        ] {
            assert_eq!(
                metadata_patch(&app, &jobs, "emp-david", car, patch).await.0,
                StatusCode::NO_CONTENT
            );
        }
        let (fresh, _) = held_car(&jobs, 1504, json!({})).await;
        let before = review_md(&jobs, fresh).await;
        let events = jobs.recorded_events().len();
        let (status, text) = metadata_patch(
            &app,
            &jobs,
            "emp-david",
            fresh,
            json!({"releaser":"owner@example.invalid", "hold":"new"}),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        assert_eq!(review_md(&jobs, fresh).await, before);
        assert_eq!(jobs.recorded_events().len(), events);
    }
}

#[tokio::test]
async fn malformed_or_unestablished_native_reservations_write_nothing() {
    for asked in [
        json!(""),
        json!(" padded "),
        json!(true),
        json!(false),
        json!(42),
        json!({"id":"agent-owner"}),
        json!(["agent-owner"]),
        json!("unknown"),
    ] {
        let (app, jobs) = app_with_race_and_roster(
            Some(no_aliases()),
            Arc::new(std::sync::Mutex::new(None)),
            Some(Arc::new(NativeReservationRoster { person: Ok(false) })),
        );
        let (car, _) = held_car(&jobs, 1505, json!({})).await;
        let before = review_md(&jobs, car).await;
        let events = jobs.recorded_events().len();
        let (status, text) = metadata_patch(
            &app,
            &jobs,
            "emp-david",
            car,
            json!({"releaser":asked, "hold":"new"}),
        )
        .await;
        assert!(status.is_client_error(), "{text}");
        assert_eq!(review_md(&jobs, car).await, before);
        assert_eq!(jobs.recorded_events().len(), events);
    }
}

#[tokio::test]
async fn a_known_native_person_does_not_depend_on_the_agent_registry() {
    let (app, jobs) = app_with_race_and_roster(
        None,
        Arc::new(std::sync::Mutex::new(None)),
        Some(Arc::new(NativeReservationRoster { person: Ok(true) })),
    );
    let (car, _) = held_car(&jobs, 1506, json!({})).await;
    assert_eq!(
        metadata_patch(
            &app,
            &jobs,
            "emp-david",
            car,
            json!({"releaser":"native-person"})
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(review_md(&jobs, car).await["releaser"], "native-person");
}

#[tokio::test]
async fn a_native_agent_is_not_a_fallback_for_an_unread_person_boundary() {
    let actors = Arc::new(boss_jobs::agents::InMemoryAgents::new().with_agent("agent-owner", []));
    let (app, jobs) = app_with_actors(Some(actors));
    let (car, _) = held_car(&jobs, 1510, json!({})).await;
    let before = review_md(&jobs, car).await;
    let events = jobs.recorded_events().len();
    let (status, text) = metadata_patch(
        &app,
        &jobs,
        "emp-david",
        car,
        json!({"releaser":"agent-owner"}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    assert_eq!(review_md(&jobs, car).await, before);
    assert_eq!(jobs.recorded_events().len(), events);
}

#[tokio::test]
async fn missing_or_unavailable_agent_identity_is_not_an_empty_registry() {
    let unavailable: Arc<dyn boss_jobs::agents::AgentsRegistry> = Arc::new(NativeAliases {
        inner: boss_jobs::agents::InMemoryAgents::new(),
        race: Arc::new(std::sync::Mutex::new(None)),
        unavailable: true,
    });
    for agents in [None, Some(unavailable)] {
        let (app, jobs) = app_with_race_and_roster(
            agents,
            Arc::new(std::sync::Mutex::new(None)),
            Some(Arc::new(NativeReservationRoster { person: Ok(false) })),
        );
        let (car, _) = held_car(&jobs, 1507, json!({})).await;
        let before = review_md(&jobs, car).await;
        let events = jobs.recorded_events().len();
        assert_eq!(
            metadata_patch(
                &app,
                &jobs,
                "emp-david",
                car,
                json!({"releaser":"agent-unknown"})
            )
            .await
            .0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(review_md(&jobs, car).await, before);
        assert_eq!(jobs.recorded_events().len(), events);
    }
}

#[tokio::test]
async fn conditional_completion_evidence_cannot_admit_an_alias_reservation() {
    let agents = Arc::new(
        boss_jobs::agents::InMemoryAgents::new()
            .with_agent("agent-owner", ["owner@example.invalid"]),
    );
    let (app, jobs) = app_with_race_and_roster(
        Some(agents),
        Arc::new(std::sync::Mutex::new(None)),
        Some(Arc::new(NativeReservationRoster { person: Ok(false) })),
    );
    let (car, _) = held_car(&jobs, 1508, json!({})).await;
    let before = jobs
        .list_steps(&JobId::from_uuid(car))
        .await
        .unwrap()
        .remove(0);
    let events = jobs.recorded_events().len();
    let response = app.oneshot(Request::builder().method("POST")
        .uri(format!("/api/jobs/{car}/steps/{}/complete-if", before.id))
        .header("content-type", "application/json").header("x-boss-user", caller("emp-david"))
        .body(Body::from(json!({"operation_id":Uuid::new_v4(),
            "expected":{"status":"active","assignee_id":null},
            "evidence":{"releaser":"owner@example.invalid", "pr_url":"https://example.invalid/pr/1"}}).to_string()))
        .unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let after = jobs.get_step(&before.id).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert_eq!(jobs.recorded_events().len(), events);
}

/// The first-record door is the other way a caller writes one step key.
/// It takes neither a reservation nor a correction's record, whoever
/// asks: not an alias, not a native id, not the person who may approve.
#[tokio::test]
async fn the_first_record_door_admits_no_reservation_and_no_correction() {
    for actor in ["emp-david", "agent-owner"] {
        for (key, value) in [
            ("releaser", json!("owner@example.invalid")),
            ("releaser", json!("agent-owner")),
            (
                "releaser_correction",
                json!({"approval": Uuid::nil().to_string(), "to": "agent-owner"}),
            ),
        ] {
            let (app, jobs) = app_with_race_and_roster(
                Some(Arc::new(
                    boss_jobs::agents::InMemoryAgents::new()
                        .with_agent("agent-owner", ["owner@example.invalid"]),
                )),
                Arc::new(std::sync::Mutex::new(None)),
                Some(Arc::new(NativeReservationRoster { person: Ok(false) })),
            );
            let (car, _) = held_car(&jobs, 1511, json!({})).await;
            let step = jobs
                .list_steps(&JobId::from_uuid(car))
                .await
                .unwrap()
                .remove(0);
            let events = jobs.recorded_events().len();
            let response = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!(
                            "/api/jobs/{car}/steps/{}/metadata/records",
                            step.id
                        ))
                        .header("content-type", "application/json")
                        .header("x-boss-user", caller(actor))
                        .body(Body::from(
                            json!({"key": key, "value": value, "expected_absence": true})
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8_lossy(&body);
            assert_eq!(status, StatusCode::CONFLICT, "{actor} {key}: {text}");
            assert_eq!(review_md(&jobs, car).await, step.metadata, "{actor} {key}");
            assert_eq!(jobs.recorded_events().len(), events, "{actor} {key}");
        }
    }
}

/// A correction's record spends its approval, so no merge plants one
/// beforehand or takes one away afterwards.
#[tokio::test]
async fn an_ordinary_merge_neither_plants_nor_removes_a_corrections_record() {
    let (app, jobs) = app();
    let mark = json!({"releaser_correction": {"approval": "spent"}});
    let (with, _) = held_car(&jobs, 1512, mark.clone()).await;
    let (without, _) = held_car(&jobs, 1513, json!({})).await;
    for (car, patch) in [
        (with, json!({"releaser_correction": null})),
        (
            with,
            json!({"releaser_correction": {"approval": "another"}}),
        ),
        (without, mark),
    ] {
        let before = review_md(&jobs, car).await;
        let (status, text) = metadata_patch(&app, &jobs, "emp-david", car, patch).await;
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        assert!(text.contains("releaser_correction"), "{text}");
        assert_eq!(review_md(&jobs, car).await, before);
    }
}
