//! The CREATE journal's tests, ported with it from the saved ref at
//! 4409719770 (68e53553 S4). Where the ref asked `ServingOwner::try_quiesce`
//! whether work still held the owner, these read the owner's lock holders:
//! main has no quiescent owner yet.
use super::*;

pub(super) async fn group_authority(
    store: &Arc<FileBoundStore>,
) -> Arc<dyn boss_jobs::credentials::generation::GenerationAuthority> {
    use boss_jobs::credentials::broker_stage::{StageKeys, Terms, TrustedKey};
    struct NoKeys;
    impl StageKeys for NoKeys {
        fn trusted(&self) -> Result<Vec<TrustedKey>, String> {
            Err("no token is needed to reserve native custody".into())
        }
    }
    signed_group_authority(
        store,
        Terms {
            issuer: "https://issuer.invalid".into(),
            audience: "boss-managed-cache-collection".into(),
            namespace: "boss-dev".into(),
            service_account: "boss-managed-cache-collector".into(),
        },
        Arc::new(NoKeys),
    )
    .await
}

pub(super) async fn signed_group_authority(
    store: &Arc<FileBoundStore>,
    terms: boss_jobs::credentials::broker_stage::Terms,
    keys: Arc<dyn boss_jobs::credentials::broker_stage::StageKeys>,
) -> Arc<boss_jobs::credentials::generation::files::ServingAuthority> {
    let generation = uuid::Uuid::new_v4();
    store.reserve(generation).await.unwrap();
    Arc::new(
        store
            .generation_authority(generation)
            .await
            .unwrap()
            .serving(terms, keys)
            .unwrap(),
    )
}

/// A loopback client with no proxy, no redirect and no retry, so one
/// native attempt is one wire request.
fn loopback(token: &str) -> HttpPodReader {
    HttpPodReader {
        client: reqwest::Client::builder()
            .retry(reqwest::retry::never())
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        token: token.into(),
    }
}

#[tokio::test]
async fn original_group_reservation_holds_its_real_generation_seal_before_any_native_attempt() {
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let intent =
        serde_json::json!({"run":run,"nonce":nonce,"creates":{"workspace":workspace(run)}});
    let _group = Group::reserve(store, owner, run, nonce, intent, authority.clone())
        .await
        .unwrap();
    assert!(
        authority.seal().await.is_err(),
        "a reserved native group must hold its actual generation seal"
    );
    authority.cancel_compute_group(run).await.unwrap();
    authority.seal().await.unwrap();
}

#[tokio::test]
async fn cancellation_before_native_start_closes_the_generation_and_never_posts() {
    struct Native(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl NativeCreate for Native {
        async fn create(
            &self,
            _: Object,
            _: uuid::Uuid,
            request: Value,
        ) -> Result<NativeOriginal, Refused> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(original(request, b"must not be sent"))
        }
    }
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let intent =
        serde_json::json!({"run":run,"nonce":nonce,"creates":{"workspace":workspace(run)}});
    let group = Arc::new(
        Group::reserve(store, owner, run, nonce, intent, authority.clone())
            .await
            .unwrap(),
    );
    authority.cancel_compute_group(run).await.unwrap();
    authority.seal().await.unwrap();
    let native = Arc::new(Native(std::sync::atomic::AtomicUsize::new(0)));
    assert!(
        group
            .perform(Object::Workspace, native.clone())
            .await
            .is_err()
    );
    assert_eq!(native.0.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn resume_reads_owned_original_without_reconstructing_or_resetting_attempts() {
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let intent = serde_json::json!({"run":run,"nonce":nonce,"execution":"original command"});
    let group = Group::reserve(
        store.clone(),
        owner.clone(),
        run,
        nonce,
        intent,
        authority.clone(),
    )
    .await
    .unwrap();
    let original = group.original.clone();
    group.reserve_attempt(Object::Workspace).await.unwrap();
    group
        .retain_response(Object::Workspace, b"whole retained native original")
        .await
        .unwrap();
    group.reserve_attempt(Object::Job).await.unwrap();
    drop(group);
    let reopened = Group::resume(store.clone(), owner.clone(), run, nonce, authority.clone())
        .await
        .unwrap();
    assert_eq!(reopened.original, original);
    assert_eq!(
        reopened.response(Object::Workspace).await.unwrap().unwrap(),
        b"whole retained native original"
    );
    assert_eq!(reopened.response(Object::Job).await.unwrap(), None);
    assert!(reopened.reserve_attempt(Object::Workspace).await.is_err());
    assert!(reopened.reserve_attempt(Object::Job).await.is_err());
    assert!(
        Group::resume(
            store.clone(),
            owner.clone(),
            run,
            uuid::Uuid::new_v4(),
            authority.clone()
        )
        .await
        .is_err()
    );
    assert!(
        Group::resume(
            store.clone(),
            owner.clone(),
            uuid::Uuid::new_v4(),
            nonce,
            authority.clone()
        )
        .await
        .is_err()
    );
    let other_generation = group_authority(&store).await;
    assert!(
        Group::resume(store, owner, run, nonce, other_generation)
            .await
            .is_err()
    );
    assert!(
        authority.seal().await.is_err(),
        "unresolved custody still holds its actual generation"
    );
}

#[tokio::test]
async fn resumed_unknown_native_attempt_never_reposts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Native(AtomicUsize);
    #[async_trait]
    impl NativeCreate for Native {
        async fn create(
            &self,
            _: Object,
            _: uuid::Uuid,
            request: Value,
        ) -> Result<NativeOriginal, Refused> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(original(request, b"must not be sent"))
        }
    }
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let intent =
        serde_json::json!({"run":run,"nonce":nonce,"creates":{"workspace":workspace(run)}});
    let group = Group::reserve(
        store.clone(),
        owner.clone(),
        run,
        nonce,
        intent,
        authority.clone(),
    )
    .await
    .unwrap();
    group.reserve_attempt(Object::Workspace).await.unwrap();
    drop(group);
    let resumed = Arc::new(
        Group::resume(store, owner, run, nonce, authority)
            .await
            .unwrap(),
    );
    let native = Arc::new(Native(AtomicUsize::new(0)));
    assert!(
        resumed
            .clone()
            .perform(Object::Workspace, native.clone())
            .await
            .is_err()
    );
    assert_eq!(native.0.load(Ordering::SeqCst), 0);
    assert_eq!(resumed.response(Object::Workspace).await.unwrap(), None);
}

/// A process killed between keeping the intent and registering it leaves a
/// whole intent its generation does not know. The next owner's resume
/// registers it. A part under that name, which no write here leaves, is
/// accepted by no resume (68e53553 S4).
#[tokio::test]
async fn an_intent_kept_but_not_registered_is_finished_by_resume() {
    for whole in [true, false] {
        let store =
            Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
        let owner = store.serving_owner().await.unwrap();
        let authority = group_authority(&store).await;
        let (run, nonce) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let intent = serde_json::json!({"run":run,"nonce":nonce});
        let plan = Group::plan(
            store.clone(),
            owner.clone(),
            run,
            nonce,
            intent,
            authority.clone(),
        )
        .await
        .unwrap();
        let mut kept = plan.0.original.clone();
        if !whole {
            kept.truncate(kept.len() / 2);
        }
        store
            .filesystem(move |root, uid| retain(root, &Group::file(run), &kept, uid))
            .await
            .unwrap();
        let resumed = Group::resume(store, owner, run, nonce, authority.clone()).await;
        assert_eq!(resumed.is_ok(), whole);
        assert_eq!(
            authority.seal().await.is_err(),
            whole,
            "only a registered group holds its generation open"
        );
    }
}

/// A run's one intent is kept whole and never replaced: the same one asked
/// for again is accepted as it stands, and any other is refused. Neither
/// leaves a staging part.
#[tokio::test]
async fn a_kept_intent_is_accepted_again_and_replaced_by_no_other() {
    let (store, root) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    let store = Arc::new(store);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let (run, nonce) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let plan = |command: &str| {
        Group::plan(
            store.clone(),
            owner.clone(),
            run,
            nonce,
            serde_json::json!({"run":run,"nonce":nonce,"command":command}),
            authority.clone(),
        )
    };
    let groups = || {
        std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("launch-group-"))
            .collect::<Vec<_>>()
    };
    let kept = plan("original").await.unwrap().keep().await.unwrap();
    for (command, accepted) in [("original", true), ("another", false)] {
        let again = plan(command).await.unwrap().keep().await;
        assert_eq!(again.is_ok(), accepted, "{command}");
        assert_eq!(groups(), [Group::file(run)], "{command}");
        assert_eq!(
            std::fs::read(root.join(Group::file(run))).unwrap(),
            kept.original,
            "{command}"
        );
    }
    // One kept and never registered: its generation knows no intent to
    // compare, so only the kept bytes can refuse another.
    let unregistered = group_authority(&store).await;
    let (run, nonce) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let plan = |command: &str| {
        Group::plan(
            store.clone(),
            owner.clone(),
            run,
            nonce,
            serde_json::json!({"run":run,"nonce":nonce,"command":command}),
            unregistered.clone(),
        )
    };
    let bytes = plan("original").await.unwrap().0.original;
    store
        .filesystem(move |root, uid| retain(root, &Group::file(run), &bytes, uid))
        .await
        .unwrap();
    assert!(plan("another").await.unwrap().keep().await.is_err());
    unregistered.seal().await.unwrap();
}

/// A journal handle opens only under the producer that reserved its
/// generation, through the owner that holds the installation now. A
/// generation this installation never reserved is refused before any
/// intent is written.
#[tokio::test]
async fn a_group_is_reserved_only_under_the_producer_of_its_own_generation() {
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let foreign_store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let foreign = group_authority(&foreign_store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let intent = serde_json::json!({"run":run,"nonce":nonce});
    assert!(
        Group::reserve(
            store.clone(),
            owner.clone(),
            run,
            nonce,
            intent.clone(),
            foreign
        )
        .await
        .is_err(),
        "another installation's generation reserved a group here"
    );
    let foreign_owner = foreign_store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    assert!(
        Group::reserve(
            store.clone(),
            foreign_owner,
            run,
            nonce,
            intent.clone(),
            authority.clone()
        )
        .await
        .is_err(),
        "another installation's owner reserved a group here"
    );
    assert!(
        Group::reserve(store, owner, run, nonce, intent, authority)
            .await
            .is_ok()
    );
}

#[test]
fn original_job_creation_uses_the_existing_complete_native_default_validator() {
    let run = uuid::Uuid::new_v4();
    let request = job(run);
    let mut created = request.clone();
    created["metadata"]["uid"] = serde_json::json!(uuid::Uuid::new_v4());
    created["metadata"]["resourceVersion"] = serde_json::json!("native-job:1");
    let mut original = original(request.clone(), &serde_json::to_vec(&created).unwrap());
    original.reply.target = Object::Job.target(&request, run).unwrap();
    assert_eq!(
        original.created_object(Object::Job, run, &request).unwrap(),
        created
    );
    assert!(
        original
            .created_object(Object::Job, uuid::Uuid::new_v4(), &request)
            .is_err(),
        "another run's group accepted this run's Job"
    );
    for change in [
        "image",
        "deadline",
        "sidecar",
        "service-account",
        "defaults",
    ] {
        let mut changed = created.clone();
        match change {
            "image" => {
                changed["spec"]["template"]["spec"]["containers"][0]["image"] =
                    serde_json::json!("different-image")
            }
            "deadline" => changed["spec"]["activeDeadlineSeconds"] = serde_json::json!(9999),
            "sidecar" => changed["spec"]["template"]["spec"]["containers"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"name":"unexpected"})),
            "service-account" => {
                changed["spec"]["template"]["spec"]["serviceAccountName"] =
                    serde_json::json!("boss")
            }
            "defaults" => changed["spec"]["parallelism"] = serde_json::json!(2),
            _ => unreachable!(),
        }
        original.reply.body = serde_json::to_vec(&changed).unwrap();
        assert!(
            original.created_object(Object::Job, run, &request).is_err(),
            "{change} changed the exact native Job"
        );
    }
}

#[test]
fn only_complete_original_201_with_the_exact_fixed_spec_can_supply_a_created_object() {
    let run = uuid::Uuid::new_v4();
    let request = workspace(run);
    let mut created = request.clone();
    created["metadata"]["uid"] = serde_json::json!(uuid::Uuid::new_v4());
    created["metadata"]["resourceVersion"] = serde_json::json!("native-original:1");
    created["spec"]["volumeName"] = serde_json::json!("native-bound-volume");
    let original = original(request.clone(), &serde_json::to_vec(&created).unwrap());
    assert_eq!(
        original
            .created_object(Object::Workspace, run, &request)
            .unwrap(),
        created
    );
    assert!(
        original
            .created_object(Object::Workspace, uuid::Uuid::new_v4(), &request)
            .is_err(),
        "another run's group accepted this run's workspace"
    );
    for change in [
        "get",
        "accepted",
        "exists",
        "partial",
        "uid",
        "version",
        "name",
        "namespace",
        "spec",
        "owner",
        "target",
        "request",
        "truncated",
    ] {
        let mut observed: NativeOriginal =
            serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
        let mut body = created.clone();
        match change {
            "get" => observed.reply.status = Some(200),
            "accepted" => observed.reply.status = Some(202),
            "exists" => observed.reply.status = Some(409),
            "partial" => {
                observed.reply.error = Some("transport ended before its declared body".into())
            }
            "uid" => body["metadata"]["uid"] = serde_json::json!(uuid::Uuid::nil()),
            "version" => body["metadata"]["resourceVersion"] = serde_json::json!(""),
            "name" => body["metadata"]["name"] = serde_json::json!("replacement-workspace"),
            "namespace" => body["metadata"]["namespace"] = serde_json::json!("other"),
            "spec" => body["spec"]["resources"]["requests"]["storage"] = serde_json::json!("100Gi"),
            "owner" => {
                body["metadata"]["ownerReferences"] =
                    serde_json::json!([{"uid":"compute-can-garbage-collect-evidence"}])
            }
            "target" => observed.reply.target = Target::ComputeJob("foreign-job".into()),
            "request" => observed.request = b"different native request".to_vec(),
            // A 201 closed early with no length kept no error: only its body
            // can tell (review ce0c9155 B3).
            "truncated" => (),
            _ => unreachable!(),
        }
        observed.reply.body = serde_json::to_vec(&body).unwrap();
        if change == "truncated" {
            let kept = observed.reply.body.len() / 2;
            observed.reply.body.truncate(kept);
        }
        assert!(
            observed
                .created_object(Object::Workspace, run, &request)
                .is_err(),
            "{change} supplied creation proof"
        );
    }
}

/// The largest record the journal can keep fits the store that reads it
/// back: the largest request it sends, beside the largest reply a capture
/// keeps, with a 4 KiB transport error. Without the request bound a POST
/// could be sent whose reply the store then refused to keep.
#[test]
fn the_largest_create_record_fits_the_protected_store() {
    use super::super::super::observer::{NATIVE_BODY_LIMIT, NATIVE_HEADERS_LIMIT};
    let value = vec![0xff; (NATIVE_HEADERS_LIMIT - 9) / 4];
    let headers = vec![("x".to_owned(), value)];
    let measured = serde_json::to_vec(&headers).unwrap().len();
    assert!(measured <= NATIVE_HEADERS_LIMIT && measured + 8 > NATIVE_HEADERS_LIMIT);
    let completion = Completion::Original(NativeOriginal {
        request: vec![0xff; CREATE_REQUEST_LIMIT],
        reply: NativeReply {
            target: Target::Workspace("w".repeat(253)),
            status: Some(201),
            headers,
            body: vec![0xff; NATIVE_BODY_LIMIT],
            error: Some("e".repeat(4 * 1024)),
        },
    });
    let bytes = serde_json::to_vec(&completion).unwrap();
    assert!(
        bytes.len() as u64 <= LIMIT,
        "a {} byte record overflows the store's {LIMIT}",
        bytes.len()
    );
    let run = uuid::Uuid::new_v4().to_string();
    let job = crate::launch_job::manifest(&crate::launch_job::Spec {
        run_id: &run,
        image: "registry.invalid/fixture@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        login_secret: "fixture-login",
        bound: std::time::Duration::from_secs(60),
        grace: std::time::Duration::from_secs(10),
    })
    .unwrap();
    assert!(serde_json::to_vec(&job).unwrap().len() <= CREATE_REQUEST_LIMIT / 2);
}

#[tokio::test]
async fn an_oversize_create_request_is_refused_before_its_attempt_is_reserved() {
    struct Native(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl NativeCreate for Native {
        async fn create(
            &self,
            _: Object,
            _: uuid::Uuid,
            request: Value,
        ) -> Result<NativeOriginal, Refused> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(original(request, b"must not be sent"))
        }
    }
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let mut request = workspace(run);
    request["metadata"]["annotations"] =
        serde_json::json!({"oversize": "a".repeat(CREATE_REQUEST_LIMIT)});
    let intent = serde_json::json!({"run":run,"nonce":nonce,"creates":{"workspace":request}});
    let group = Arc::new(
        Group::reserve(store, owner, run, nonce, intent, authority)
            .await
            .unwrap(),
    );
    let native = Arc::new(Native(std::sync::atomic::AtomicUsize::new(0)));
    assert!(
        group
            .clone()
            .perform(Object::Workspace, native.clone())
            .await
            .is_err()
    );
    assert_eq!(native.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    group
        .reserve_attempt(Object::Workspace)
        .await
        .expect("the refused request left its one attempt unspent");
}

/// Review 55ad3a96 F1 (68e53553): an object is named by the run the caller
/// owns, never by its request's label. For both objects the validator accepts
/// only the request's own run, and the native adapter refuses another run's
/// request before anything is sent: the address it is given listens nowhere,
/// so a request that got as far as sending would come back as a kept
/// transport failure, not a refusal.
#[tokio::test]
async fn both_objects_are_named_only_by_the_run_that_owns_them() {
    let run = uuid::Uuid::new_v4();
    let foreign = uuid::Uuid::new_v4();
    let native = loopback("synthetic-native-authority");
    for (object, request) in [(Object::Workspace, workspace(run)), (Object::Job, job(run))] {
        assert!(object.target(&request, run).is_ok(), "{}", object.name());
        // The control: the owning run's own request is sent, and its failed
        // connection is kept as a reply rather than refused.
        assert!(
            native
                .create_at(object, run, request.clone(), "http://127.0.0.1:9")
                .await
                .is_ok_and(|original| original.reply.error.is_some()),
            "{}",
            object.name()
        );
        for other in [foreign, uuid::Uuid::nil()] {
            assert!(
                object.target(&request, other).is_err(),
                "a {} labelled for {run} was named by {other}",
                object.name()
            );
            assert!(
                native
                    .create_at(object, other, request.clone(), "http://127.0.0.1:9")
                    .await
                    .is_err(),
                "the native adapter sent a {} labelled for {run} as {other}",
                object.name()
            );
        }
    }
}

/// Review 55ad3a96 F1 (68e53553): the journal starts the group and reserves
/// each attempt under the group's own run, so a create whose request names
/// another run would be recorded under an identity that does not own it. For
/// both objects it is refused before the durable start, before the attempt
/// is reserved and before the native call.
#[tokio::test]
async fn a_create_naming_another_run_is_refused_before_any_side_effect() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Native(AtomicUsize);
    #[async_trait]
    impl NativeCreate for Native {
        async fn create(
            &self,
            _: Object,
            _: uuid::Uuid,
            request: Value,
        ) -> Result<NativeOriginal, Refused> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(original(request, b"must not be sent"))
        }
    }
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let foreign = uuid::Uuid::new_v4();
    let intent = serde_json::json!({"run":run,"nonce":nonce,
        "creates":{"workspace":workspace(foreign),"job":job(foreign)}});
    let group = Arc::new(
        Group::reserve(store, owner, run, nonce, intent, authority.clone())
            .await
            .unwrap(),
    );
    let native = Arc::new(Native(AtomicUsize::new(0)));
    for object in [Object::Workspace, Object::Job] {
        assert!(
            group.clone().perform(object, native.clone()).await.is_err(),
            "a {} naming another run was performed",
            object.name()
        );
        assert!(
            !attempt_reserved(&group, object).await,
            "a {} naming another run reserved the group's attempt",
            object.name()
        );
    }
    assert_eq!(native.0.load(Ordering::SeqCst), 0, "a foreign run was sent");
    authority
        .cancel_compute_group(run)
        .await
        .expect("a refused create started the group's durable attempt");
    authority.seal().await.unwrap();
}

/// Whether the group's create-exclusive attempt file for `object` exists,
/// read the way `Group::response` opens a kept reply.
async fn attempt_reserved(group: &Group, object: Object) -> bool {
    let name = format!("launch-group-{}-{}-attempt.json", group.run, object.name());
    group
        .store
        .filesystem(move |root, _| match open(root, &name, OFlags::RDONLY) {
            Err(error) if error == rustix::io::Errno::NOENT => Ok(false),
            Err(_) => Err(Refused),
            Ok(_) => Ok(true),
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn transport_rejection_does_not_repost_a_native_create() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let app = axum::Router::new().route(
        "/api/v1/namespaces/boss-dev/persistentvolumeclaims",
        axum::routing::post(move || {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    "complete native refusal",
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let native = loopback("synthetic-native-authority");
    let run = uuid::Uuid::new_v4();
    let result = native
        .create_at(
            Object::Workspace,
            run,
            workspace(run),
            &format!("http://{address}"),
        )
        .await;
    server.abort();
    let _ = server.await;
    let original = result.unwrap();
    assert_eq!(original.reply.status, Some(503));
    assert_eq!(original.reply.body, b"complete native refusal");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the native transport sent another POST"
    );
}

#[tokio::test]
async fn a_short_native_create_response_preserves_partial_bytes_and_transport_failure() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
    let run = uuid::Uuid::new_v4();
    let request = workspace(run);
    let request_bytes = serde_json::to_vec(&request).unwrap();
    let length = request_bytes.len();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio::io::BufReader::new(socket);
        loop {
            let mut line = Vec::new();
            assert!(socket.read_until(b'\n', &mut line).await.unwrap() > 0);
            if line == b"\r\n" {
                break;
            }
        }
        let mut original = vec![0; length];
        socket.read_exact(&mut original).await.unwrap();
        socket.get_mut().write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 64\r\nX-Native-Original: partial-header\r\nConnection: close\r\n\r\npartial native\0\xff").await.unwrap();
        socket.get_mut().shutdown().await.unwrap();
        original
    });
    let native = loopback("synthetic-native-authority");
    let original = native
        .create_at(
            Object::Workspace,
            run,
            request,
            &format!("http://{address}"),
        )
        .await
        .unwrap();
    assert_eq!(server.await.unwrap(), request_bytes);
    assert_eq!(original.request, request_bytes);
    assert_eq!(original.reply.status, Some(201));
    assert_eq!(original.reply.body, b"partial native\0\xff");
    assert!(
        original.reply.error.is_some(),
        "partial transport is not a successful creation original"
    );
    assert!(
        original
            .reply
            .headers
            .iter()
            .any(|(name, bytes)| name == "x-native-original" && bytes == b"partial-header")
    );
}

fn workspace(run: uuid::Uuid) -> Value {
    let run = run.to_string();
    crate::launch_job::workspace_manifest(&crate::launch_job::Spec {
        run_id: &run,
        image: "registry.invalid/fixture@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        login_secret: "fixture-login",
        bound: std::time::Duration::from_secs(60),
        grace: std::time::Duration::from_secs(10),
    })
}

fn job(run: uuid::Uuid) -> Value {
    let run = run.to_string();
    crate::launch_job::manifest(&crate::launch_job::Spec {
        run_id: &run,
        image: "registry.invalid/fixture@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        login_secret: "fixture-login",
        bound: std::time::Duration::from_secs(60),
        grace: std::time::Duration::from_secs(10),
    })
    .unwrap()
}

fn original(request: Value, body: &[u8]) -> NativeOriginal {
    let name = request["metadata"]["name"]
        .as_str()
        .unwrap_or("fixture-workspace")
        .to_owned();
    NativeOriginal {
        request: serde_json::to_vec(&request).unwrap(),
        reply: NativeReply {
            target: Target::Workspace(name),
            status: Some(201),
            headers: vec![("x-native-original".into(), vec![0xff])],
            body: body.to_vec(),
            error: None,
        },
    }
}

#[tokio::test]
async fn native_http_create_copies_actual_request_bytes_and_whole_response() {
    use axum::{
        body::Bytes,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = requests.clone();
    let app = axum::Router::new().route(
        "/api/v1/namespaces/boss-dev/persistentvolumeclaims",
        post(move |headers: HeaderMap, body: Bytes| {
            let captured = captured.clone();
            async move {
                captured.lock().unwrap().push((headers, body.to_vec()));
                (
                    StatusCode::CREATED,
                    [("x-native-original", "complete-header")],
                    b"complete native response\0\xff".to_vec(),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let native = loopback("synthetic-native-authority");
    let run = uuid::Uuid::new_v4();
    let request = workspace(run);
    let result = native
        .create_at(
            Object::Workspace,
            run,
            request.clone(),
            &format!("http://{address}"),
        )
        .await;
    server.abort();
    let _ = server.await;
    let original = result.unwrap();
    let captured = requests.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(
        captured[0].0["authorization"],
        "Bearer synthetic-native-authority"
    );
    assert_eq!(captured[0].1, original.request);
    assert_eq!(original.request, serde_json::to_vec(&request).unwrap());
    assert_eq!(original.reply.status, Some(201));
    assert_eq!(original.reply.body, b"complete native response\0\xff");
    assert!(original.reply.error.is_none());
    assert!(
        original
            .reply
            .headers
            .iter()
            .any(|(name, bytes)| name == "x-native-original" && bytes == b"complete-header")
    );
    assert!(original.reply.target == Object::Workspace.target(&request, run).unwrap());
}

#[tokio::test]
async fn a_cross_resource_native_reply_is_retained_but_never_acknowledged_or_reposted() {
    struct Native;
    #[async_trait]
    impl NativeCreate for Native {
        async fn create(
            &self,
            _: Object,
            _: uuid::Uuid,
            request: Value,
        ) -> Result<NativeOriginal, Refused> {
            let mut reply = original(request, b"wrong native resource original");
            reply.reply.target = Target::ComputeJob("foreign-job".into());
            Ok(reply)
        }
    }
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let intent =
        serde_json::json!({"run":run,"nonce":nonce,"creates":{"workspace":workspace(run)}});
    let group = Arc::new(
        Group::reserve(store, owner, run, nonce, intent, authority.clone())
            .await
            .unwrap(),
    );
    assert!(
        group
            .clone()
            .perform(Object::Workspace, Arc::new(Native))
            .await
            .is_err()
    );
    assert!(group.response(Object::Workspace).await.unwrap().is_some());
    assert!(
        group
            .perform(Object::Workspace, Arc::new(Native))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn missing_fixed_create_request_refuses_before_native_effect() {
    struct Native(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl NativeCreate for Native {
        async fn create(
            &self,
            _: Object,
            _: uuid::Uuid,
            request: Value,
        ) -> Result<NativeOriginal, Refused> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(original(request, b"unexpected native response"))
        }
    }
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let intent =
        serde_json::json!({"run":run,"nonce":nonce,"execution":"no derived native request"});
    let group = Arc::new(
        Group::reserve(store, owner, run, nonce, intent, authority.clone())
            .await
            .unwrap(),
    );
    let native = Arc::new(Native(std::sync::atomic::AtomicUsize::new(0)));
    assert!(
        group
            .perform(Object::Workspace, native.clone())
            .await
            .is_err()
    );
    assert_eq!(native.0.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancelled_create_waiter_keeps_actual_owner_and_native_original() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Native {
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        calls: AtomicUsize,
        expected: Value,
    }
    #[async_trait]
    impl NativeCreate for Native {
        async fn create(
            &self,
            _: Object,
            _: uuid::Uuid,
            request: Value,
        ) -> Result<NativeOriginal, Refused> {
            assert_eq!(request, self.expected);
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            self.release.notified().await;
            Ok(original(request, b"complete native create original\0\xff"))
        }
    }
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let request = workspace(run);
    let intent = serde_json::json!({"run":run,"nonce":nonce,"execution":"fixed synthetic compute",
        "creates":{"workspace":request}});
    let group = Arc::new(
        Group::reserve(
            store.clone(),
            owner.clone(),
            run,
            nonce,
            intent.clone(),
            authority.clone(),
        )
        .await
        .unwrap(),
    );
    let native = Arc::new(Native {
        entered: Default::default(),
        release: Default::default(),
        calls: AtomicUsize::new(0),
        expected: request,
    });
    let waiter = tokio::spawn(group.clone().perform(Object::Workspace, native.clone()));
    tokio::time::timeout(std::time::Duration::from_secs(1), native.entered.notified())
        .await
        .unwrap();
    assert!(authority.cancel_compute_group(run).await.is_err());
    assert!(authority.seal().await.is_err());
    waiter.abort();
    match waiter.await {
        Err(join) => assert!(join.is_cancelled()),
        Ok(_) => panic!("native waiter finished before its release"),
    }
    drop(group);
    assert!(
        owner.holders() > 1,
        "cancelled waiter abandoned the native callback owner"
    );
    native.release.notify_one();
    let group = Arc::new(
        Group::reserve(store, owner, run, nonce, intent, authority.clone())
            .await
            .unwrap(),
    );
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if group.response(Object::Workspace).await.unwrap().is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let replay = group
        .perform(Object::Workspace, native.clone())
        .await
        .unwrap();
    assert_eq!(replay.reply.body, b"complete native create original\0\xff");
    assert_eq!(native.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn original_create_is_retained_before_ack_and_unknown_never_posts_again() {
    let store =
        Arc::new(crate::handlers::managed_collector_tls::tests::launch_group_fixture().await);
    let owner = store.serving_owner().await.unwrap();
    let authority = group_authority(&store).await;
    let run = uuid::Uuid::new_v4();
    let nonce = uuid::Uuid::new_v4();
    let intent = serde_json::json!({"run":run,"nonce":nonce,"execution":"synthetic fixed command"});
    let group = Group::reserve(
        store,
        owner.clone(),
        run,
        nonce,
        intent.clone(),
        authority.clone(),
    )
    .await
    .unwrap();
    let original = b"native binary original\0\xff".to_vec();
    group.reserve_attempt(Object::Workspace).await.unwrap();
    assert!(group.reserve_attempt(Object::Workspace).await.is_err());
    group
        .retain_response(Object::Workspace, &original)
        .await
        .unwrap();
    assert_eq!(
        group.response(Object::Workspace).await.unwrap(),
        Some(original)
    );
    assert!(group.reserve_attempt(Object::Workspace).await.is_err());
    // A durable reservation with no response is UNKNOWN, including after
    // reopening the exact group. It never becomes permission to POST.
    group.reserve_attempt(Object::Job).await.unwrap();
    let replay = Group::reserve(
        group.store.clone(),
        owner.clone(),
        run,
        nonce,
        intent.clone(),
        authority.clone(),
    )
    .await
    .unwrap();
    assert!(replay.reserve_attempt(Object::Job).await.is_err());
    assert_eq!(replay.response(Object::Job).await.unwrap(), None);
    assert!(
        Group::reserve(
            group.store.clone(),
            owner.clone(),
            run,
            uuid::Uuid::new_v4(),
            intent.clone(),
            authority.clone()
        )
        .await
        .is_err()
    );
    let mut changed = intent;
    changed["execution"] = serde_json::json!("changed command");
    assert!(
        Group::reserve(
            group.store.clone(),
            owner.clone(),
            run,
            nonce,
            changed,
            authority.clone()
        )
        .await
        .is_err()
    );
    // Both journal handles still hold the installation: a successor cannot
    // take it while either can still write.
    assert!(owner.holders() > 2);
}
