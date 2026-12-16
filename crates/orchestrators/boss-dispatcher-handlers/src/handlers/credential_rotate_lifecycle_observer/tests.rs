//! The lifecycle observer credential's first mint, driven against the
//! REAL observer credential door.
//!
//! The Secret store writes every key it holds into a directory as a file,
//! the way kubelet projects a Secret volume, and the jobs-API stub mounts
//! `boss_jobs::observer_credential::mount` over that same directory — so
//! every "verified by effect" below is the production door resolving a
//! value the handler minted, and every "not yet" is the door not seeing a
//! write the mount has not propagated (`lag`, kubelet's 60-90 s).

use super::*;
use crate::handlers::credential_subject::stub::{About, steerings};
use boss_dispatcher::rules::handler::{Handler, InvocationContext};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

pub(in crate::handlers) const NS: &str = "boss";
const SECRET: &str = "lifecycle-observer-credential";
const CREDENTIAL: &str = "lifecycle-observer-credential-factory-loop";
pub(in crate::handlers) const ADAPTER: &str = "factory-loop";
pub(in crate::handlers) const JOB: &str = "7bfa8db1-0000-4000-8000-000000000001";
pub(in crate::handlers) const OTHER_JOB: &str = "7bfa8db1-0000-4000-8000-000000000002";
pub(in crate::handlers) const PERSON: &str = "emp-david";

// A fake value, shaped like the broker's (43 characters, base64url).
pub(in crate::handlers) const OLD: &str = "oldOLDoldOLDoldOLDoldOLDoldOLDoldOLDold0001";

/// One door's credential as the fixtures below present it: the Secret its
/// handler writes, the credential a packet rotates, the registry row, and
/// the REAL door of the jobs API over the directory the Secret projects
/// into. The launcher's tests drive the same fixtures through its door.
pub(in crate::handlers) struct Family {
    pub secret: &'static str,
    pub credential: &'static str,
    pub kind: &'static str,
    pub principal: &'static str,
    pub rule: &'static str,
    pub mount: fn(axum::Router, PathBuf) -> axum::Router,
}

static FAMILY: Family = Family {
    secret: SECRET,
    credential: CREDENTIAL,
    kind: "lifecycle-observer-credential",
    principal: "observer:factory-loop",
    rule: "broker-mints-the-factory-loop-lifecycle-observer-credential",
    mount: boss_jobs::observer_credential::mount,
};

// ----- the Secret, projected into a directory as kubelet does -----

pub(in crate::handlers) struct MountedSecret {
    family: &'static Family,
    map: Mutex<HashMap<String, String>>,
    pub dir: PathBuf,
    pub lag: Mutex<bool>,
    writes: Mutex<usize>,
    revision: Mutex<u64>,
    pub absent: Mutex<bool>,
}

impl MountedSecret {
    fn new(name: &str) -> Arc<Self> {
        Self::of(&FAMILY, name)
    }
    pub fn of(family: &'static Family, name: &str) -> Arc<Self> {
        Arc::new(Self {
            family,
            map: Mutex::default(),
            dir: boss_testing::scratch_dir(&format!("{}-{name}", family.secret)),
            lag: Mutex::new(false),
            writes: Mutex::new(0),
            revision: Mutex::new(1),
            absent: Mutex::new(false),
        })
    }
    pub fn seed(&self, key: &str, value: &str) {
        *self.revision.lock().unwrap() += 1;
        self.map
            .lock()
            .unwrap()
            .insert(key.to_string(), value.to_string());
        self.project();
    }
    pub fn get(&self, key: &str) -> Option<String> {
        self.map
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .filter(|v| !v.is_empty())
    }
    pub fn writes(&self) -> usize {
        *self.writes.lock().unwrap()
    }
    pub fn snapshot(&self) -> HashMap<String, String> {
        self.map.lock().unwrap().clone()
    }
    /// Kubelet's refresh: the directory becomes the Secret as it stands.
    fn project(&self) {
        for e in std::fs::read_dir(&self.dir).unwrap() {
            std::fs::remove_file(e.unwrap().path()).unwrap();
        }
        for (k, v) in self.map.lock().unwrap().iter() {
            boss_testing::write_file(&self.dir.join(k), v);
        }
    }
    pub fn propagate(&self) {
        *self.lag.lock().unwrap() = false;
        self.project();
    }
    /// The Secret recovered as an empty object (restored from a backup
    /// taken before the mint, or recreated by a converge).
    fn wipe(&self) {
        *self.revision.lock().unwrap() += 1;
        self.map.lock().unwrap().clear();
        self.project();
    }
}

#[async_trait]
impl SecretStore for MountedSecret {
    async fn read_secret(&self, ns: &str, name: &str) -> Result<Option<SecretData>, String> {
        assert_eq!(
            (ns, name),
            (NS, self.family.secret),
            "the declared Secret, and only it"
        );
        if *self.absent.lock().unwrap() {
            return Ok(None);
        }
        let revision = self.revision.lock().unwrap();
        Ok(Some(SecretData {
            uid: "observer-fixture-uid".into(),
            version: revision.to_string(),
            data: self
                .map
                .lock()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }))
    }
    async fn write_keys_if(
        &self,
        ns: &str,
        name: &str,
        entries: &[(&str, &str)],
        observed: &SecretData,
    ) -> Result<WriteAt, String> {
        assert_eq!(
            (ns, name),
            (NS, self.family.secret),
            "the declared Secret, and only it"
        );
        {
            let mut revision = self.revision.lock().unwrap();
            if observed.uid != "observer-fixture-uid" || observed.version != revision.to_string() {
                return Ok(WriteAt::Moved);
            }
            let mut map = self.map.lock().unwrap();
            for (key, value) in entries {
                assert!(
                    key.starts_with(&format!("{ADAPTER}.")),
                    "a declaration for {ADAPTER} writes {ADAPTER}'s keys only: {key}"
                );
                map.insert((*key).into(), (*value).into());
            }
            *revision += 1;
            *self.writes.lock().unwrap() += 1;
        }
        if !*self.lag.lock().unwrap() {
            self.project();
        }
        Ok(WriteAt::Written)
    }
    async fn read_key(&self, _ns: &str, _name: &str, _key: &str) -> Result<Option<String>, String> {
        panic!("the observer handler reads the Secret whole, never key by key")
    }
    async fn write_key(&self, _ns: &str, _name: &str, _key: &str, _v: &str) -> Result<(), String> {
        panic!("the observer handler writes only through the identity-conditional write")
    }
}

// ----- the jobs API: a rotation packet, stateful, behind the real door -----

type Captured = Arc<Mutex<Vec<(String, JsonValue)>>>;

pub(in crate::handlers) struct Jobs {
    family: &'static Family,
    pub url: String,
    steps: Arc<Mutex<Vec<(String, String)>>>,
    pub scope_by: Arc<Mutex<Option<String>>>,
    scope_human_only: Arc<Mutex<JsonValue>>,
    packet_status: Arc<Mutex<String>>,
    /// The packet's `kind` and `partition` as the jobs API serialises
    /// them (`boss_core::job::Job`): a real `rotate-a-credential` packet
    /// unless a test says otherwise (backlog 06e6f8c6).
    packet_kind: Arc<Mutex<String>>,
    packet_partition: Arc<Mutex<JsonValue>>,
    writes: Captured,
    rotations: Captured,
    pub registry: Arc<Mutex<Option<JsonValue>>>,
    about: About,
    /// The rotation door's recorder: the REAL receipt-aware in-memory
    /// registry, whose `observation_id` replay and install stamp mirror
    /// the Pg adapter's (review 813aeaf6 F1). `rotations` keeps every
    /// POST; this keeps what the record holds.
    store: Arc<boss_jobs::credentials::InMemoryCredentials>,
    /// A step whose next status flip the jobs API refuses once, AFTER
    /// the phase before it committed: the window review 813aeaf6 F1
    /// names.
    fail_completion: Arc<Mutex<Option<String>>>,
}

impl Jobs {
    /// The `credential.<phase>` events the record holds.
    fn recorded(&self, phase: RotationPhase) -> usize {
        self.store
            .recorded_events()
            .unwrap()
            .iter()
            .filter(|e| e.kind == phase.event_kind())
            .count()
    }
    async fn rotated_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        use boss_jobs::credentials::CredentialsRegistry;
        self.store
            .get(self.family.credential)
            .await
            .unwrap()
            .unwrap()
            .rotated_at
    }
    pub fn status(&self, slug: &str) -> String {
        self.steps
            .lock()
            .unwrap()
            .iter()
            .find(|(s, _)| s == slug)
            .map(|(_, st)| st.clone())
            .unwrap_or_default()
    }
    pub fn phases(&self) -> Vec<String> {
        self.rotations
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect()
    }
    pub fn step_fields(&self, slug: &str) -> JsonValue {
        let mut merged = serde_json::Map::new();
        for (k, v) in self.writes.lock().unwrap().iter() {
            if *k == format!("step-{slug}/metadata")
                && let Some(o) = v.as_object()
            {
                merged.extend(o.clone());
            }
        }
        JsonValue::Object(merged)
    }
    pub fn everything_written(&self) -> String {
        let w = self.writes.lock().unwrap();
        let r = self.rotations.lock().unwrap();
        w.iter()
            .chain(r.iter())
            .map(|(k, v)| format!("{k} {v}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn registry_row() -> JsonValue {
    registry_row_of(&FAMILY)
}

pub(in crate::handlers) fn registry_row_of(family: &Family) -> JsonValue {
    json!({
        "id": family.credential,
        "kind": family.kind,
        "issuer": "credential-broker",
        "principal": family.principal,
        "scopes": [],
        "storage_location": format!("k8s Secret boss/{} key factory-loop.current", family.secret),
        "consumers": [],
        "rotation_policy": "on-demand",
        "rotated_at": null,
        "notes": "",
        "retired_at": null,
    })
}

async fn jobs(dir: PathBuf, step_statuses: &[(&str, &str)]) -> Jobs {
    jobs_of(&FAMILY, dir, step_statuses).await
}

pub(in crate::handlers) async fn jobs_of(
    family: &'static Family,
    dir: PathBuf,
    step_statuses: &[(&str, &str)],
) -> Jobs {
    use axum::extract::Path;
    use axum::response::IntoResponse;
    use axum::{Json, Router, routing::get, routing::post, routing::put};

    let steps = Arc::new(Mutex::new(
        step_statuses
            .iter()
            .map(|(s, st)| (s.to_string(), st.to_string()))
            .collect::<Vec<_>>(),
    ));
    let scope_by = Arc::new(Mutex::new(Some(PERSON.to_string())));
    let scope_human_only = Arc::new(Mutex::new(json!(true)));
    let packet_status = Arc::new(Mutex::new("open".to_string()));
    let packet_kind = Arc::new(Mutex::new("rotate-a-credential".to_string()));
    let packet_partition = Arc::new(Mutex::new(json!("real")));
    let writes: Captured = Default::default();
    let rotations: Captured = Default::default();
    let registry = Arc::new(Mutex::new(Some(registry_row_of(family))));
    let store = Arc::new(boss_jobs::credentials::InMemoryCredentials::new(vec![
        serde_json::from_value(registry_row_of(family)).unwrap(),
    ]));
    let fail_completion: Arc<Mutex<Option<String>>> = Default::default();
    let about = About::of(family.credential);
    let slug_of = |sid: &str| sid.trim_start_matches("step-").to_string();

    let (st_get, st_put) = (steps.clone(), steps.clone());
    let (by_get, human_get, status_get, about_get) = (
        scope_by.clone(),
        scope_human_only.clone(),
        packet_status.clone(),
        about.clone(),
    );
    let (kind_get, partition_get) = (packet_kind.clone(), packet_partition.clone());
    let (w_put, w_merge) = (writes.clone(), writes.clone());
    let rot = rotations.clone();
    let reg = registry.clone();
    let (store_rot, store_get) = (store.clone(), store.clone());
    let fail_put = fail_completion.clone();
    let app = Router::new()
        .route(
            "/api/jobs/{id}",
            get(move |Path(id): Path<String>| {
                let st = st_get.lock().unwrap().clone();
                let by = by_get.lock().unwrap().clone();
                let human = human_get.lock().unwrap().clone();
                let status = status_get.lock().unwrap().clone();
                let kind = kind_get.lock().unwrap().clone();
                let partition = partition_get.lock().unwrap().clone();
                let about = about_get.clone();
                async move {
                    let steps: Vec<JsonValue> = st
                        .iter()
                        .map(|(slug, status)| {
                            let scope = slug == "scope";
                            json!({
                                "id": format!("step-{slug}"),
                                "spec_slug": slug,
                                "kind": if scope { "credential-rotation" } else { "task" },
                                "status": status,
                                "completed_by": if scope { json!(by) } else { JsonValue::Null },
                                "metadata": if scope { json!({"human_only": human}) } else { json!({}) },
                            })
                        })
                        .collect();
                    let mut packet = json!({
                        "id": id,
                        "kind": kind,
                        "status": status,
                        "metadata": {},
                        "steps": steps,
                    });
                    // Null leaves the key out: a body that never said
                    // which partition it is in.
                    if !partition.is_null() {
                        packet["partition"] = partition;
                    }
                    Json(about.stamp(packet))
                }
            }),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}",
            put(
                move |Path((id, sid)): Path<(String, String)>, Json(body): Json<JsonValue>| {
                    let (st, w, fail) = (st_put.clone(), w_put.clone(), fail_put.clone());
                    async move {
                        if let Some(refused) =
                            crate::handlers::listing_stub::end_state_step_put(&id, &sid, &body)
                        {
                            return refused;
                        }
                        if let Some(status) = body.get("status").and_then(|v| v.as_str()) {
                            let slug = slug_of(&sid);
                            let mut fail = fail.lock().unwrap();
                            if fail.as_deref() == Some(slug.as_str()) {
                                *fail = None;
                                return axum::http::StatusCode::SERVICE_UNAVAILABLE
                                    .into_response();
                            }
                            drop(fail);
                            if let Some(row) =
                                st.lock().unwrap().iter_mut().find(|(s, _)| *s == slug)
                            {
                                row.1 = status.to_string();
                            }
                        }
                        w.lock().unwrap().push((sid, body));
                        Json(json!({"ok": true})).into_response()
                    }
                },
            ),
        )
        .route(
            "/api/jobs/{id}/steps/{step_id}/metadata",
            axum::routing::patch(
                move |Path((_id, sid)): Path<(String, String)>, Json(body): Json<JsonValue>| {
                    let w = w_merge.clone();
                    async move {
                        w.lock().unwrap().push((format!("{sid}/metadata"), body));
                        Json(json!({"ok": true}))
                    }
                },
            ),
        )
        .route(
            "/api/credentials/{id}/rotation/{phase}",
            post(
                move |Path((id, phase)): Path<(String, String)>, Json(body): Json<JsonValue>| {
                    let (rot, store) = (rot.clone(), store_rot.clone());
                    async move {
                        use boss_jobs::credentials::{CredentialsError, CredentialsRegistry};
                        rot.lock()
                            .unwrap()
                            .push((format!("{id}/{phase}"), body.clone()));
                        let Some(phase) = RotationPhase::parse(&phase) else {
                            return axum::http::StatusCode::BAD_REQUEST.into_response();
                        };
                        // As the rotation door does: the path's id rides
                        // in the payload, and the stamp is the caller's.
                        let mut payload = body;
                        payload["credential_id"] = json!(id);
                        let stamp = boss_core::publisher::EventStamp::new(
                            "jobs",
                            boss_core::actor::ActorId::automation("rule:observer-fixture"),
                        );
                        match store.record_rotation(&id, phase, payload, &stamp).await {
                            Ok(outcome) => (
                                axum::http::StatusCode::ACCEPTED,
                                Json(json!({"recorded": true, "observation": outcome})),
                            )
                                .into_response(),
                            Err(CredentialsError::ObservationConflict) => {
                                axum::http::StatusCode::CONFLICT.into_response()
                            }
                            Err(CredentialsError::UnknownCredential(_)) => {
                                axum::http::StatusCode::NOT_FOUND.into_response()
                            }
                            Err(_) => {
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response()
                            }
                        }
                    }
                },
            ),
        )
        .route(
            "/api/credentials/{id}",
            get(move |Path(id): Path<String>| {
                let row = reg.lock().unwrap().clone();
                let store = store_get.clone();
                async move {
                    use boss_jobs::credentials::CredentialsRegistry;
                    // The install instant the record holds, over the
                    // fixture's row: a recorded `installed` is visible
                    // to the next firing's registry read.
                    let installed = store
                        .get(&id)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|r| r.rotated_at);
                    match row {
                        Some(mut row) if row["id"] == json!(id) || row["id"].is_null() => {
                            if let (Some(at), true) = (installed, row.is_object()) {
                                row["rotated_at"] = json!(at);
                            }
                            Json(row).into_response()
                        }
                        Some(row) if !row.is_object() => Json(row).into_response(),
                        _ => axum::http::StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        );
    // THE REAL DOOR, over the directory the Secret projects into.
    let app = (family.mount)(app, dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Jobs {
        family,
        url: format!("http://{addr}"),
        steps,
        scope_by,
        scope_human_only,
        packet_status,
        packet_kind,
        packet_partition,
        writes,
        rotations,
        registry,
        about,
        store,
        fail_completion,
    }
}

pub(in crate::handlers) const FRESH: &[(&str, &str)] = &[
    ("scope", "completed"),
    ("issue", "ready"),
    ("install", "pending"),
    ("verify", "pending"),
    ("delivered", "pending"),
    ("revoke", "pending"),
];

pub(in crate::handlers) const NO_WAIT: ResolvePoll = ResolvePoll {
    attempts: 1,
    interval: Duration::ZERO,
};

fn handler(jobs: &Jobs, secrets: &Arc<MountedSecret>) -> Arc<CredentialRotateLifecycleObserver> {
    CredentialRotateLifecycleObserver::with_poll(jobs.url.clone(), secrets.clone(), NO_WAIT)
}

fn args_for(adapter: &str) -> Vec<(String, Value)> {
    args_of(&FAMILY, adapter)
}

pub(in crate::handlers) fn args_of(family: &Family, adapter: &str) -> Vec<(String, Value)> {
    [
        ("secret_namespace", NS),
        ("secret_name", family.secret),
        ("credential_id", family.credential),
        ("adapter", adapter),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), Value::String((*v).into())))
    .collect()
}

fn args() -> Vec<(String, Value)> {
    args_for(ADAPTER)
}

fn ctx(kind: &str) -> InvocationContext {
    ctx_of(&FAMILY, kind)
}

pub(in crate::handlers) fn ctx_of(family: &Family, kind: &str) -> InvocationContext {
    InvocationContext {
        event_timestamp: None,
        rule_name: family.rule.into(),
        triggering_event_id: format!("evt-{kind}"),
        triggering_topic: format!("step.done.{kind}"),
        event_payload: json!({
            "job_id": JOB,
            "step_id": format!("step-{kind}"),
            "kind": kind,
            "subject_kind": "custom",
            "subject_id": family.credential,
            "metadata": {"credential": family.credential},
        }),
    }
}

fn scope() -> InvocationContext {
    ctx("credential-rotation")
}

/// What the real door makes of `value`, read straight off the directory
/// the jobs API mounts.
fn door(
    secrets: &MountedSecret,
    value: &str,
) -> Option<boss_jobs::observer_credential::AuthenticatedObserver> {
    boss_jobs::observer_credential::authenticate(&secrets.dir, value)
}

pub(in crate::handlers) fn refused_for_good(result: &Result<(), HandlerError>) -> bool {
    result.as_ref().is_err_and(HandlerError::is_permanent)
}

// ----- the first mint -----

/// The whole walk on an empty Secret: a value minted into the adapter's
/// `current` with this packet's provenance, the door resolving it to
/// `observer:<adapter>` at `current`, four phases recorded, and the four
/// machine steps completed — and the value nowhere but in the Secret.
#[tokio::test]
async fn a_person_scoped_first_mint_lands_in_current_and_the_door_resolves_it() {
    let secrets = MountedSecret::new("first-mint");
    let jobs = jobs(secrets.dir.clone(), FRESH).await;

    handler(&jobs, &secrets)
        .invoke(&args(), &scope())
        .await
        .unwrap();

    let value = secrets
        .get("factory-loop.current")
        .expect("current holds the minted value");
    assert_eq!(value.len(), 43, "32 bytes, base64url, unpadded");
    assert_eq!(
        secrets.get("factory-loop.current.minted-for").as_deref(),
        Some(JOB)
    );
    assert_eq!(secrets.get("factory-loop.next"), None);
    assert_eq!(secrets.get("factory-loop.previous"), None);
    assert_eq!(secrets.writes(), 1, "one conditional write");

    let observer = door(&secrets, &value).expect("the door resolves the minted value");
    assert_eq!(observer.principal, "observer:factory-loop");
    assert_eq!(observer.adapter, ADAPTER);
    assert_eq!(observer.slot, "current");

    assert_eq!(
        jobs.phases(),
        [
            format!("{CREDENTIAL}/minted"),
            format!("{CREDENTIAL}/installed"),
            format!("{CREDENTIAL}/verified"),
            format!("{CREDENTIAL}/revoked"),
        ]
    );
    for slug in ["issue", "install", "verify", "revoke"] {
        assert_eq!(jobs.status(slug), "completed", "{slug}");
    }
    assert_eq!(
        jobs.status("delivered"),
        "pending",
        "a mounted credential is never delivered off-host"
    );
    assert_eq!(
        jobs.step_fields("install")["delivery"],
        json!(DELIVERY_MOUNT)
    );
    assert_eq!(jobs.step_fields("verify")["method"], json!("api"));
    assert!(
        jobs.step_fields("revoke")["revoked"]
            .as_str()
            .is_some_and(|s| s.starts_with("nothing to revoke")),
        "{}",
        jobs.step_fields("revoke")
    );
    assert!(
        !jobs.everything_written().contains(&value),
        "the value entered a packet or an event"
    );
}

/// The door does not see the write yet (kubelet has not refreshed the
/// mount): the firing says "not yet" and is retried; the retry re-uses
/// the packet's own value — nothing is minted twice — and finishes.
#[tokio::test]
async fn a_redelivery_reuses_its_own_value_and_mints_nothing_new() {
    let secrets = MountedSecret::new("redelivery");
    *secrets.lag.lock().unwrap() = true;
    let jobs = jobs(secrets.dir.clone(), FRESH).await;

    let first = handler(&jobs, &secrets).invoke(&args(), &scope()).await;
    assert!(
        first.as_ref().is_err_and(|e| !e.is_permanent()),
        "an unpropagated mount is a retry, not a refusal: {first:?}"
    );
    let value = secrets.get("factory-loop.current").unwrap();
    assert_eq!(jobs.status("install"), "completed");
    assert_eq!(jobs.status("verify"), "pending");
    assert_eq!(door(&secrets, &value), None, "the mount has not refreshed");

    secrets.propagate();
    handler(&jobs, &secrets)
        .invoke(&args(), &scope())
        .await
        .unwrap();
    assert_eq!(secrets.writes(), 1, "the redelivery minted nothing");
    assert_eq!(
        secrets.get("factory-loop.current").as_deref(),
        Some(value.as_str())
    );
    assert_eq!(jobs.status("revoke"), "completed");
    assert_eq!(
        jobs.phases()
            .iter()
            .filter(|p| p.ends_with("/minted"))
            .count(),
        1
    );
}

/// Review 813aeaf6 F1: each phase is recorded and its step completed in
/// two requests. When the phase commits and the step's completion then
/// fails, the redelivery records that phase again — and the record must
/// still hold ONE event per phase and the FIRST install's instant, never
/// a second `credential.<phase>` or an advanced `rotated_at` for a value
/// that did not change.
#[tokio::test]
async fn a_phase_committed_before_its_step_failed_is_recorded_once_on_redelivery() {
    for slug in ["issue", "install", "verify", "revoke"] {
        let secrets = MountedSecret::new(&format!("phase-once-{slug}"));
        let jobs = jobs(secrets.dir.clone(), FRESH).await;
        *jobs.fail_completion.lock().unwrap() = Some(slug.to_string());

        let first = handler(&jobs, &secrets).invoke(&args(), &scope()).await;
        assert!(
            first.as_ref().is_err_and(|e| !e.is_permanent()),
            "{slug}: a refused completion is a retry: {first:?}"
        );
        assert_ne!(jobs.status(slug), "completed", "{slug}");
        let installed_at = jobs.rotated_at().await;

        handler(&jobs, &secrets)
            .invoke(&args(), &scope())
            .await
            .unwrap_or_else(|e| panic!("{slug}: the redelivery finishes: {e:?}"));

        for phase in [
            RotationPhase::Minted,
            RotationPhase::Installed,
            RotationPhase::Verified,
            RotationPhase::Revoked,
        ] {
            assert_eq!(
                jobs.recorded(phase),
                1,
                "{slug}: {} recorded once",
                phase.event_kind()
            );
        }
        let after = jobs.rotated_at().await;
        assert!(
            after.is_some(),
            "{slug}: the install is on the registry row"
        );
        if installed_at.is_some() {
            assert_eq!(after, installed_at, "{slug}: rotated_at did not advance");
        }
        assert_eq!(secrets.writes(), 1, "{slug}: one value, minted once");
        for step in ["issue", "install", "verify", "revoke"] {
            assert_eq!(jobs.status(step), "completed", "{slug}: {step}");
        }
    }
}

/// Review 813aeaf6 F2: an empty Secret is not evidence that a credential
/// was never issued. The registry row records an installation, so the
/// Secret was lost or recovered empty: a recovery a person reviews, not a
/// first mint. Refused, named on the issue step, nothing written.
#[tokio::test]
async fn an_empty_secret_whose_registry_records_an_install_is_not_a_first_mint() {
    let secrets = MountedSecret::new("recovered-empty");
    let jobs = jobs(secrets.dir.clone(), FRESH).await;
    let mut row = registry_row();
    row["rotated_at"] = json!("2026-12-01T00:00:00Z");
    *jobs.registry.lock().unwrap() = Some(row);

    let result = handler(&jobs, &secrets).invoke(&args(), &scope()).await;
    assert!(refused_for_good(&result), "{result:?}");
    assert_eq!(secrets.writes(), 0, "nothing minted");
    assert!(jobs.phases().is_empty(), "nothing recorded");
    let refused = jobs.step_fields("issue")["issue_refused"].clone();
    assert!(
        refused
            .as_str()
            .is_some_and(|s| s.contains("rotated_at") && s.contains("recovery")),
        "{refused}"
    );
}

/// The same, end to end: a first credential installed by one packet,
/// its Secret then recovered empty, and a second packet's scope firing —
/// the registry row the first install stamped refuses it.
#[tokio::test]
async fn a_first_credential_lost_from_its_secret_is_not_minted_again_by_another_packet() {
    let secrets = MountedSecret::new("lost-then-minted");
    let jobs = jobs(secrets.dir.clone(), FRESH).await;
    handler(&jobs, &secrets)
        .invoke(&args(), &scope())
        .await
        .unwrap();
    assert!(jobs.rotated_at().await.is_some());

    secrets.wipe();
    *jobs.steps.lock().unwrap() = FRESH
        .iter()
        .map(|(s, st)| (s.to_string(), st.to_string()))
        .collect();
    let mut other = scope();
    other.event_payload["job_id"] = json!(OTHER_JOB);
    let result = handler(&jobs, &secrets).invoke(&args(), &other).await;
    assert!(refused_for_good(&result), "{result:?}");
    assert_eq!(secrets.writes(), 1, "only the first packet's mint");
    assert_eq!(secrets.get("factory-loop.current"), None);
    assert_eq!(jobs.recorded(RotationPhase::Minted), 1);
}

/// The same-packet resume survives F2: this packet's own value in
/// `current`, its install already on the registry row, its install step
/// not yet completed — adopted and finished, nothing minted.
#[tokio::test]
async fn this_packets_own_value_is_adopted_after_its_install_was_recorded() {
    let secrets = MountedSecret::new("adopt-after-install");
    secrets.seed("factory-loop.current", OLD);
    secrets.seed("factory-loop.current.minted-for", JOB);
    let jobs = jobs(
        secrets.dir.clone(),
        &[
            ("scope", "completed"),
            ("issue", "completed"),
            ("install", "ready"),
            ("verify", "pending"),
            ("delivered", "pending"),
            ("revoke", "pending"),
        ],
    )
    .await;
    let mut row = registry_row();
    row["rotated_at"] = json!("2026-12-01T00:00:00Z");
    *jobs.registry.lock().unwrap() = Some(row);

    handler(&jobs, &secrets)
        .invoke(&args(), &scope())
        .await
        .unwrap();
    assert_eq!(secrets.writes(), 0, "adopted, not minted");
    assert_eq!(
        secrets.get("factory-loop.current").as_deref(),
        Some(OLD),
        "its own value stands"
    );
    for slug in ["install", "verify", "revoke"] {
        assert_eq!(jobs.status(slug), "completed", "{slug}");
    }
}

// ----- what refuses before anything is minted -----

/// A scope step no person completed, one without the human-only mark, or
/// a packet no longer open: nothing is read from the Secret, nothing
/// minted, nothing recorded.
#[tokio::test]
async fn a_scope_no_person_completed_mints_nothing() {
    for case in [
        "rule",
        "agent",
        "unstamped",
        "not-human-only",
        "closed",
        "scope-open",
    ] {
        let secrets = MountedSecret::new(&format!("no-person-{case}"));
        let jobs = jobs(secrets.dir.clone(), FRESH).await;
        match case {
            "rule" => {
                *jobs.scope_by.lock().unwrap() =
                    Some(boss_core::actor::ActorId::automation("rule:x").to_string())
            }
            "agent" => *jobs.scope_by.lock().unwrap() = Some("agent-claude-b".into()),
            "unstamped" => *jobs.scope_by.lock().unwrap() = None,
            "not-human-only" => *jobs.scope_human_only.lock().unwrap() = json!(false),
            "closed" => *jobs.packet_status.lock().unwrap() = "closed".into(),
            "scope-open" => {
                jobs.steps.lock().unwrap()[0].1 = "active".into();
            }
            _ => unreachable!(),
        }
        let result = handler(&jobs, &secrets).invoke(&args(), &scope()).await;
        assert!(refused_for_good(&result), "{case}: {result:?}");
        assert_eq!(secrets.writes(), 0, "{case}");
        assert!(jobs.phases().is_empty(), "{case}");
        assert_eq!(jobs.status("issue"), "ready", "{case}");
    }
}

/// The refusal's reason, for a test that asserts which check refused.
pub(in crate::handlers) fn refusal(result: &Result<(), HandlerError>) -> String {
    match result {
        Err(HandlerError::Permanent(why)) => why.clone(),
        other => panic!("expected a permanent refusal, got {other:?}"),
    }
}

/// A simulated or shadow packet still reaches this handler: the
/// dispatcher invokes handlers on every partition and marks only their
/// jobs-API writes, while the Secret patch carries no partition. So a
/// packet that is not REAL — or never said which partition it is in —
/// mints nothing, writes nothing to the Secret and records nothing,
/// with a person's scope and every other check passing (backlog
/// 06e6f8c6, A1 of review b3ed5904; review 5108b4da F1).
#[tokio::test]
async fn a_packet_that_is_not_real_mints_nothing() {
    for (label, partition) in [
        ("simulated", json!("simulated")),
        ("shadow", json!("shadow")),
        ("unsaid", JsonValue::Null),
    ] {
        let secrets = MountedSecret::new(&format!("partition-{label}"));
        let jobs = jobs(secrets.dir.clone(), FRESH).await;
        *jobs.packet_partition.lock().unwrap() = partition.clone();
        let result = handler(&jobs, &secrets).invoke(&args(), &scope()).await;
        assert!(refused_for_good(&result), "{partition}: {result:?}");
        assert!(
            refusal(&result).contains("not real"),
            "{partition}: {result:?}"
        );
        assert_eq!(secrets.writes(), 0, "{partition}");
        assert!(jobs.phases().is_empty(), "{partition}");
        assert!(jobs.everything_written().is_empty(), "{partition}");
        assert_eq!(jobs.status("issue"), "ready", "{partition}");
    }
}

/// A packet of another kind that carries a credential-rotation scope
/// step on this Subject is not this protocol's rotation, and mints
/// nothing (backlog 06e6f8c6; review 5108b4da F1).
#[tokio::test]
async fn a_packet_of_another_kind_mints_nothing() {
    for kind in ["backlog-item", "ops-request", ""] {
        let secrets = MountedSecret::new(&format!("kind-{kind}"));
        let jobs = jobs(secrets.dir.clone(), FRESH).await;
        *jobs.packet_kind.lock().unwrap() = kind.into();
        let result = handler(&jobs, &secrets).invoke(&args(), &scope()).await;
        assert!(refused_for_good(&result), "{kind:?}: {result:?}");
        assert!(
            refusal(&result).contains("not a rotate-a-credential packet"),
            "{kind:?}: {result:?}"
        );
        assert_eq!(secrets.writes(), 0, "{kind:?}");
        assert!(jobs.phases().is_empty(), "{kind:?}");
        assert!(jobs.everything_written().is_empty(), "{kind:?}");
        assert_eq!(jobs.status("issue"), "ready", "{kind:?}");
    }
}

/// An adapter that already holds a value in any slot is a ROTATION, and
/// this handler mints only a first credential: the revoke a rotation owes
/// needs evidence the observer door does not keep. Refused for a person,
/// named on the issue step, with the held value untouched.
#[tokio::test]
async fn an_adapter_that_already_holds_a_value_is_refused_before_anything_is_minted() {
    for slot in ["current", "next", "previous"] {
        let secrets = MountedSecret::new(&format!("rotation-{slot}"));
        secrets.seed(&format!("factory-loop.{slot}"), OLD);
        secrets.seed(&format!("factory-loop.{slot}.minted-for"), OTHER_JOB);
        let jobs = jobs(secrets.dir.clone(), FRESH).await;
        let before = secrets.snapshot();

        let result = handler(&jobs, &secrets).invoke(&args(), &scope()).await;
        assert!(refused_for_good(&result), "{slot}: {result:?}");
        assert_eq!(secrets.writes(), 0, "{slot}");
        assert_eq!(
            secrets.snapshot(),
            before,
            "{slot}: the held value is untouched"
        );
        assert!(jobs.phases().is_empty(), "{slot}");
        let refused = jobs.step_fields("issue")["issue_refused"].clone();
        assert!(
            refused
                .as_str()
                .is_some_and(|s| s.contains(&format!("factory-loop.{slot}"))),
            "{slot}: {refused}"
        );
        assert!(!jobs.everything_written().contains(OLD), "{slot}");
    }
}

/// Another adapter's slots are not this declaration's: a value held for
/// `app-conversation` does not make `factory-loop`'s first mint a
/// rotation, and is never written.
#[tokio::test]
async fn another_adapters_value_is_neither_a_rotation_nor_touched() {
    let secrets = MountedSecret::new("other-adapter");
    secrets.seed("app-conversation.current", OLD);
    let jobs = jobs(secrets.dir.clone(), FRESH).await;
    handler(&jobs, &secrets)
        .invoke(&args(), &scope())
        .await
        .unwrap();
    assert_eq!(
        secrets.get("app-conversation.current").as_deref(),
        Some(OLD)
    );
    assert!(secrets.get("factory-loop.current").is_some());
}

/// The registry row must be this credential, of the observer kind, for
/// this adapter's principal, and live — else nothing is minted.
#[tokio::test]
async fn no_live_registry_row_of_the_observer_kind_mints_nothing() {
    for variant in ["absent", "kind", "principal", "retired", "malformed"] {
        let secrets = MountedSecret::new(&format!("registry-{variant}"));
        let jobs = jobs(secrets.dir.clone(), FRESH).await;
        let mut row = registry_row();
        match variant {
            "absent" => {
                *jobs.registry.lock().unwrap() = None;
            }
            "kind" => row["kind"] = json!("ops-runner-credential"),
            "principal" => row["principal"] = json!("observer:app-conversation"),
            "retired" => row["retired_at"] = json!("2026-12-01T00:00:00Z"),
            "malformed" => row = json!(["not a registry row"]),
            _ => unreachable!(),
        }
        if variant != "absent" {
            *jobs.registry.lock().unwrap() = Some(row);
        }
        let result = handler(&jobs, &secrets).invoke(&args(), &scope()).await;
        assert!(result.is_err(), "{variant}: {result:?}");
        assert_eq!(secrets.writes(), 0, "{variant}");
        assert!(jobs.phases().is_empty(), "{variant}");
    }
}

/// A packet whose Subject or scope restatement names another credential
/// is refused before any read of the Secret.
#[tokio::test]
async fn a_rotation_steered_at_another_credential_mints_nothing() {
    for (subject, restated) in steerings(CREDENTIAL) {
        let secrets = MountedSecret::new(&format!("steered-{subject}"));
        let jobs = jobs(secrets.dir.clone(), FRESH).await;
        jobs.about.set(&subject, restated.clone());
        let mut ctx = scope();
        ctx.event_payload["subject_id"] = json!(subject);
        ctx.event_payload["metadata"]["credential"] = restated.clone();
        let result = handler(&jobs, &secrets).invoke(&args(), &ctx).await;
        assert!(
            refused_for_good(&result),
            "{subject} {restated}: {result:?}"
        );
        assert_eq!(secrets.writes(), 0);
        assert!(jobs.phases().is_empty());
    }
}

/// No declared Secret (the converge has not created it): a retry, and
/// nothing minted.
#[tokio::test]
async fn an_absent_secret_mints_nothing() {
    let secrets = MountedSecret::new("absent");
    *secrets.absent.lock().unwrap() = true;
    let jobs = jobs(secrets.dir.clone(), FRESH).await;
    let result = handler(&jobs, &secrets).invoke(&args(), &scope()).await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(secrets.writes(), 0);
    assert!(jobs.phases().is_empty());
}

/// The declaration's adapter becomes the prefix of every key written, so
/// one the door's grammar would never read a slot of is refused; and the
/// handler fires only on the scope step.
#[tokio::test]
async fn the_declaration_and_the_firing_are_judged_before_any_read() {
    let secrets = MountedSecret::new("declaration");
    let jobs = jobs(secrets.dir.clone(), FRESH).await;
    for adapter in ["Factory-Loop", "factory.loop", "-factory", ""] {
        let result = handler(&jobs, &secrets)
            .invoke(&args_for(adapter), &scope())
            .await;
        assert!(refused_for_good(&result), "{adapter:?}: {result:?}");
    }
    let result = handler(&jobs, &secrets)
        .invoke(&args(), &ctx("credential-delivery"))
        .await;
    assert!(refused_for_good(&result), "{result:?}");
    assert_eq!(secrets.writes(), 0);
    assert!(jobs.phases().is_empty());
}

// ----- the pure plan -----

fn held(slots: &[(&str, &str)]) -> Held {
    let data = slots
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Held::from_secret(
        &SecretData {
            uid: "u".into(),
            version: "1".into(),
            data,
        },
        ADAPTER,
    )
}

#[test]
fn the_plan_mints_only_into_slots_that_never_held_a_value() {
    assert_eq!(
        plan_first_mint(&held(&[]), JOB, ADAPTER, &OBSERVER),
        Ok(FirstMint::Mint)
    );
    // Blank slots read as absent, as the door reads them.
    assert_eq!(
        plan_first_mint(
            &held(&[("factory-loop.current", "  ")]),
            JOB,
            ADAPTER,
            &OBSERVER
        ),
        Ok(FirstMint::Mint)
    );
    assert_eq!(
        plan_first_mint(
            &held(&[
                ("factory-loop.current", OLD),
                ("factory-loop.current.minted-for", JOB)
            ]),
            JOB,
            ADAPTER,
            &OBSERVER
        ),
        Ok(FirstMint::Minted { value: OLD.into() })
    );
    for slots in [
        vec![("factory-loop.current", OLD)],
        vec![
            ("factory-loop.current", OLD),
            ("factory-loop.current.minted-for", OTHER_JOB),
        ],
        vec![
            ("factory-loop.next", OLD),
            ("factory-loop.next.minted-for", JOB),
        ],
        vec![("factory-loop.previous", OLD)],
        // Provenance with no value: a value stood here once and was
        // blanked, so this is not a first credential either.
        vec![("factory-loop.current.minted-for", OTHER_JOB)],
        // This packet's value and another beside it.
        vec![
            ("factory-loop.current", OLD),
            ("factory-loop.current.minted-for", JOB),
            ("factory-loop.previous", "x"),
        ],
    ] {
        let plan = plan_first_mint(&held(&slots), JOB, ADAPTER, &OBSERVER);
        assert!(plan.is_err(), "{slots:?}: {plan:?}");
        assert!(!plan.unwrap_err().contains(OLD), "a refusal names no value");
    }
}

#[test]
fn held_slots_never_print_a_value() {
    let h = held(&[
        ("factory-loop.current", OLD),
        ("factory-loop.current.minted-for", JOB),
    ]);
    assert!(!format!("{h:?}").contains(OLD));
}

/// Each phase's observation identity is one the rotation door's receipt
/// parser accepts (bounded, durable characters), and distinct per phase
/// and per packet — so a replay is the same phase of the same packet only.
#[test]
fn every_phase_observation_is_a_durable_identity_of_its_packet_and_phase() {
    let phases = [
        RotationPhase::Minted,
        RotationPhase::Installed,
        RotationPhase::Verified,
        RotationPhase::Revoked,
    ];
    let mut seen = std::collections::HashSet::new();
    for job in [JOB, OTHER_JOB] {
        for phase in phases {
            let id = phase_observation(job, phase);
            let mut evidence = json!({ "observation_id": id });
            assert_eq!(
                boss_jobs::credentials::receipt::observation(&mut evidence).unwrap(),
                Some(id.clone())
            );
            assert!(seen.insert(id), "{job} {phase:?}");
        }
    }
}

/// Review 813aeaf6 F3: the plan's outcome carries the adopted value, and
/// its `Debug` must never print it.
#[test]
fn a_first_mint_outcome_never_prints_its_value() {
    let adopted = FirstMint::Minted { value: OLD.into() };
    let printed = format!("{adopted:?}");
    assert!(!printed.contains(OLD), "{printed}");
    assert!(printed.contains("Minted"), "{printed}");
}
