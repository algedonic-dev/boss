//! Real launcher subprocesses, real BOSS jobs/files routers, and a
//! controlled Kubernetes HTTP adapter. No estate endpoint or env mutation.
use super::*;
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use boss_jobs::JobsRepository;
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicUsize, Ordering},
};
use tokio::sync::{Mutex, Notify};

/// The one move of a waiting request (design ba7d80d1).
mod host_move_tests;

const FIXTURE_HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
// These launch fixtures do not vary the disk-observation clock.
async fn prepare_on(
    doors: &Doors<'_>,
    packet: &str,
    namespace: &str,
    head: &str,
    mode: &str,
    manifest: &str,
) -> Result<(LaunchIntent, Vec<u8>)> {
    super::prepare_on(
        doors,
        packet,
        namespace,
        head,
        mode,
        manifest,
        model::instant("2026-10-15T13:00:00Z").unwrap(),
    )
    .await
}

/// How long the suite waits on an isolated worker (this test binary,
/// re-executed) to reach a barrier or to exit. A backstop against a hang,
/// never the subject: train gates on 2026-10-21/22 panicked "bounded
/// isolated worker" at the old thirty seconds on cars that never touched
/// this file, because a child process started while three gates share the
/// test phase is slow, not wrong (f10419f9). A test whose subject is a
/// deadline keeps its own bound beside it.
const WORKER_BACKSTOP: std::time::Duration = std::time::Duration::from_secs(300);
fn fixture_manifest(packet: &str, mode: &str) -> String {
    let source = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../infra/gate-runner/gate-runner.yaml"),
    )
    .unwrap()
    .replace("namespace: boss-dev", "namespace: fixture");
    render_job(&source, "fixture", packet, mode).unwrap()
}

#[derive(Clone, Serialize, Deserialize)]
struct Input {
    jobs: String,
    content: String,
    kubeconfig: String,
    cache: String,
    packet: String,
    #[serde(default)]
    create_program: Option<String>,
    #[serde(default)]
    tamper_bytes: bool,
    #[serde(default)]
    operation: String,
    #[serde(default)]
    checkout: Option<String>,
    #[serde(default)]
    manifest: Option<String>,
    /// A width-trial arm for the ordinary verb: (trial uuid, arm).
    #[serde(default)]
    trial_arm: Option<(String, String)>,
    /// The `--measurement-only` reason for the ordinary verb.
    #[serde(default)]
    measurement: Option<String>,
    /// The verb's clock, when a test needs another than the fixture's.
    #[serde(default)]
    at: Option<String>,
}

fn qualification_doors<'a>(
    client: &'a crate::machine_http::MachineClient,
    input: &Input,
) -> Doors<'a> {
    Doors {
        http: client,
        jobs_base: input.jobs.clone(),
        content_base: input.content.clone(),
        caller: Some(identity::Caller {
            id: if input.operation == "supervise" {
                identity::CONDUCTOR.into()
            } else {
                "agent-test".into()
            },
            source: identity::Source::Env,
        }),
        native_args: vec![
            format!("--kubeconfig={}", input.kubeconfig),
            format!("--cache-dir={}", input.cache),
        ],
        create_program: input.create_program.as_ref().map(PathBuf::from),
    }
}

#[test]
#[ignore = "subprocess entry; invoked only with an isolated qualification input"]
fn isolated_native_worker() {
    boss_testing::reexec::ready();
    let path = std::env::var("BOSS_GATE_QUALIFICATION_INPUT").expect("explicit fixture input");
    let input: Input = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = qualification_doors(&client, &input);
        let now = model::instant("2026-10-15T13:00:00Z").unwrap();
        // `boss gate <packet> --wait` from a process that never saw the
        // submission: the reattach the item's check names (e1943ef0).
        if input.operation == "reattach" {
            crate::gate::run(
                &input.packet,
                None,
                None,
                "fixture",
                true,
                false,
                false,
                ParkIntent::default(),
                None,
                None,
                false,
                None,
                None,
                now,
                None,
                None,
                None,
                false,
            )
            .await
            .unwrap();
            return;
        }
        if matches!(
            input.operation.as_str(),
            "ordinary"
                | "ordinary-submit"
                | "ordinary-wait"
                | "ordinary-ask"
                | "park-first"
                | "park-second"
        ) {
            let trial = input
                .trial_arm
                .as_ref()
                .map(|(trial, arm)| crate::gate::trial_arm::TrialArm::parse(trial, arm).unwrap());
            let at = match &input.at {
                Some(at) => model::instant(at).unwrap(),
                None => now,
            };
            let park = if input.operation.starts_with("park-") {
                ParkIntent {
                    summary: Some(input.operation.clone()),
                    excludes: Some("Fixture scope".into()),
                    test: Some("Fixture checks".into()),
                    verified: Some("Fixture evidence".into()),
                    no_item: Some("Isolated gate admission fixture".into()),
                    proof_event: Some("The fixture records a result".into()),
                    ..ParkIntent::default()
                }
            } else {
                ParkIntent::default()
            };
            crate::gate::run(
                "fixture",
                None,
                input.manifest.as_ref().map(PathBuf::from),
                "fixture",
                input.operation == "ordinary-wait",
                input.operation == "ordinary-submit",
                false,
                park,
                None,
                None,
                false,
                None,
                None,
                at,
                trial,
                None,
                input.measurement.as_deref(),
                input.operation == "ordinary-ask",
            )
            .await
            .unwrap();
            return;
        }
        if input.operation == "conductor-relaunch" {
            crate::train::qualification_relaunch(
                &input.jobs,
                input.manifest.as_deref().unwrap(),
                input.checkout.as_deref().unwrap(),
                &input.packet,
            )
            .await;
            return;
        }
        if input.operation == "conductor" {
            crate::train::qualification_launch(
                &input.jobs,
                input.manifest.as_deref().unwrap(),
                "fixture",
                &{
                    let output = std::process::Command::new("git")
                        .args(["rev-parse", "HEAD"])
                        .output()
                        .unwrap();
                    assert!(output.status.success());
                    String::from_utf8(output.stdout).unwrap().trim().to_owned()
                },
            )
            .await
            .unwrap();
            return;
        }
        capability_on(&doors).await.unwrap();
        if input.operation == "observe" {
            let (_, receipt) = submission::original_on(&doors, &input.packet)
                .await
                .unwrap();
            eprintln!(
                "original durable acceptance {}",
                serde_json::to_string(&receipt).unwrap()
            );
            return;
        }
        if input.operation == "supervise" {
            submission::launch_on(&doors, &input.packet, now + chrono::Duration::days(1))
                .await
                .unwrap();
            return;
        }
        if existing_on(&doors, "fixture", &input.packet)
            .await
            .unwrap()
            .is_some()
        {
            return;
        }
        renew_on(&doors, &input.packet, now).await.unwrap();
        let manifest = fixture_manifest(&input.packet, "");
        let (intent, mut bytes) = prepare_on(
            &doors,
            &input.packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &manifest,
        )
        .await
        .unwrap();
        if input.operation == "submit" {
            submission::submit_on(&doors, &intent, &json!({}))
                .await
                .unwrap();
            return;
        }
        if input.tamper_bytes {
            bytes.push(b' ');
        }
        create_on(&doors, &intent, &bytes, now).await.unwrap();
    });
}

#[derive(Default)]
struct Native {
    submission_barrier: AtomicU8,
    binding_barrier: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    binding_reply_lost: AtomicU8,
    binding_list_fault: AtomicU8,
    binding_commands: Mutex<Vec<Value>>,
    policy_fault: AtomicU8,
    priority_fault: AtomicU8,
    execution: Mutex<Option<Execution>>,
    executions: Mutex<Vec<Value>>,
    jobs_requests: Mutex<Vec<String>>,
    owner_note_refused: Mutex<Option<String>>,
    owner_note_reply_lost: AtomicU8,
    claim_fault: AtomicU8,
    claim_commands: Mutex<Vec<Value>>,
    jobs: Mutex<std::collections::BTreeMap<String, Value>>,
    accepted: AtomicUsize,
    // 0 success; 1 reject; 2 accept but fail reply; 3 pause before
    // acceptance then reject; 4 accept then pause before reply.
    behavior: AtomicU8,
    // 0 echo the request; 1 add the exact server defaults the live API
    // server added to train 48bbc0b3's gate Job (971c9006); 2 those
    // defaults plus one admitted value that is NOT a default.
    defaults: AtomicU8,
    barrier_outcome: AtomicU8,
    reached: Notify,
    release: Notify,
    finished: Notify,
    requests: Mutex<Vec<String>>,
    // The bay claims (backlog ac8d3157), kept apart from `jobs` so every
    // count of gate Jobs above still counts gate Jobs only; their requests
    // are logged with a `BAY ` prefix for the same reason.
    bays: Mutex<std::collections::BTreeMap<String, Value>>,
    // What `/api/cadence/rules/{rule}/last-firing` answers — the firing the
    // cadence door would hand back, observations and all (backlog
    // 443023a4). `None` answers null: the rule never fired.
    last_firing: Mutex<Option<Value>>,
    // The one instant every acceptance receipt is read back at, so two
    // requests tie (review 2504a449 F1); the wall clock never gives a tie.
    one_instant: Mutex<Option<chrono::DateTime<chrono::Utc>>>,
    // A pass that dies between two of its writes to the jobs API: `writes`
    // is every write since it was cleared, but for the line's own
    // annotations; once `cut_after` of them have landed the API is dark.
    writes: Mutex<Vec<String>>,
    cut_after: AtomicUsize,
    dark: std::sync::atomic::AtomicBool,
    // 1: the next gate-run filed is refused, as is every one after it.
    // 2: each is filed with a measurement marker its launcher never wrote.
    filing_refused: AtomicU8,
    // 1: the next negative claim waits at the acceptance barrier.
    negative_barrier: AtomicU8,
    // One GET answered by the test: (path, reads of it answered truly
    // first, status, body).
    read_fault: Mutex<Option<(String, usize, u16, String)>>,
    // Hosts the gates row, as read, no longer allocates.
    gates_without: Mutex<Vec<&'static str>>,
}
#[derive(Clone)]
struct Execution {
    origin: PathBuf,
    root: PathBuf,
}

/// Execute the shipped current run.sh checkout and gate invocation,
/// with only its mount paths relocated into this fixture. Host setup,
/// credentials, private caches and all other runner stages are excluded.
async fn execute_current_runner(execution: &Execution, job: &Value) -> Value {
    let name = job["metadata"]["name"].as_str().unwrap();
    let work = execution.root.join(name);
    std::fs::create_dir_all(&work).unwrap();
    let checkout = work.join("repo");
    let clone = tokio::process::Command::new("git")
        .args(["clone", "--quiet"])
        .arg(&execution.origin)
        .arg(&checkout)
        .output()
        .await
        .unwrap();
    assert!(
        clone.status.success(),
        "{}",
        String::from_utf8_lossy(&clone.stderr)
    );
    let source = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../infra/gate-runner/run.sh"),
    )
    .unwrap();
    let checkout_source = source
        .split_once("# --- gated sha (begin) ---\n")
        .unwrap()
        .1
        .split_once("# --- gated sha (end) ---")
        .unwrap()
        .0;
    let invocation = source
        .split_once("if BOSS_GATE_RECEIPT=\"$RECEIPT\" ./infra/gate.sh")
        .unwrap()
        .1;
    let invocation = format!(
        "if BOSS_GATE_RECEIPT=\"$RECEIPT\" ./infra/gate.sh{}\nfi\n",
        invocation.split_once("\nfi").unwrap().0
    )
    .replace("/gate-target", work.to_str().unwrap());
    let script = work.join("execute.sh");
    std::fs::write(
        &script,
        format!(
            "set -euo pipefail\nfail_lost() {{ echo \"$*\" >&2; exit 7; }}\n{}\nRECEIPT='{}'\n{}",
            checkout_source,
            work.join("receipt.json").display(),
            invocation
        ),
    )
    .unwrap();
    // The executor the binder bound, in whichever list the pod declares
    // it: an init container on the judged-init layout (3e2c8ddc).
    let gate = job.pointer(&super::gate_executor(job).unwrap()).unwrap();
    assert_eq!(gate["name"], "gate", "the bound executor is the gate");
    assert_eq!(
        gate["command"],
        json!(["bash", "/repo-script/run.sh"]),
        "this control covers the actual current launcher command"
    );
    let mut command = tokio::process::Command::new("bash");
    command.arg(&script).current_dir(&checkout);
    for key in ["GATE_BRANCH", "GATE_MODE", "GATE_SHA"] {
        let value = gate["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|value| value["name"] == key)
            .and_then(|value| value["value"].as_str())
            .unwrap_or("");
        command.env(key, value);
    }
    let output = command.output().await.unwrap();
    let receipt = std::fs::read(work.join("receipt.json")).unwrap_or_default();
    json!({"status":output.status.code(),"stdout":output.stdout,"stderr":output.stderr,
        "receipt":receipt,"job":job})
}

// A disconnected client can cancel its HTTP response future. That does not
// undo an already persisted Job, and must not strand the fixture's observer.
struct Barrier {
    native: Arc<Native>,
    released: bool,
}
impl Drop for Barrier {
    fn drop(&mut self) {
        self.native
            .barrier_outcome
            .store(if self.released { 1 } else { 2 }, Ordering::SeqCst);
        self.native.finished.notify_one();
    }
}
async fn acceptance_barrier(native: &Arc<Native>) {
    let mut guard = Barrier {
        native: native.clone(),
        released: false,
    };
    native.reached.notify_one();
    native.release.notified().await;
    guard.released = true;
}
/// What a real API server adds to the gate Job on admission, and ONLY
/// that: the sites the retained request/admitted pair from train 48bbc0b3
/// differed at (971c9006). Each is written only where the request left
/// it absent, as the server defaults it. Every image the gate manifest
/// names carries a non-latest tag, so an absent pull policy defaults to
/// IfNotPresent; the assertion keeps that premise honest.
///
/// AND IT DROPS AN EMPTY ENV VALUE (backlog e1943ef0, 0c77e4db). An
/// EnvVar's `value` is omitempty, so the server stores a full gate's
/// `{"name":"GATE_MODE","value":""}` as `{"name":"GATE_MODE"}`. Measured
/// on the live full gate 3328a09f (2026-10-19T04:40:59Z): its retained
/// request and the Job read back at launch differ at exactly the sites
/// above plus `initContainers/1/env/2/value ""` dropped. Until this line
/// the fixture kept the empty value, so every durable FULL submission
/// here bound trivially while the only durable submission on the record
/// (0e7a03d7) had its launch refused as "does not match the complete
/// recorded request" for exactly this.
fn admit_with_server_defaults(job: &mut Value) {
    job["metadata"]["generation"] = json!(1);
    for collection in ["initContainers", "containers"] {
        let Some(containers) = job["spec"]["template"]["spec"][collection].as_array_mut() else {
            continue;
        };
        for container in containers {
            let fields = container.as_object_mut().unwrap();
            fields
                .entry("terminationMessagePath")
                .or_insert_with(|| json!("/dev/termination-log"));
            fields
                .entry("terminationMessagePolicy")
                .or_insert_with(|| json!("File"));
            if collection == "initContainers" && !fields.contains_key("imagePullPolicy") {
                let image = fields["image"].as_str().unwrap();
                let tag = image.rsplit('/').next().unwrap().split_once(':');
                assert!(tag.is_some_and(|(_, tag)| tag != "latest"), "{image}");
                fields.insert("imagePullPolicy".into(), json!("IfNotPresent"));
            }
            for entry in fields
                .get_mut("env")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if entry.get("value") == Some(&json!("")) {
                    entry.as_object_mut().unwrap().remove("value");
                }
                if let Some(field) = entry
                    .pointer_mut("/valueFrom/fieldRef")
                    .and_then(Value::as_object_mut)
                {
                    field.entry("apiVersion").or_insert_with(|| json!("v1"));
                }
            }
        }
    }
}

/// A stored Job as the real API LISTS it: a typed list's items carry no
/// `kind` or `apiVersion` — they live once, on the list. This fixture
/// listed them whole, so the census's per-item kind check passed here and
/// refused every non-empty census live (backlog d561255c, 2026-10-20).
fn as_listed(job: &Value) -> Value {
    let mut item = job.clone();
    if let Some(fields) = item.as_object_mut() {
        fields.remove("kind");
        fields.remove("apiVersion");
    }
    item
}

fn status(code: StatusCode, reason: &str) -> Response {
    (code,Json(json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":reason,"message":reason,"code":code.as_u16()}))).into_response()
}
/// The bay reservation's own reads and writes (backlog ac8d3157): the
/// claim list, a claim CREATE, a UID-preconditioned claim DELETE, and the
/// runner pod list. Names are unique as the real server keeps them, and a
/// claim is stamped with the real clock, as the server stamps it.
async fn bay_api(state: &Native, method: &Method, uri: &Uri, body: &Bytes) -> Option<Response> {
    let base = "/apis/batch/v1/namespaces/fixture/jobs";
    let path = uri.path();
    let claim_list = path == base
        && *method == Method::GET
        && uri
            .query()
            .is_some_and(|q| q.contains("app%3Dgate-bay-claim"));
    let claim_post = path == base
        && *method == Method::POST
        && serde_json::from_slice::<Value>(body)
            .ok()
            .is_some_and(|j| j.pointer("/metadata/labels/app") == Some(&json!(bay::CLAIM_APP)));
    let claim_delete = *method == Method::DELETE
        && path
            .strip_prefix(&format!("{base}/"))
            .is_some_and(|name| name.starts_with(bay::CLAIM_PREFIX));
    let pods = *method == Method::GET && path == "/api/v1/namespaces/fixture/pods";
    if !(claim_list || claim_post || claim_delete || pods) {
        return None;
    }
    state
        .requests
        .lock()
        .await
        .push(format!("BAY {method} {uri}"));
    if pods {
        return Some(Json(json!({"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"1"},"items":[]})).into_response());
    }
    let mut bays = state.bays.lock().await;
    if claim_list {
        let items: Vec<Value> = bays.values().map(as_listed).collect();
        return Some(Json(json!({"apiVersion":"batch/v1","kind":"JobList","metadata":{"resourceVersion":"1"},"items":items})).into_response());
    }
    if claim_post {
        let mut claim: Value = serde_json::from_slice(body).unwrap();
        let name = claim["metadata"]["name"].as_str().unwrap().to_owned();
        if bays.contains_key(&name) {
            return Some(status(StatusCode::CONFLICT, "AlreadyExists"));
        }
        claim["metadata"]["uid"] = json!(Uuid::new_v4());
        claim["metadata"]["creationTimestamp"] = json!(chrono::Utc::now().to_rfc3339());
        bays.insert(name, claim.clone());
        return Some((StatusCode::CREATED, Json(claim)).into_response());
    }
    let name = path.rsplit('/').next().unwrap_or_default();
    let wanted = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|options| options.pointer("/preconditions/uid").cloned());
    match bays.get(name) {
        None => Some(status(StatusCode::NOT_FOUND, "NotFound")),
        Some(claim)
            if wanted
                .as_ref()
                .is_some_and(|uid| claim["metadata"]["uid"] != *uid) =>
        {
            Some(status(StatusCode::CONFLICT, "Conflict"))
        }
        Some(_) => {
            bays.remove(name);
            Some(
                Json(json!({"kind":"Status","apiVersion":"v1","status":"Success"})).into_response(),
            )
        }
    }
}

async fn native_api(
    State(state): State<Arc<Native>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    if let Some(answer) = bay_api(&state, &method, &uri, &body).await {
        return answer;
    }
    let path = uri.path();
    state.requests.lock().await.push(format!("{method} {uri}"));
    match path {
        "/openapi/v3"=>return Json(json!({"paths":{"apis/batch/v1":{"serverRelativeURL":"/openapi/v3/apis/batch/v1?hash=fixture"}}})).into_response(),
        "/openapi/v3/apis/batch/v1"=>return Json(json!({"openapi":"3.0.0","info":{"title":"isolated native qualification","version":"v1"},"paths":{"/apis/batch/v1/namespaces/{namespace}/jobs":{"patch":{"x-kubernetes-group-version-kind":{"group":"batch","version":"v1","kind":"Job"},"parameters":[{"name":"fieldValidation","in":"query","schema":{"type":"string"}}],"responses":{"201":{"description":"created"}}}}},"components":{"schemas":{}}})).into_response(),
        "/openapi/v2"=>return Json(json!({"swagger":"2.0","info":{"title":"isolated native qualification","version":"v1"},"paths":{},"definitions":{"io.k8s.api.batch.v1.Job":{"type":"object","x-kubernetes-group-version-kind":[{"group":"batch","version":"v1","kind":"Job"}],"properties":{"apiVersion":{"type":"string"},"kind":{"type":"string"},"metadata":{"type":"object","additionalProperties":true},"spec":{"type":"object","additionalProperties":true}}}}})).into_response(),
        "/api/v1/namespaces/fixture"=>return Json(json!({"apiVersion":"v1","kind":"Namespace","metadata":{"name":"fixture"}})).into_response(),
        "/api"=>return Json(json!({"apiVersion":"v1","kind":"APIVersions","versions":["v1"]})).into_response(),
        "/api/v1"=>return Json(json!({"apiVersion":"v1","kind":"APIResourceList","groupVersion":"v1","resources":[]})).into_response(),
        "/apis"=>return Json(json!({"apiVersion":"v1","kind":"APIGroupList","groups":[{"name":"batch","versions":[{"groupVersion":"batch/v1","version":"v1"}],"preferredVersion":{"groupVersion":"batch/v1","version":"v1"}}]})).into_response(),
        "/apis/batch/v1"=>return Json(json!({"apiVersion":"v1","kind":"APIResourceList","groupVersion":"batch/v1","resources":[{"name":"jobs","singularName":"job","namespaced":true,"kind":"Job","verbs":["create","get","list"]}]})).into_response(),
        _=>{}
    }
    let base = "/apis/batch/v1/namespaces/fixture/jobs";
    if path == base && method == Method::GET {
        let url = reqwest::Url::parse(&format!("http://fixture.invalid{uri}")).unwrap();
        let selector = url
            .query_pairs()
            .find(|(key, _)| key == "labelSelector")
            .map(|(_, value)| value.into_owned());
        let terms = selector
            .as_deref()
            .unwrap_or("")
            .split(',')
            .filter(|term| !term.is_empty())
            .map(|term| term.split_once('='))
            .collect::<Option<Vec<_>>>();
        let Some(terms) = terms else {
            return status(StatusCode::BAD_REQUEST, "UnsupportedFixtureSelector");
        };
        // A selector reads ONE collection, as the real API's does: the
        // bay claims are Jobs in the same namespace, so a census on the
        // packet label alone sees them too. Listing `jobs` alone hid that,
        // and three gate-runs were retained live as "multiple native Jobs
        // carry this packet" (backlog 5e07d2a0, 2026-11-14).
        let mut stored: Vec<Value> = state.jobs.lock().await.values().cloned().collect();
        stored.extend(state.bays.lock().await.values().cloned());
        let items = stored
            .iter()
            .filter(|job| {
                terms.iter().all(|(key, value)| {
                    job.pointer("/metadata/labels")
                        .and_then(|labels| labels.get(*key))
                        .and_then(Value::as_str)
                        == Some(*value)
                })
            })
            .map(as_listed)
            .collect::<Vec<_>>();
        return Json(json!({"apiVersion":"batch/v1","kind":"JobList","metadata":{"resourceVersion":"1"},"items":items})).into_response();
    }
    if path == base && method == Method::POST {
        if !uri.query().is_some_and(|query| {
            query
                .split('&')
                .any(|field| field == "fieldValidation=Strict")
        }) {
            return status(StatusCode::BAD_REQUEST, "StrictValidationRequired");
        }
        let mut job: Value = match serde_json::from_slice(&body) {
            Ok(job) => job,
            Err(_) => return status(StatusCode::BAD_REQUEST, "Invalid"),
        };
        let behavior = state.behavior.load(Ordering::SeqCst);
        if behavior == 3 {
            acceptance_barrier(&state).await;
            return status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "RejectedBeforeAcceptance",
            );
        }
        if behavior == 1 {
            return status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "RejectedBeforeAcceptance",
            );
        }
        let name = match job.pointer("/metadata/name").and_then(Value::as_str) {
            Some(name) => name.to_owned(),
            None => match job
                .pointer("/metadata/generateName")
                .and_then(Value::as_str)
            {
                Some(prefix) => format!("{prefix}{}", &Uuid::new_v4().simple().to_string()[..5]),
                None => return status(StatusCode::BAD_REQUEST, "MissingName"),
            },
        };
        job["metadata"]["name"] = json!(name);
        {
            let mut jobs = state.jobs.lock().await;
            if jobs.contains_key(&name) {
                return status(StatusCode::CONFLICT, "AlreadyExists");
            }
            job["metadata"]["uid"] = json!(Uuid::new_v4());
            job["metadata"]["creationTimestamp"] = json!("2026-10-15T13:00:01Z");
            job["metadata"]["resourceVersion"] = json!("1");
            if behavior == 5 {
                job["spec"]["template"]["spec"]["initContainers"] =
                    json!([{"name":"unexpected","image":"fixture.invalid/injected"}]);
            }
            match state.defaults.load(Ordering::SeqCst) {
                0 => {}
                changed => {
                    admit_with_server_defaults(&mut job);
                    if changed == 2 {
                        job["spec"]["template"]["spec"]["initContainers"][0]["terminationMessagePolicy"] =
                            json!("FallbackToLogsOnError");
                    }
                }
            }
            jobs.insert(name, job.clone());
            state.accepted.fetch_add(1, Ordering::SeqCst);
        }
        if behavior == 4 {
            acceptance_barrier(&state).await;
        }
        let execution = { state.execution.lock().await.clone() };
        if let Some(execution) = execution {
            let record = execute_current_runner(&execution, &job).await;
            state.executions.lock().await.push(record);
        }
        if behavior == 2 {
            return status(StatusCode::SERVICE_UNAVAILABLE, "ReplyLostAfterAcceptance");
        }
        return (StatusCode::CREATED, Json(job)).into_response();
    }
    if let Some(name) = path.strip_prefix(&format!("{base}/")) {
        return match state.jobs.lock().await.get(name) {
            Some(job) => Json(job.clone()).into_response(),
            None => status(StatusCode::NOT_FOUND, "NotFound"),
        };
    }
    status(StatusCode::NOT_FOUND, "UnknownFixtureRoute")
}

struct Fixture {
    input: Input,
    repo: Arc<boss_jobs::InMemoryJobs>,
    native: Arc<Native>,
    _files: tempfile::TempDir,
    servers: Vec<tokio::task::JoinHandle<()>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
    }
}
async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    (
        url,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}
async fn claim_reply_fault(
    State(native): State<Arc<Native>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    native
        .jobs_requests
        .lock()
        .await
        .push(format!("{} {}", request.method(), request.uri()));
    if native.dark.load(Ordering::SeqCst) {
        return status(StatusCode::SERVICE_UNAVAILABLE, "Dark");
    }
    if request.method() == Method::GET {
        let path = request.uri().path().to_owned();
        let mut fault = native.read_fault.lock().await;
        if let Some((at, before, code, body)) = fault.take() {
            if at == path && before == 0 {
                return Response::builder()
                    .status(code)
                    .body(axum::body::Body::from(body))
                    .unwrap();
            }
            *fault = Some((at.clone(), before - usize::from(at == path), code, body));
        }
        drop(fault);
        let gone = native.gates_without.lock().await.clone();
        if path == crate::gate::gates_versions_path() && !gone.is_empty() {
            let response = next.run(request).await;
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024);
            let row = serde_json::from_slice(&body.await.unwrap()).unwrap();
            return Json(gates_less(row, &gone)).into_response();
        }
    }
    if request.method() == Method::POST
        && request.uri().path() == "/api/jobs"
        && native.filing_refused.load(Ordering::SeqCst) == 1
    {
        return status(StatusCode::FORBIDDEN, "FilingRefused");
    }
    let request = if request.method() == Method::POST
        && request.uri().path() == "/api/jobs"
        && native.filing_refused.load(Ordering::SeqCst) == 2
    {
        let (mut parts, body) = request.into_parts();
        let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
        let mut body: Value = serde_json::from_slice(&bytes).unwrap();
        body["metadata"][boss_jobs::stranded::MEASUREMENT_ONLY] =
            json!({"version": 1, "reason": "written by somebody else"});
        parts.headers.remove(axum::http::header::CONTENT_LENGTH);
        axum::extract::Request::from_parts(parts, axum::body::Body::from(body.to_string()))
    } else {
        request
    };
    let annotation =
        request.method() == Method::PATCH && request.uri().path().matches('/').count() == 4;
    if request.method() != Method::GET && !annotation {
        let write = format!("{} {}", request.method(), request.uri().path());
        let response = jobs_api_faults(&native, request, next).await;
        if response.status().is_success() {
            let mut writes = native.writes.lock().await;
            writes.push(write);
            if writes.len() == native.cut_after.load(Ordering::SeqCst) {
                native.dark.store(true, Ordering::SeqCst);
            }
        }
        return response;
    }
    jobs_api_faults(&native, request, next).await
}
/// The gates lineage `versions` with no allocation for the hosts `gone`.
fn gates_less(mut versions: Value, gone: &[&str]) -> Value {
    let rows = if versions.is_array() {
        &mut versions
    } else {
        &mut versions["data"]
    };
    for row in rows.as_array_mut().unwrap() {
        let hosts = row["allocation"].as_object_mut().unwrap();
        for node in gone {
            hosts.remove(&format!("host:{node}")).unwrap();
        }
    }
    versions
}
async fn jobs_api_faults(
    native: &Arc<Native>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if request.method() == Method::PATCH
        && native.owner_note_refused.lock().await.as_deref() == Some(request.uri().path())
    {
        if native.owner_note_reply_lost.swap(0, Ordering::SeqCst) == 1 {
            let response = next.run(request).await;
            return if response.status().is_success() {
                status(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "OwnerNoteCommittedReplyLost",
                )
            } else {
                response
            };
        }
        return status(StatusCode::SERVICE_UNAVAILABLE, "OwnerNoteUnavailable");
    }
    if request.method() == Method::GET
        && request.uri().path() == "/api/jobs"
        && request
            .uri()
            .query()
            .is_some_and(|query| query.contains("metadata="))
        && native.binding_list_fault.load(Ordering::SeqCst) == 1
    {
        return Json(json!({"total":1,"data":[]})).into_response();
    }
    // The retained binding of a run read back naming another gate.
    if request.method() == Method::GET
        && request.uri().path().contains("/metadata/conditional/")
        && native.binding_list_fault.load(Ordering::SeqCst) == 2
    {
        let (parts, body) = next.run(request).await.into_parts();
        let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
        let receipt: Value = serde_json::from_slice(&bytes).unwrap();
        let bound = format!("/command/patch/{}/gate_run", source_claim::GATE_REQUEST);
        let Some(gate) = receipt.pointer(&bound).and_then(Value::as_str) else {
            return (parts.status, Json(receipt)).into_response();
        };
        // Everywhere it is named, so the receipt still agrees with itself.
        let text = receipt
            .to_string()
            .replace(gate, &Uuid::new_v4().to_string());
        let receipt: Value = serde_json::from_str(&text).unwrap();
        return (parts.status, Json(receipt)).into_response();
    }
    if request.method() == Method::GET
        && request.uri().path().contains("/metadata/conditional/")
        && let Some(instant) = *native.one_instant.lock().await
    {
        let (parts, body) = next.run(request).await.into_parts();
        let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
        let mut receipt: Value = serde_json::from_slice(&bytes).unwrap();
        receipt["applied_at"] = json!(instant);
        return (parts.status, Json(receipt)).into_response();
    }
    if native.priority_fault.load(Ordering::SeqCst) == 1
        && request.method() == Method::GET
        && request.uri().path() == "/api/jobs"
        && request
            .uri()
            .query()
            .is_some_and(|q| q.contains("kind=pr-train"))
    {
        return status(
            StatusCode::SERVICE_UNAVAILABLE,
            "agents registry could not answer; retry, role is unknown",
        );
    }
    if request.method() == Method::GET && request.uri().path().starts_with("/api/delivery/policy/")
    {
        let fault = native.policy_fault.load(Ordering::SeqCst);
        if fault == 3 {
            return status(StatusCode::SERVICE_UNAVAILABLE, "PolicyReadUnknown");
        }
        if fault == 5 {
            return status(StatusCode::NOT_FOUND, "PolicyReadAbsent");
        }
        let pinned = request.uri().path().contains("/versions/");
        let response = next.run(request).await;
        if !response.status().is_success() || fault == 0 {
            return response;
        }
        let (parts, body) = response.into_parts();
        let mut value: Value =
            serde_json::from_slice(&axum::body::to_bytes(body, 1024 * 1024).await.unwrap())
                .unwrap();
        match fault {
            1 => {
                value.as_object_mut().unwrap().remove("gate_queue_owner");
            }
            // The pinned row disagrees with the active one, and a budget
            // the table would refuse: the two shapes these faults stood
            // for when they rode on `gate_max_concurrent`, which the
            // policy no longer carries (item 0a78f8f8).
            2 if pinned => value["stall_hours"] = json!(99),
            4 => value["gate_queue_owner"] = json!("unrecognized"),
            6 => value["stall_hours"] = json!(0),
            7 => value["gate_queue_owner"] = json!("resident"),
            // Which owner the bundle declares is a policy decision that
            // moves (e1943ef0); a control that needs the legacy owner
            // names it, never inherits it.
            8 => value["gate_queue_owner"] = json!("legacy"),
            _ => {}
        }
        return axum::response::Response::from_parts(
            parts,
            axum::body::Body::from(serde_json::to_vec(&value).unwrap()),
        );
    }
    if request.method() != Method::POST || !request.uri().path().ends_with("/metadata/conditional")
    {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
    let command: Value = serde_json::from_slice(&bytes).unwrap();
    let binding = command
        .get("patch")
        .and_then(|patch| patch.get(source_claim::GATE_REQUEST))
        .is_some();
    if binding {
        native.binding_commands.lock().await.push(command.clone());
        let barrier = native.binding_barrier.lock().await.clone();
        if let Some(barrier) = barrier {
            barrier.wait().await;
        }
    }
    if command.pointer("/patch/gate_orphan_claim").is_some()
        && native.negative_barrier.swap(0, Ordering::SeqCst) == 1
    {
        acceptance_barrier(native).await;
    }
    let submitting = command.pointer("/patch/gate_submission").is_some();
    let sending = command
        .pointer("/patch/gate_launch_attempt/state")
        .and_then(Value::as_str)
        == Some("sending");
    let fault = if sending {
        native.claim_commands.lock().await.push(command);
        native.claim_fault.swap(0, Ordering::SeqCst)
    } else {
        0
    };
    if fault == 2 {
        return status(
            StatusCode::SERVICE_UNAVAILABLE,
            "BeforeCommitReplyUnavailable",
        );
    }
    let response = next
        .run(axum::extract::Request::from_parts(
            parts,
            axum::body::Body::from(bytes),
        ))
        .await;
    if submitting
        && response.status().is_success()
        && native.submission_barrier.swap(0, Ordering::SeqCst) == 1
    {
        acceptance_barrier(native).await;
    }
    if fault == 1 && response.status().is_success() {
        return status(StatusCode::SERVICE_UNAVAILABLE, "CommittedReplyUnavailable");
    }
    if binding
        && response.status().is_success()
        && native.binding_reply_lost.swap(0, Ordering::SeqCst) == 1
    {
        return status(
            StatusCode::SERVICE_UNAVAILABLE,
            "GateBindingCommittedReplyLost",
        );
    }
    response
}
/// The login a registered agent signs in with; the jobs API's login door
/// resolves it to that agent's canonical id before any write is judged.
const FIXTURE_ALIAS: &str = "builder@example.invalid";

/// The recorded `prove-gate-volume` run that makes `node` a host a
/// request may be bound to (`node_binding::proof_of`).
async fn prove_gate_volume(repo: &boss_jobs::InMemoryJobs, node: &str) {
    let mut proof = boss_core::job::Job::new(
        "ops-request",
        boss_core::job::Subject::new("custom", "forge"),
        format!("prove-gate-volume {node} on forge"),
        "agent-test",
        boss_core::job::Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
    );
    proof.status = boss_core::job::JobStatus::Closed;
    proof.metadata = json!({"verb": "prove-gate-volume", "args": [node], "host": "forge"});
    repo.create_job(&proof).await.unwrap();
    let mut execute = boss_core::job::Step::new(proof.id, "task", "Run prove-gate-volume", 3);
    execute.spec_slug = Some("execute".into());
    execute.status = boss_core::job::StepStatus::Completed;
    execute.metadata = json!({
        "disposition": "answered", "exit_code": "0", "output": "ran\n",
        "effect": format!(
            "prove-gate-volume: PROVEN {node} device 66311 marker /gate-runs/.gate-volume \
             — Job gate-volume-proof completed on {node}, and its log reads the marker \
             back: proven 2026-11-11T20:11:50Z node={node}"
        ),
    });
    repo.add_step(&execute).await.unwrap();
}

impl Fixture {
    async fn new() -> Self {
        Self::configured(None, false).await
    }
    /// The jobs API behind the REAL login door, with `agent-test`
    /// registered under [`FIXTURE_ALIAS`] — the live shape in which a
    /// gate signed as an alias meets a receipt naming the canonical id.
    async fn aliased() -> Self {
        Self::configured_with(None, false, true, &["w-1"]).await
    }
    async fn configured(schema: Option<Value>, for_cli: bool) -> Self {
        Self::configured_with(schema, for_cli, false, &["w-1"]).await
    }
    /// `hosts`: the nodes whose gate volume is proven on the record.
    async fn configured_with(
        schema: Option<Value>,
        for_cli: bool,
        login: bool,
        hosts: &[&str],
    ) -> Self {
        Self::configured_moving(schema, for_cli, login, hosts, None).await
    }
    /// `bound`: the minutes the gates row declares a request may wait
    /// before it moves; none is the shipped row.
    async fn configured_moving(
        schema: Option<Value>,
        for_cli: bool,
        login: bool,
        hosts: &[&str],
        bound: Option<u32>,
    ) -> Self {
        use boss_jobs::registry::InMemoryWorkflows;
        // Hold both declared service ports on a unique loopback address.
        // This exercises live door address derivation without a shared
        // fixed-port race, real estate endpoint, token or global env edit.
        let listeners = if for_cli {
            let mut reserved = None;
            for _ in 0..100 {
                let id = Uuid::new_v4();
                let bytes = id.as_bytes();
                let ip = std::net::Ipv4Addr::new(
                    127,
                    bytes[0] % 250 + 1,
                    bytes[1] % 250 + 1,
                    bytes[2] % 250 + 1,
                );
                if let Ok(jobs) =
                    tokio::net::TcpListener::bind((ip, boss_ports::prod("jobs") as u16)).await
                    && let Ok(content) =
                        tokio::net::TcpListener::bind((ip, boss_ports::prod("content") as u16))
                            .await
                {
                    reserved = Some((jobs, content));
                    break;
                }
            }
            Some(reserved.expect("bounded unique loopback service sockets"))
        } else {
            None
        };
        let native = Arc::new(Native::default());
        let (kube, kube_server) = serve(
            Router::new()
                .fallback(native_api)
                .with_state(native.clone()),
        )
        .await;
        let packet = Uuid::new_v4();
        let mut job = boss_core::job::Job::new(
            "gate-run",
            boss_core::job::Subject::new("custom", "fixture"),
            "Fixture gate",
            "agent-test",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 15).unwrap(),
        );
        job.id = boss_core::job::JobId::from_uuid(packet);
        job.status = boss_core::job::JobStatus::Open;
        job.metadata =
            json!({"branch":"fixture","sha":FIXTURE_HEAD,"worktree":"fixture-original-checkout"});
        let registry = Arc::new(InMemoryWorkflows::for_fixture());
        let mut protocol =
            boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
                .unwrap()
                .into_iter()
                .find(|row| row.kind == "gate-run")
                .unwrap();
        if let Some(schema) = schema {
            protocol.metadata_schema = schema;
        }
        registry.seed(protocol).unwrap();
        for protocol in
            boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
                .unwrap()
                .into_iter()
                .filter(|row| {
                    matches!(
                        row.kind.as_str(),
                        "agent-run"
                            | "backlog-item"
                            | "pr-train"
                            | "ship-a-change"
                            | "protocol-experiment"
                    )
                })
        {
            registry.seed(protocol).unwrap();
        }

        // Model an already admitted row before the current registry read. This
        // permits corrupt/read-skew protocol controls without asking admission
        // to accept a malformed declaration (which it correctly refuses).
        let repo = boss_jobs::InMemoryJobs::new();
        repo.create_job(&job).await.unwrap();
        // w-1's gate volume is proven ON THE RECORD, as ops-requests
        // 4c56af06 and 690b7fa7 prove it live: the launcher offers only a
        // proven host (review 44e711b4 A4), so a fixture without the
        // record would render every request unbound.
        for node in hosts {
            prove_gate_volume(&repo, node).await;
        }
        let repo = Arc::new(repo.with_workflows(registry.clone()));
        let bus = boss_testing::RecordingEventBus::new();
        let mut state = boss_jobs::http::JobsApiState::minimal(
            repo.clone(),
            bus.clone(),
            boss_core::publisher::DomainPublisher::new(bus, "jobs"),
            Arc::new(boss_policy_client::PermissivePolicyClient),
            Arc::new(boss_clock_client::WallClockClient),
        );
        state.kind_registry = Some(registry);
        let policy = boss_jobs::seed_loader::load_delivery_policies(
            boss_jobs::delivery_policy_seed::platform_delivery_policy_path(),
        )
        .unwrap()
        .into_iter()
        .find(|row| row.row.name == "train-conductor")
        .unwrap();
        let delivery = Arc::new(boss_jobs::delivery::InMemoryDeliveryPolicy::new(vec![
            boss_jobs::delivery::StoredPolicy {
                row: policy.row,
                status: "active".into(),
            },
        ]));
        state.delivery = Some(delivery.clone());
        // The gate capacity is the `gates` station's bays (item
        // 0a78f8f8), so the fixture serves the bundle's own row — the
        // number a reservation and a resident pass hold to.
        let mut gates = boss_jobs::seed_loader::load_stations(
            boss_jobs::station_seed::platform_stations_path(),
        )
        .unwrap()
        .into_iter()
        .find(|row| row.name == boss_jobs::stations::GATES_STATION)
        .unwrap();
        // Not the shipped row's: a test that names no bound is one where
        // no request moves.
        gates.gate_move_after_minutes = bound;
        let stations = boss_jobs::InMemoryStations::new();
        stations.seed(gates).unwrap();
        state.stations = Some(Arc::new(stations));
        let jobs_app = boss_jobs::http::router(state).merge(boss_jobs::delivery::http::router(
            boss_jobs::delivery::http::DeliveryPolicyApiState { repo: delivery },
        ));
        let jobs_app = if login {
            let agents = Arc::new(
                boss_jobs::agents::InMemoryAgents::new().with_agent("agent-test", [FIXTURE_ALIAS]),
            );
            let door = Arc::new(boss_jobs::agents::LoginDoor::new(
                agents.clone(),
                boss_core::publisher::DomainPublisher::new(
                    boss_testing::RecordingEventBus::new(),
                    "jobs",
                ),
            ));
            jobs_app
                .merge(boss_jobs::agents::http::router(
                    boss_jobs::agents::http::AgentsApiState {
                        registry: agents,
                        classes: None,
                        departments: None,
                        pools: None,
                        stations: None,
                    },
                ))
                .layer(axum::middleware::from_fn_with_state(
                    door,
                    boss_jobs::agents::resolve_login,
                ))
        } else {
            jobs_app
        };
        let firing = native.clone();
        let jobs_app = jobs_app.route(
            "/api/cadence/rules/{rule}/last-firing",
            axum::routing::get(move || {
                let native = firing.clone();
                async move {
                    Json(
                        native
                            .last_firing
                            .lock()
                            .await
                            .clone()
                            .unwrap_or(Value::Null),
                    )
                }
            }),
        );
        let jobs_app = jobs_app.layer(axum::middleware::from_fn_with_state(
            native.clone(),
            claim_reply_fault,
        ));
        let (jobs, jobs_server, content_listener) = if let Some((jobs, content)) = listeners {
            let base = format!("http://{}", jobs.local_addr().unwrap());
            (
                base,
                tokio::spawn(async move { axum::serve(jobs, jobs_app).await.unwrap() }),
                Some(content),
            )
        } else {
            let (base, server) = serve(jobs_app).await;
            (base, server, None)
        };
        let content_app =
            boss_content::files::http::router(boss_content::files::http::FilesApiState {
                repo: Arc::new(boss_content::files::InMemoryFileRepository::new()),
                storage: Arc::new(boss_content::files::InMemoryFileStorage::new()),
                publisher: None,
                policy: Arc::new(boss_policy_client::PermissivePolicyClient),
                bucket: "fixture".into(),
                pool: None,
                clock: Arc::new(boss_clock_client::WallClockClient),
            });
        let (content, files_server) = if let Some(listener) = content_listener {
            let base = format!("http://{}", listener.local_addr().unwrap());
            (
                base,
                tokio::spawn(async move { axum::serve(listener, content_app).await.unwrap() }),
            )
        } else {
            serve(content_app).await
        };
        let files = tempfile::tempdir().unwrap();
        let kubeconfig = files.path().join("kubeconfig.json");
        std::fs::write(&kubeconfig,json!({"apiVersion":"v1","kind":"Config","current-context":"fixture","clusters":[{"name":"fixture","cluster":{"server":kube}}],"contexts":[{"name":"fixture","context":{"cluster":"fixture","user":"fixture","namespace":"fixture"}}],"users":[{"name":"fixture","user":{}}]}).to_string()).unwrap();
        Self {
            input: Input {
                jobs,
                content,
                kubeconfig: kubeconfig.display().to_string(),
                cache: files.path().join("cache").display().to_string(),
                packet: packet.to_string(),
                create_program: None,
                tamper_bytes: false,
                operation: String::new(),
                checkout: None,
                manifest: None,
                trial_arm: None,
                measurement: None,
                at: None,
            },
            repo,
            native,
            _files: files,
            servers: vec![kube_server, jobs_server, files_server],
        }
    }
    /// A forge whose branch `fixture` stands at the head returned.
    fn forge_clone(&self) -> (PathBuf, String) {
        let checkout = self._files.path().join("moved-request-clone");
        std::fs::create_dir(&checkout).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(&checkout)
                .args(["-c", "commit.gpgsign=false", "-c", "user.name=Fixture"])
                .args(["-c", "user.email=fixture@example.invalid"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "--initial-branch=fixture"]);
        git(&["commit", "--allow-empty", "-m", "Fixture"]);
        git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
        let head = git(&["rev-parse", "HEAD"]);
        (checkout, head)
    }
    fn ordinary_input(&self, operation: &str) -> Input {
        let checkout = self._files.path().join("ordinary-checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&checkout)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "--initial-branch=main"]);
        git(&["config", "user.name", "Controlled fixture"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        git(&[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "Original fixture source",
        ]);
        git(&["checkout", "-b", "fixture"]);
        git(&["commit", "--allow-empty", "-m", "Unlanded fixture source"]);
        git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
        git(&["fetch", "origin"]);
        // The launch refuses an origin that is not its estate's forge
        // (backlog 0ddc437f); this fixture's forge IS its own checkout.
        let estate = checkout.join(crate::gate::ESTATE_FILE);
        std::fs::create_dir_all(estate.parent().unwrap()).unwrap();
        std::fs::write(
            &estate,
            format!(
                "forge_url = \"{}\"\nforge_repository = \"{}\"\n",
                checkout.parent().unwrap().display(),
                checkout.file_name().unwrap().to_str().unwrap()
            ),
        )
        .unwrap();
        let manifest = checkout.join("gate-runner.yaml");
        let source = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../infra/gate-runner/gate-runner.yaml"),
        )
        .unwrap()
        .replace("namespace: boss-dev", "namespace: fixture");
        std::fs::write(&manifest, source).unwrap();
        let mut input = self.input.clone();
        input.operation = operation.into();
        input.checkout = Some(checkout.display().to_string());
        input.manifest = Some(manifest.display().to_string());
        input
    }
    fn spawn(&self, label: &str) -> tokio::process::Child {
        self.spawn_input(label, &self.input)
    }
    fn spawn_program(&self, label: &str, program: String) -> tokio::process::Child {
        let mut input = self.input.clone();
        input.create_program = Some(program);
        self.spawn_input(label, &input)
    }
    fn spawn_input(&self, label: &str, configuration: &Input) -> tokio::process::Child {
        use std::os::unix::process::CommandExt;
        let input = self._files.path().join(format!("{label}-input.json"));
        std::fs::write(&input, serde_json::to_vec(configuration).unwrap()).unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "gate::reservation::native_tests::isolated_native_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("BOSS_GATE_QUALIFICATION_INPUT", input)
            .stdout(
                std::fs::File::create(self._files.path().join(format!("{label}.stdout"))).unwrap(),
            )
            .stderr(
                std::fs::File::create(self._files.path().join(format!("{label}.stderr"))).unwrap(),
            )
            .process_group(0);
        if let Some(checkout) = &configuration.checkout {
            let host = reqwest::Url::parse(&configuration.jobs)
                .unwrap()
                .host_str()
                .unwrap()
                .to_owned();
            let no_proxy = format!("localhost,127.0.0.1,{host}");
            command
                .env("NO_PROXY", &no_proxy)
                .env("no_proxy", &no_proxy);
            command
                .current_dir(checkout)
                .env("BOSS_JOBS_URL", &configuration.jobs)
                .env(
                    "BOSS_ACTOR",
                    // The sweep signs as the conductor's unit names it.
                    if configuration.operation == "conductor-relaunch" {
                        identity::CONDUCTOR
                    } else {
                        "agent-test"
                    },
                )
                .env_remove("BOSS_AGENT_RUN")
                // The wrapper below is found by name; a door's absolute
                // kubectl would bypass it (7ed1251a).
                .env_remove(crate::door_env::DOOR_KUBECTL_ENV)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("KUBECONFIG", &configuration.kubeconfig);
            let tools = self._files.path().join("cli-tools");
            std::fs::create_dir_all(&tools).unwrap();
            let real = std::process::Command::new("sh")
                .args(["-c", "command -v kubectl"])
                .output()
                .unwrap();
            assert!(real.status.success());
            let quote = |value: &str| format!("'{}'", value.replace('\'', "'\"'\"'"));
            let script = format!(
                "#!/bin/sh\nexec {} --kubeconfig={} --cache-dir={} \"$@\"\n",
                quote(String::from_utf8(real.stdout).unwrap().trim()),
                quote(&configuration.kubeconfig),
                quote(&configuration.cache)
            );
            let wrapper = tools.join("kubectl");
            boss_testing::write_exec(&wrapper, &script);
            command.env(
                "PATH",
                format!("{}:{}", tools.display(), std::env::var("PATH").unwrap()),
            );
        }
        self.ready_file(label).arm(&mut command);
        tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }
    fn ready_file(&self, label: &str) -> boss_testing::reexec::Ready {
        boss_testing::reexec::Ready::at(self._files.path().join(format!("{label}.ready")))
    }
    /// Wait for the worker's `reexec::ready()`. Every bound on a worker
    /// in this file starts here, never at its spawn: the start of this
    /// whole debug binary on a loaded gate pod is the host's, and
    /// counting it redded gates on correct code — "bounded isolated
    /// worker: Elapsed" and "worker did not reach the controlled native
    /// acceptance barrier", gate 00cb53a9 on 2026-10-20 (backlog
    /// 7e30ddb0). A worker that ends before it starts is left to the
    /// caller's own wait to report.
    async fn started(&self, child: &mut tokio::process::Child, label: &str) {
        let _ = self.ready_file(label).wait_async(child).await;
    }
    async fn finish(&self, mut child: tokio::process::Child, label: &str) -> bool {
        self.started(&mut child, label).await;
        let Ok(status) = tokio::time::timeout(WORKER_BACKSTOP, child.wait()).await else {
            // A hang is named only after what the worker printed is kept:
            // its stdout and stderr die with the fixture's scratch dir.
            if let Some(pid) = child.id() {
                let _ = tokio::process::Command::new("kill")
                    .args(["-KILL", "--", &format!("-{pid}")])
                    .status()
                    .await;
            }
            self.record_child(label, &format!("no exit within {WORKER_BACKSTOP:?}"))
                .await;
            panic!("isolated worker {label} did not exit within {WORKER_BACKSTOP:?}");
        };
        let status = status.unwrap();
        self.record_child(label, &status.to_string()).await;
        status.success()
    }
    async fn record_child(&self, label: &str, outcome: &str) {
        eprintln!(
            "child original {}",
            json!({"label":label,"outcome":outcome,
            "stdout":std::fs::read(self._files.path().join(format!("{label}.stdout"))).unwrap(),
            "stderr":std::fs::read(self._files.path().join(format!("{label}.stderr"))).unwrap(),
            "requests":*self.native.requests.lock().await,"metadata":self.metadata().await,
            "native":*self.native.jobs.lock().await})
        );
        self.record_artifacts(label).await;
    }
    async fn record_artifacts(&self, label: &str) {
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let rows: Vec<Value> = client
            .get(format!(
                "{}/api/files?target_kind=job&target_id={}",
                self.input.content, self.input.packet
            ))
            .header("x-boss-user", identity::header("agent-test"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        for row in rows {
            let id = row["id"].as_str().unwrap();
            let bytes = client
                .get(format!("{}/api/files/{id}", self.input.content))
                .header("x-boss-user", identity::header("agent-test"))
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap();
            eprintln!(
                "{label} complete artifact {id}: {}",
                String::from_utf8_lossy(&bytes)
            );
            if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                for field in ["stdout", "stderr"] {
                    if let Some(values) = value.get(field).and_then(Value::as_array) {
                        let bytes: Vec<u8> = values
                            .iter()
                            .map(|value| u8::try_from(value.as_u64().unwrap()).unwrap())
                            .collect();
                        eprintln!(
                            "{label} decoded {id} {field}: {}",
                            String::from_utf8_lossy(&bytes)
                        );
                    }
                }
            }
        }
    }
    async fn source_claim(&self, fault: &str) -> (String, String) {
        use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
        let date = chrono::NaiveDate::from_ymd_opt(2026, 10, 16).unwrap();
        let mut parent = Job::new(
            "backlog-item",
            Subject::new("custom", "fixture"),
            "Parent",
            "agent-test",
            Priority::Standard,
            date,
        );
        parent.status = if fault == "parent-closed" {
            JobStatus::Closed
        } else {
            JobStatus::Open
        };
        let mut run = Job::new(
            "agent-run",
            Subject::new("custom", "fixture"),
            "Source",
            "agent-test",
            Priority::Standard,
            date,
        );
        run.status = if fault == "run-closed" {
            JobStatus::Closed
        } else {
            JobStatus::Open
        };
        run.metadata =
            json!({"packet":parent.id,"step":"build","agent":"login-alias@example.invalid"});
        self.repo.create_job(&parent).await.unwrap();
        self.repo.create_job(&run).await.unwrap();
        let mut building = Step::new(run.id, "task", "Building", 0);
        building.spec_slug = Some("building".into());
        building.status = StepStatus::Active;
        building.assignee_id = Some("agent-test".into());
        self.repo.add_step(&building).await.unwrap();
        let mut step = Step::new(parent.id, "task", "Build", 0);
        step.spec_slug = Some("build".into());
        step.status = if fault == "step-moved" {
            StepStatus::Completed
        } else {
            StepStatus::Active
        };
        step.assignee_id = Some(
            if fault == "holder-moved" {
                "another-agent"
            } else {
                "agent-test"
            }
            .into(),
        );
        step.metadata = if fault == "no-backlink" {
            json!({})
        } else {
            json!({"agent_run":if fault=="backlink-moved" {Uuid::new_v4().to_string()}else{run.id.to_string()}})
        };
        self.repo.add_step(&step).await.unwrap();
        if fault == "wrong-claim-receipt" {
            let mut wrong = step.clone();
            wrong.id = boss_core::job::StepId::new();
            run.metadata["claim_receipt"] = serde_json::to_value(wrong).unwrap();
            self.repo.update_job(&run).await.unwrap();
        }
        (run.id.to_string(), parent.id.to_string())
    }
    /// Another agent-run on `parent`'s `step`, its building step held by
    /// `holder`, then the parent step's backlink moved to it — what `boss
    /// dispatch <item>` does to the step for each new run (backlog
    /// 9f510bcf). Returns the sibling's id.
    async fn relink_to_sibling(
        &self,
        parent: &str,
        step: &str,
        holder: &str,
        closed: bool,
    ) -> String {
        use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
        let mut sibling = Job::new(
            "agent-run",
            Subject::new("custom", "fixture"),
            "Sibling",
            "agent-test",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 16).unwrap(),
        );
        sibling.status = if closed {
            JobStatus::Closed
        } else {
            JobStatus::Open
        };
        sibling.metadata =
            json!({"packet":parent,"step":step,"agent":"login-alias@example.invalid"});
        self.repo.create_job(&sibling).await.unwrap();
        let mut building = Step::new(sibling.id, "task", "Building", 0);
        building.spec_slug = Some("building".into());
        building.status = StepStatus::Active;
        building.assignee_id = Some(holder.into());
        self.repo.add_step(&building).await.unwrap();
        let parent_id = JobId::from_uuid(Uuid::parse_str(parent).unwrap());
        let (mut build, version) = self
            .repo
            .list_steps_versioned(&parent_id)
            .await
            .unwrap()
            .remove(0);
        build.metadata["agent_run"] = json!(sibling.id.to_string());
        self.repo
            .update_step_if_unchanged_at(&build, version, chrono::Utc::now(), &[])
            .await
            .unwrap();
        sibling.id.to_string()
    }
    async fn metadata(&self) -> Value {
        self.repo
            .get_job(&boss_core::job::JobId::from_uuid(
                Uuid::parse_str(&self.input.packet).unwrap(),
            ))
            .await
            .unwrap()
            .unwrap()
            .metadata
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_real_launchers_accept_one_native_job_and_resume_its_exact_identity() {
    let fixture = Fixture::new().await;
    let a = fixture.spawn("one");
    let b = fixture.spawn("two");
    let (a, b) = tokio::join!(fixture.finish(a, "one"), fixture.finish(b, "two"));
    assert!(a || b, "at least one guarded launcher must finish");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert!(fixture.finish(fixture.spawn("resume"), "resume").await);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert!(
        model::read(&fixture.metadata().await)
            .unwrap()
            .unwrap()
            .consumed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prepared_full_request_cannot_attach_to_a_competing_auto_request() {
    let fixture = Fixture::new().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-15T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (full, full_bytes) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    let (auto, auto_bytes) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "--auto",
        &manifest,
    )
    .await
    .unwrap();
    create_on(&doors, &auto, &auto_bytes, now).await.unwrap();
    let result = create_on(&doors, &full, &full_bytes, now).await;
    eprintln!(
        "competing prepared requests {}",
        json!({"full":full,"auto":auto,"result":format!("{result:?}"),"metadata":fixture.metadata().await,"native":*fixture.native.jobs.lock().await})
    );
    fixture.record_artifacts("competing-modes").await;
    assert!(
        result.is_err(),
        "FULL cannot be satisfied by a different immutable AUTO request"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
}

/// WHY (backlog 59ce3050, review 421d6960 F2; the live failure is item
/// 870dbfe4). On 2026-10-18 gates launched with BOSS_ACTOR set to the login
/// alias wedged at `sending`: the attempt recorded the alias while the
/// server's receipt named the canonical agent, so `confirm` refused the
/// one send permit. The alias fix was proven for submissions only; this
/// drives the exact site — `create_on`, through `Claim::confirm`, to the
/// native create — as an alias caller behind the real login door.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_alias_caller_claims_confirms_and_sends_through_create_on() {
    let fixture = Fixture::aliased().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut doors = qualification_doors(&client, &fixture.input);
    doors.caller = Some(identity::Caller {
        id: FIXTURE_ALIAS.into(),
        source: identity::Source::Env,
    });
    let now = model::instant("2026-10-15T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (intent, bytes) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    let created = create_on(&doors, &intent, &bytes, now).await;
    fixture.record_artifacts("alias-create").await;
    let metadata = fixture.metadata().await;
    assert!(
        created.is_ok(),
        "an alias caller's own claim was refused: {created:?}; metadata {metadata}"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(
        metadata[model::ATTEMPT]["actor"],
        "agent-test",
        "the attempt names the canonical actor the receipt names, never the alias"
    );
    assert!(model::read(&metadata).unwrap().unwrap().consumed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_packet_census_reports_an_oversized_projection_before_upload() {
    let fixture = Fixture::new().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let cap = crate::attach::largest_file();
    fixture.native.jobs.lock().await.insert(
        "gate-wide".into(),
        json!({
            "metadata": {"name": "gate-wide", "namespace": "fixture", "uid": "wide",
                "labels": {"app": "gate-runner"}},
            "spec": {},
            "status": {"conditions": [{"message": "x".repeat(cap as usize)}]}
        }),
    );
    let error = native_census_on(&doors, "fixture", "app=gate-runner", &fixture.input.packet)
        .await
        .err()
        .expect("the required decision evidence cannot fit");
    let message = format!("{error:#}");
    assert!(
        message.contains(&format!(
            "projected native packet census exceeds the {cap}-byte artifact bound"
        )),
        "{message}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_packet_census_conserves_complete_json_before_any_send() {
    let fixture = Fixture::new().await;
    assert!(fixture.finish(fixture.spawn("census"), "census").await);
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let rows: Vec<Value> = client
        .get(format!(
            "{}/api/files?target_kind=job&target_id={}",
            fixture.input.content, fixture.input.packet
        ))
        .header("x-boss-user", identity::header("agent-test"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut originals = 0;
    for row in rows {
        let bytes = client
            .get(format!(
                "{}/api/files/{}",
                fixture.input.content,
                row["id"].as_str().unwrap()
            ))
            .header("x-boss-user", identity::header("agent-test"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let Ok(record) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if record["operation"] != "native-packet-census" {
            continue;
        }
        let bytes: Vec<u8> = serde_json::from_value(record["stdout"].clone()).unwrap();
        let list: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(list["kind"], "JobList");
        assert!(list["items"].is_array());
        assert!(record["stderr"].is_array());
        originals += 1;
    }
    assert!(
        originals > 0,
        "table-derived names cannot replace the only complete native census evidence"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_durable_submitter_cannot_bypass_its_declared_resident_owner() {
    let fixture = Fixture::new().await;
    let mut input = fixture.input.clone();
    input.operation = "submit".into();
    assert!(
        fixture
            .finish(
                fixture.spawn_input("resident-only-submit", &input),
                "resident-only-submit"
            )
            .await
    );
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let (mut submission, _) = submission::original_on(&doors, &fixture.input.packet)
        .await
        .unwrap();
    submission.intent.transition_generation =
        Some(reservation_generation(&fixture.metadata().await).unwrap());
    let bytes = request_bytes(&doors, &submission.intent).await.unwrap();
    let result = create_on(
        &doors,
        &submission.intent,
        &bytes,
        model::instant("2026-10-15T13:00:00Z").unwrap(),
    )
    .await;
    fixture.record_artifacts("resident-only-bypass").await;
    eprintln!("resident owner bypass result {result:?}");
    assert!(
        result.is_err(),
        "a direct native wrapper must not bypass the immutable supervisor owner"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resident_pass_launches_an_accepted_packet_after_its_submitter_has_left() {
    let fixture = Fixture::new().await;
    let (report, receipt, original) = run_less_resident_pass(&fixture, false).await;
    assert_eq!(report.launched, vec![fixture.input.packet.clone()]);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(
        original, receipt,
        "a cadence pass cannot reset accepted order or replace the original request"
    );
}

/// A RUN-LESS RESIDENT REQUEST LAUNCHES EVEN WHEN ANOTHER GATE-RUN WAS
/// RUN-LESS BEFORE IT (backlog 2cd4e484). Measured 2026-10-29: gate-runs
/// 2bdea746 and 8cc6abf5, submitted by `boss gate` with no
/// BOSS_AGENT_RUN, were accepted and never launched, while a request
/// accepted after them under a run did. A run-less request is a
/// supported path — an operator's hand gate has no run to name, and this
/// file's launch test above has none — so the cause was not the missing
/// run. It was the evidence the send retains first: with no run there
/// are no reads, so its bytes named nothing but the operation and were
/// identical for every run-less request. The content store keeps one
/// row per digest and answers an identical upload for ANOTHER target
/// 409, so after the first such request (3d4c562f, 2026-10-21, which
/// still holds the 71-byte blob) every later one failed its retain on
/// every pass and was retained unlaunched — eight of them, every one
/// withdrawn by hand. The same class as the exact-branch read, which
/// names its packet for the same reason (74778aad).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_less_resident_launches_after_another_run_less_request_retained_its_evidence() {
    let fixture = Fixture::new().await;
    let (report, _, _) = run_less_resident_pass(&fixture, true).await;
    assert!(
        report.retained.is_empty(),
        "a run-less request was retained: {:?}",
        report.retained
    );
    assert_eq!(report.launched, vec![fixture.input.packet.clone()]);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
}

/// One resident pass over the fixture's packet, submitted with NO agent
/// run — a hand gate's shape. With `earlier_run_less`, another gate-run
/// first retains the send evidence a run-less request of its own would
/// have, the live state since 2026-10-21. Returns the pass's report, the
/// acceptance receipt, and the original acceptance read after the pass.
async fn run_less_resident_pass(
    fixture: &Fixture,
    earlier_run_less: bool,
) -> (supervisor::Report, Receipt, Receipt) {
    let checkout = fixture._files.path().join("conductor-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Fixture source",
    ]);
    // A real local git remote proves the same exact-head query as the
    // conductor, with no credentials, provider, or global environment.
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    api(
        &doors,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{}/metadata", fixture.input.packet),
        Some(json!({"sha":head})),
    )
    .await
    .unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        &head,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    let receipt = submission::submit_on(
        &doors,
        &intent,
        &json!({"branch":"fixture","sha":head,"worktree":"original-builder-checkout"}),
    )
    .await
    .unwrap();
    if earlier_run_less {
        let earlier = Uuid::new_v4().to_string();
        let bytes = serde_json::to_vec(&source_claim::evidence(
            "source-claim-before-native-send",
            &earlier,
            &[],
            None,
        ))
        .unwrap();
        retain(&doors, &earlier, &bytes).await.unwrap();
    }
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 1, now)
        .await
        .unwrap();
    fixture.record_artifacts("resident-pass").await;
    let (_, original) = submission::original_on(&resident, &fixture.input.packet)
        .await
        .unwrap();
    (report, receipt, original)
}

/// Backlog 443023a4 (reviewer run 26423804 of car 05fde6de). The cadence
/// records each pass's observation on the train-reconcile firing, and
/// while a train waits the NEXT pass reads that firing for the train's
/// liveness. Kept whole, the read was the previous report, which held the
/// read before it: every pass carried every earlier one, and the live
/// firing reached 6,654,578 bytes at 07:34Z on 2026-10-19, past the
/// outcome door's 2 MiB, so each pass recorded `gate_queue` unknown (413).
/// A queued submission and a waiting train, three passes: the report
/// keeps the firing's identity and digest, so its size does not climb.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiting_trains_liveness_read_keeps_the_report_bounded_across_passes() {
    let fixture = Fixture::new().await;
    let checkout = fixture._files.path().join("waiting-train-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Fixture",
    ]);
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    let packet = fixture.input.packet.clone();
    renew_on(&doors, &packet, now).await.unwrap();
    api(
        &doors,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{packet}/metadata"),
        Some(json!({"sha":head})),
    )
    .await
    .unwrap();
    let (intent, _) = prepare_on(
        &doors,
        &packet,
        "fixture",
        &head,
        "full",
        &fixture_manifest(&packet, ""),
    )
    .await
    .unwrap();
    submission::submit_on(
        &doors,
        &intent,
        &json!({"branch":"fixture","sha":head,"worktree":"fixture-original-checkout"}),
    )
    .await
    .unwrap();
    // A train waiting for a bay: its bound wait stated, no gate of its own.
    let mut train = boss_core::job::Job::new(
        "pr-train",
        boss_core::job::Subject::new("custom", "fixture"),
        "Fixture train",
        "agent-test",
        boss_core::job::Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 10, 16).unwrap(),
    );
    train.status = boss_core::job::JobStatus::Open;
    train.metadata = json!({ crate::train_gate::KEY_BOUND_WAIT: "every bay is occupied" });
    fixture.repo.create_job(&train).await.unwrap();
    *fixture.native.last_firing.lock().await = Some(json!({
        "firing_id":"cadence:train-reconcile:2026-10-16T12:59Z",
        "fired_at":"2026-10-16T12:59:00Z","rc":0}));
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let mut sizes = Vec::new();
    let mut reads = Vec::new();
    for pass in 0..3 {
        let at = now + chrono::Duration::minutes(2 * pass);
        let observation = supervisor::observation_on(&resident, &checkout, "fixture", 1, at).await;
        assert_eq!(observation["state"], "completed", "{observation}");
        assert_eq!(
            observation["report"]["launched"],
            json!([]),
            "the waiting train holds the one bay, so the submission stays queued"
        );
        let liveness = observation["report"]["reads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|read| read["operation"] == "train-priority-liveness")
            .cloned()
            .expect("a waiting train's liveness is read");
        let previous = fixture.native.last_firing.lock().await.clone().unwrap();
        reads.push((liveness, previous));
        sizes.push(serde_json::to_vec(&observation).unwrap().len());
        // The cadence records this pass's observation on its own firing,
        // which is the firing the next pass reads.
        *fixture.native.last_firing.lock().await = Some(json!({
            "firing_id":format!("cadence:train-reconcile:pass-{pass}"),
            "fired_at":at,"rc":0,"observations":{"gate_queue":observation}}));
    }
    // A digest's own length varies by a few digits; a copied firing adds
    // the whole previous report.
    assert!(
        sizes.iter().all(|size| *size <= sizes[0] + 64),
        "the pass report grew with each firing it read: {sizes:?}"
    );
    // What the decision read, stated; the rest named by its digest.
    for (liveness, previous) in reads {
        for key in ["firing_id", "fired_at", "rc"] {
            assert_eq!(liveness[key], previous[key], "{key} of {liveness}");
        }
        assert_eq!(
            liveness["bytes"],
            json!(serde_json::to_vec(&previous).unwrap().len())
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resident_pass_conserves_pages_and_uses_original_acceptance_order() {
    let fixture = Fixture::new().await;
    let checkout = fixture._files.path().join("ordered-resident-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Fixture",
    ]);
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let original = fixture
        .repo
        .get_job(&boss_core::job::JobId::from_uuid(
            Uuid::parse_str(&fixture.input.packet).unwrap(),
        ))
        .await
        .unwrap()
        .unwrap();
    let mut packets = vec![fixture.input.packet.clone()];
    // More than one API page, including ordinary unsubmitted gates, must
    // not hide either accepted packet or turn a partial census into capacity.
    for index in 0..51 {
        let mut row = original.clone();
        row.id = boss_core::job::JobId::from_uuid(Uuid::new_v4());
        row.metadata =
            json!({"branch":"fixture","sha":head,"worktree":"fixture-original-checkout"});
        fixture.repo.create_job(&row).await.unwrap();
        if index == 50 {
            packets.push(row.id.to_string());
        }
    }
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    let mut receipts = Vec::new();
    for (index, packet) in packets.iter().enumerate() {
        renew_on(&doors, packet, now).await.unwrap();
        api(
            &doors,
            reqwest::Method::PATCH,
            &format!("/api/jobs/{packet}/metadata"),
            Some(json!({"sha":head})),
        )
        .await
        .unwrap();
        let (intent, _) = prepare_on(
            &doors,
            packet,
            "fixture",
            &head,
            "full",
            &fixture_manifest(packet, ""),
        )
        .await
        .unwrap();
        let receipt = submission::submit_on(
            &doors,
            &intent,
            &json!({"branch":"fixture","sha":head,"worktree":"fixture-original-checkout"}),
        )
        .await
        .unwrap();
        receipts.push(receipt);
        // Deliberately reverse the mutable client queue stamps.
        api(&doors, reqwest::Method::PATCH, &format!("/api/jobs/{packet}/metadata"),
            Some(json!({"gate_queued_at":if index == 0 {"2099-01-01T00:00:00Z"} else {"2000-01-01T00:00:00Z"}}))).await.unwrap();
    }
    assert!(receipts[0].applied_at < receipts[1].applied_at);
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 1, now)
        .await
        .unwrap();
    fixture
        .record_artifacts("resident-original-order-pages")
        .await;
    assert_eq!(report.launched, vec![packets[0].clone()]);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    for (packet, receipt) in packets.iter().zip(receipts) {
        assert_eq!(
            submission::original_on(&resident, packet).await.unwrap().1,
            receipt
        );
    }
}

/// THE PASS KEEPS THE TIERED ORDER (backlog 64d960e7) THROUGH THE WAITER'S
/// RETIREMENT (7d9fdff2). Car 8d299f6a first retired the legacy waiter
/// against a base whose line was original acceptance alone; merged with
/// main, that resolution would have walked `accepted` in acceptance order
/// again and dropped the tiers. One bay, two residents: the later one is
/// an urgent gate-run, so it takes the bay, and the older first gate waits
/// with its place and why on the pass report — the reason its packet
/// carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resident_pass_puts_a_later_urgent_request_before_an_older_first_gate() {
    the_later_request_takes_the_one_bay(false).await;
}

/// The same line when nothing on it is urgent but urgent work waits on
/// the later request (backlog 95c4b516): the pass reads the loan from the
/// jobs API's own door.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resident_pass_puts_what_urgent_work_waits_on_before_an_older_first_gate() {
    the_later_request_takes_the_one_bay(true).await;
}

async fn the_later_request_takes_the_one_bay(by_loan: bool) {
    let fixture = Fixture::new().await;
    let checkout = fixture._files.path().join("tiered-resident-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Fixture",
    ]);
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let original = fixture
        .repo
        .get_job(&boss_core::job::JobId::from_uuid(
            Uuid::parse_str(&fixture.input.packet).unwrap(),
        ))
        .await
        .unwrap()
        .unwrap();
    let mut urgent = original.clone();
    urgent.id = boss_core::job::JobId::from_uuid(Uuid::new_v4());
    urgent.metadata = json!({"branch":"fixture","sha":head,"worktree":"fixture-original-checkout"});
    if by_loan {
        let mut waits = original.clone();
        waits.id = boss_core::job::JobId::from_uuid(Uuid::new_v4());
        waits.kind = "backlog-item".into();
        waits.priority = boss_core::job::Priority::Urgent;
        waits.metadata = json!({"waiting_on": urgent.id.to_string()});
        fixture.repo.create_job(&waits).await.unwrap();
    } else {
        urgent.priority = boss_core::job::Priority::Urgent;
    }
    fixture.repo.create_job(&urgent).await.unwrap();
    let packets = [fixture.input.packet.clone(), urgent.id.to_string()];
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    let mut receipts = Vec::new();
    for packet in &packets {
        renew_on(&doors, packet, now).await.unwrap();
        api(
            &doors,
            reqwest::Method::PATCH,
            &format!("/api/jobs/{packet}/metadata"),
            Some(json!({"sha":head})),
        )
        .await
        .unwrap();
        let (intent, _) = prepare_on(
            &doors,
            packet,
            "fixture",
            &head,
            "full",
            &fixture_manifest(packet, ""),
        )
        .await
        .unwrap();
        receipts.push(
            submission::submit_on(
                &doors,
                &intent,
                &json!({"branch":"fixture","sha":head,"worktree":"fixture-original-checkout"}),
            )
            .await
            .unwrap(),
        );
    }
    // The premise: acceptance alone would launch the first gate, and
    // neither request has waited past the age bound (which would put both
    // in the front tier, by acceptance).
    assert!(receipts[0].applied_at < receipts[1].applied_at);
    let bound = boss_jobs::delivery::DEFAULT_CAR_GATE_AGE_BOUND_MINS as i64;
    assert!(
        !crate::gate::past_the_bound(receipts[0].applied_at, now, bound),
        "the fixture's first gate must be inside the bound"
    );
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 1, now)
        .await
        .unwrap();
    fixture.record_artifacts("resident-tiered-order").await;
    assert_eq!(
        report.launched,
        vec![packets[1].clone()],
        "the urgent request takes the one bay: {report:?}"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    let waiting: Vec<_> = report
        .waiting
        .iter()
        .map(|w| {
            (
                w["packet"].clone(),
                w["position"].clone(),
                w["reason"].clone(),
            )
        })
        .collect();
    assert_eq!(
        waiting,
        vec![(
            json!(packets[0]),
            json!(1),
            json!("position 1: next for a free gate; a first gate, by age")
        )],
        "the older first gate waits, with its place and why: {report:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_pod_counter_without_terminal_job_condition_still_owns_a_bay() {
    let fixture = Fixture::new().await;
    let checkout = fixture._files.path().join("conductor-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Fixture source",
    ]);
    // A real local git remote proves the same exact-head query as the
    // conductor, with no credentials, provider, or global environment.
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    api(
        &doors,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{}/metadata", fixture.input.packet),
        Some(json!({"sha":head})),
    )
    .await
    .unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        &head,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    let receipt = submission::submit_on(
        &doors,
        &intent,
        &json!({"branch":"fixture","sha":head,"worktree":"original-builder-checkout"}),
    )
    .await
    .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    fixture.native.jobs.lock().await.insert(
        "still-retrying".into(),
        json!({"apiVersion":"batch/v1","kind":"Job",
        "metadata":{"name":"still-retrying","namespace":"fixture","uid":"other-native-uid",
            "labels":{"app":"gate-runner","boss.dev/packet":Uuid::new_v4().to_string()}},
        "spec":{},"status":{"failed":1}}),
    );
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 1, now)
        .await
        .unwrap();
    fixture.record_artifacts("resident-pass").await;
    assert!(
        report.launched.is_empty(),
        "a failed pod counter is not a terminal Job verdict: {report:?}"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    let (_, original) = submission::original_on(&resident, &fixture.input.packet)
        .await
        .unwrap();
    assert_eq!(
        original, receipt,
        "a cadence pass cannot reset accepted order or replace the original request"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_native_request_executes_its_full_mode_and_head_after_branch_advance() {
    let fixture = Fixture::new().await;
    let origin = fixture._files.path().join("execution-origin");
    std::fs::create_dir_all(origin.join("infra")).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&origin)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    let write_gate = |marker: &str| {
        let path = origin.join("infra/gate.sh");
        boss_testing::write_exec(
            &path,
            &format!(
                r#"#!/usr/bin/env bash
printf '{{"head":"%s","marker":"{marker}","args":"%s"}}\n' "$(git rev-parse HEAD)" "$*" >"$BOSS_GATE_RECEIPT"
"#
            ),
        );
    };
    write_gate("accepted");
    git(&["add", "infra/gate.sh"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-m",
        "Accepted tree",
    ]);
    // The runner's one fetch carries the trunk with the gated commit
    // (backlog a531f508), so the forge this stands in for has a main.
    git(&["branch", "main"]);
    let head = git(&["rev-parse", "HEAD"]);
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    api(
        &doors,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{}/metadata", fixture.input.packet),
        Some(json!({"sha":head})),
    )
    .await
    .unwrap();
    let template = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../infra/gate-runner/gate-runner.yaml"),
    )
    .unwrap()
    .replace("namespace: boss-dev", "namespace: fixture");
    // The request says FULL even if a caller accidentally supplied the
    // conductor's old AUTO rendering: the frozen execution contract wins.
    let rendered = render_job(&template, "fixture", &fixture.input.packet, "--auto").unwrap();
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        &head,
        "",
        &rendered,
    )
    .await
    .unwrap();
    submission::submit_on(
        &doors,
        &intent,
        &json!({"branch":"fixture","sha":head,"worktree":"original-checkout"}),
    )
    .await
    .unwrap();
    *fixture.native.execution.lock().await = Some(Execution {
        origin: origin.clone(),
        root: fixture._files.path().join("executions"),
    });
    fixture.native.behavior.store(4, Ordering::SeqCst);
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let mut child = fixture.spawn_input("execution-bound", &input);
    fixture.started(&mut child, "execution-bound").await;
    tokio::time::timeout(WORKER_BACKSTOP, fixture.native.reached.notified())
        .await
        .unwrap();
    write_gate("moved");
    git(&["add", "infra/gate.sh"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-m",
        "Moved branch after native acceptance",
    ]);
    let moved = git(&["rev-parse", "HEAD"]);
    assert_ne!(moved, head);
    fixture.native.release.notify_waiters();
    assert!(fixture.finish(child, "execution-bound").await);
    let records = fixture.native.executions.lock().await.clone();
    eprintln!(
        "complete native current-run.sh executions {}",
        json!(records)
    );
    assert_eq!(records.len(), 1);
    let bytes: Vec<u8> = serde_json::from_value(records[0]["receipt"].clone()).unwrap();
    let receipt: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(records[0]["status"], 0);
    assert_eq!(
        receipt,
        json!({"head":head,"marker":"accepted","args":""}),
        "the actual current runner must execute the accepted tree in FULL mode after the branch moves"
    );
    assert_eq!(
        intent.mode, "full",
        "the immutable request names its execution mode explicitly"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_submission_preserves_one_source_despite_audited_compatibility_drift() {
    let fixture = Fixture::new().await;
    let mut input = fixture.input.clone();
    input.operation = "submit".into();
    assert!(
        fixture
            .finish(fixture.spawn_input("seal-source", &input), "seal-source")
            .await
    );
    let before = fixture.metadata().await;
    for patch in [
        json!({"agent_run":Uuid::new_v4()}),
        json!({"hold":"different hold"}),
        json!({"park_summary":"different receipt"}),
        json!({"park_partial_item":Uuid::new_v4()}),
    ] {
        let response = reqwest::Client::new()
            .patch(format!("{}/api/jobs/{}/metadata", input.jobs, input.packet))
            .header("x-boss-user", identity::header("agent-test"))
            .json(&patch)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.text().await.unwrap();
        eprintln!("post-acceptance source mutation {patch}: {status} {body}");
        assert_eq!(status, reqwest::StatusCode::NO_CONTENT);
        assert_eq!(
            fixture.metadata().await[model::SUBMISSION],
            before[model::SUBMISSION]
        );
    }
    input.operation = "supervise".into();
    assert!(
        !fixture
            .finish(
                fixture.spawn_input("changed-index", &input),
                "changed-index"
            )
            .await
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn durable_submission_survives_its_observer_without_a_native_send() {
    let fixture = Fixture::new().await;
    let mut input = fixture.input.clone();
    input.operation = "submit".into();
    assert!(
        fixture
            .finish(fixture.spawn_input("submit-only", &input), "submit-only")
            .await
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    let submitted = fixture.metadata().await;
    assert_eq!(submitted["gate_submission"]["intent"]["mode"], "full");
    assert!(submitted.get(attempt::KEY).is_none());
    input.operation = "supervise".into();
    assert!(
        fixture
            .finish(
                fixture.spawn_input("resident-rejoin", &input),
                "resident-rejoin"
            )
            .await
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.metadata().await["gate_submission"],
        submitted["gate_submission"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_submission_observer_can_only_read_while_resident_launches_later() {
    use std::os::unix::process::ExitStatusExt;
    let fixture = Fixture::new().await;
    fixture.native.submission_barrier.store(1, Ordering::SeqCst);
    let mut input = fixture.input.clone();
    input.operation = "submit".into();
    let mut child = fixture.spawn_input("lost-submission-reply", &input);
    let pid = child.id().unwrap();
    fixture.started(&mut child, "lost-submission-reply").await;
    tokio::time::timeout(WORKER_BACKSTOP, fixture.native.reached.notified())
        .await
        .unwrap();
    let accepted = fixture.metadata().await;
    assert!(accepted.get("gate_submission").is_some());
    assert!(accepted.get(attempt::KEY).is_none());
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    assert!(
        tokio::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .status()
            .await
            .unwrap()
            .success()
    );
    let exit = child.wait().await.unwrap();
    assert_eq!(exit.signal(), Some(9));
    fixture
        .record_child(
            "lost-submission-reply",
            &format!("{exit}; signal={:?}", exit.signal()),
        )
        .await;
    fixture.native.release.notify_one();
    tokio::time::timeout(WORKER_BACKSTOP, fixture.native.finished.notified())
        .await
        .unwrap();
    let before = fixture.native.jobs_requests.lock().await.len();
    input.operation = "observe".into();
    assert!(
        fixture
            .finish(
                fixture.spawn_input("reader-rejoin", &input),
                "reader-rejoin"
            )
            .await
    );
    assert!(
        fixture.native.jobs_requests.lock().await[before..]
            .iter()
            .all(|request| request.starts_with("GET "))
    );
    assert_eq!(fixture.metadata().await, accepted);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    input.operation = "supervise".into();
    assert!(
        fixture
            .finish(
                fixture.spawn_input("later-resident", &input),
                "later-resident"
            )
            .await
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.metadata().await["gate_submission"],
        accepted["gate_submission"]
    );
}

/// The finished gate Jobs a live namespace keeps for a day after each
/// verdict: measured 2026-10-19 in boss-dev, 126 of them, whose raw
/// `app=gate-runner` census was 5,376,991 bytes (~42 KB a Job, nearly
/// all of it the pod template).
async fn retained_finished_gate_jobs(native: &Native, count: usize) {
    let mut jobs = native.jobs.lock().await;
    for index in 0..count {
        let name = format!("gate-finished-{index:04}");
        jobs.insert(
            name.clone(),
            json!({
            "apiVersion":"batch/v1","kind":"Job",
            "metadata":{"name":name,"namespace":"fixture","uid":Uuid::new_v4(),
                "resourceVersion":"1","creationTimestamp":"2026-10-15T11:00:00Z",
                "labels":{"app":"gate-runner","boss.dev/packet":Uuid::new_v4()}},
            "spec":{"template":{"spec":{"containers":[{"name":"gate",
                "image":"fixture.invalid/gate:1","args":["x".repeat(40_000)]}]}}},
            "status":{"succeeded":1,"conditions":[{"type":"Complete","status":"True"}]}}),
        );
    }
}

/// THE ITEM'S CHECK, END TO END, UNDER THE BUNDLED POLICY, IN A
/// NAMESPACE SHAPED LIKE THE LIVE ONE (backlog e1943ef0, finish line
/// 2026-10-18 amended 03:51Z). A bare `boss gate <branch> --wait` — no
/// `--submit`, the command every builder runs — must leave a place the
/// PACKET owns: kill its waiter while the gate is queued, let the
/// resident supervisor launch it against a server that admits the Job
/// the way the live one does (empty GATE_MODE dropped, the 0e7a03d7
/// failure), record the verdict, and a NEW process running `boss gate
/// <packet> --wait` reads that verdict by reading alone.
///
/// RED on 569668040 for the reason the live reproduction found
/// (gate-run dec70bf9, 2026-10-19 05:42Z): with the day's finished gate
/// Jobs in the namespace, the pass's capacity census retained the whole
/// raw list, over the file store's 2,097,152-byte upload bound, and every
/// pass ended UNKNOWN before admission. And the pass report, which the
/// conductor posts to the cadence outcome door (axum's 2 MiB default),
/// carried every read whole: 6.3 MB, refused 413, live.
///
/// AND RED on bb75debe7 under the bundle's own row (policy fault 0, no
/// owner forced): v9 says `legacy`, so the bare wait files no submission
/// and its place lives only in the process this test kills. That is the
/// proof that the bundle's row, not a flag or a fixture override, makes a
/// bare wait packet-owned (review fcfaae49, finding 3).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_killed_bare_waiter_keeps_its_place_and_a_new_reader_gets_the_verdict() {
    use std::os::unix::process::ExitStatusExt;
    let fixture = Fixture::configured(None, true).await;
    fixture.native.defaults.store(1, Ordering::SeqCst);
    fixture.native.policy_fault.store(0, Ordering::SeqCst);
    retained_finished_gate_jobs(&fixture.native, 130).await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut input = fixture.ordinary_input("ordinary-wait");
    let doors = qualification_doors(&client, &input);
    let mut waiter = fixture.spawn_input("bare-wait", &input);
    let pid = waiter.id().unwrap();
    fixture.started(&mut waiter, "bare-wait").await;
    // The waiter's own submission, read off the system of record, never
    // inferred from the process: bounded, then the process is killed.
    let mut packet = None;
    for _ in 0..150 {
        let rows = api(
            &doors,
            reqwest::Method::GET,
            "/api/jobs?kind=gate-run&status=open&full=true&limit=50",
            None,
        )
        .await
        .unwrap()
        .unwrap();
        packet = rows["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row.pointer("/metadata/gate_submission").is_some())
            .and_then(|row| row["id"].as_str())
            .map(str::to_owned);
        if packet.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(
        tokio::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .status()
            .await
            .unwrap()
            .success()
    );
    let exit = waiter.wait().await.unwrap();
    fixture
        .record_child("bare-wait", &format!("{exit}; signal={:?}", exit.signal()))
        .await;
    let packet = packet.expect(
        "a bare `boss gate --wait` under a resident policy commits a packet-owned submission",
    );
    assert_eq!(
        exit.signal(),
        Some(9),
        "the waiter was killed, not finished"
    );
    assert_eq!(
        fixture.native.accepted.load(Ordering::SeqCst),
        0,
        "the killed waiter launched nothing: the place is the packet's"
    );
    let id = boss_core::job::JobId::from_uuid(Uuid::parse_str(&packet).unwrap());
    let submitted = fixture.repo.get_job(&id).await.unwrap().unwrap();
    assert_eq!(
        submitted.metadata["gate_submission"]["source"]["gate_queue_selection"], "resident-default",
        "the policy, not a flag, made it packet-owned"
    );
    assert_eq!(
        submitted.metadata["gate_submission"]["intent"]["mode"],
        "full"
    );

    // The conductor's next pass, the waiter long gone.
    let mut resident_input = input.clone();
    resident_input.operation = "supervise".into();
    let resident = qualification_doors(&client, &resident_input);
    let checkout = PathBuf::from(input.checkout.clone().unwrap());
    let report = supervisor::pass_on(
        &resident,
        &checkout,
        "fixture",
        1,
        model::instant("2026-10-15T13:05:00Z").unwrap(),
    )
    .await
    .unwrap();
    let observed = serde_json::to_vec(&report).unwrap().len();
    assert_eq!(report.launched, vec![packet.clone()], "{report:?}");
    // The report rides the cadence outcome POST; keep it an order of
    // magnitude inside the 2 MiB that door accepts.
    assert!(
        observed < 200 * 1024,
        "the pass report is {observed} bytes: a read is recorded as its digest, not its reply"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    let launched = fixture.repo.get_job(&id).await.unwrap().unwrap();
    assert_eq!(
        launched.metadata[model::OBSERVATION]["request_sha256"],
        submitted.metadata["gate_submission"]["intent"]["sha256"],
        "the server-defaulted FULL Job binds to the one immutable request"
    );

    // The recorder's write: the verdict lands on the packet's own step,
    // through the judged door every service step writer uses.
    let (mut verdict, read) = fixture
        .repo
        .list_steps_versioned(&id)
        .await
        .unwrap()
        .into_iter()
        .find(|(step, _)| step.spec_slug.as_deref() == Some("record-verdict"))
        .expect("the filed gate-run carries its record-verdict step");
    verdict.metadata["verdict"] = json!("green");
    verdict.status = boss_core::job::StepStatus::Completed;
    fixture
        .repo
        .update_step_if_unchanged_at(&verdict, read, chrono::Utc::now(), &[])
        .await
        .unwrap();

    // A NEW process, holding nothing but the packet id.
    let before = fixture.native.jobs_requests.lock().await.len();
    input.operation = "reattach".into();
    input.packet = packet.clone();
    assert!(
        fixture
            .finish(fixture.spawn_input("reattach", &input), "reattach")
            .await,
        "the reattached reader exits 0 on a green verdict"
    );
    let printed = std::fs::read_to_string(fixture._files.path().join("reattach.stdout")).unwrap();
    assert!(
        printed.contains(&format!(
            "boss gate: green  (packet {}, fixture)",
            &packet[..8]
        )),
        "{printed}"
    );
    assert!(
        fixture.native.jobs_requests.lock().await[before..]
            .iter()
            .all(|request| request.starts_with("GET ")),
        "the reattached reader only reads: it cannot renew, adopt or relaunch"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uninterrupted_claim_retries_identical_command_before_any_send() {
    for fault in [1, 2] {
        let fixture = Fixture::new().await;
        fixture.native.claim_fault.store(fault, Ordering::SeqCst);
        assert!(
            fixture
                .finish(fixture.spawn("claim-reply"), "claim-reply")
                .await,
            "fault {fault}"
        );
        let commands = fixture.native.claim_commands.lock().await;
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0], commands[1]);
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unexpected_native_authority_is_never_consumed() {
    let fixture = Fixture::new().await;
    fixture.native.behavior.store(5, Ordering::SeqCst);
    assert!(
        !fixture
            .finish(fixture.spawn("injected-init"), "injected-init")
            .await
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert!(
        !model::read(&fixture.metadata().await)
            .unwrap()
            .unwrap()
            .consumed
    );
    assert!(fixture.metadata().await.get(model::OBSERVATION).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_request_bytes_never_claim_or_send() {
    let fixture = Fixture::new().await;
    let mut input = fixture.input.clone();
    input.tamper_bytes = true;
    assert!(
        !fixture
            .finish(
                fixture.spawn_input("changed-bytes", &input),
                "changed-bytes"
            )
            .await
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    assert!(fixture.metadata().await.get(attempt::KEY).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proved_os_spawn_refusal_allows_one_same_intent_retry() {
    let fixture = Fixture::new().await;
    let absent = fixture
        ._files
        .path()
        .join("absent-native-executable")
        .display()
        .to_string();
    assert!(
        !fixture
            .finish(fixture.spawn_program("no-child", absent), "no-child")
            .await
    );
    let before = fixture.metadata().await;
    assert_eq!(before[attempt::KEY]["state"], "not_started");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    assert!(
        !fixture
            .native
            .requests
            .lock()
            .await
            .iter()
            .any(|request| request.starts_with("POST /apis/batch/v1/namespaces/fixture/jobs"))
    );
    let old_id = before[attempt::KEY]["id"].clone();
    assert!(
        fixture
            .finish(fixture.spawn("after-no-child"), "after-no-child")
            .await
    );
    let after = fixture.metadata().await;
    assert_eq!(after[model::INTENT], before[model::INTENT]);
    assert_eq!(after[attempt::KEY]["previous"], old_id);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(
        after[model::KEY]["queued_at"],
        before[model::KEY]["queued_at"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_send_failure_without_native_observation_stays_unknown() {
    let fixture = Fixture::new().await;
    fixture.native.behavior.store(1, Ordering::SeqCst);
    assert!(!fixture.finish(fixture.spawn("failed"), "failed").await);
    let before = fixture.metadata().await;
    assert!(!model::read(&before).unwrap().unwrap().consumed);
    assert!(before.get(model::INTENT).is_some());
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    fixture.native.behavior.store(0, Ordering::SeqCst);
    assert!(!fixture.finish(fixture.spawn("retry"), "retry").await);
    let after = fixture.metadata().await;
    assert_eq!(before[model::INTENT], after[model::INTENT]);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_native_create_with_failed_reply_is_confirmed_by_exact_read() {
    let fixture = Fixture::new().await;
    fixture.native.behavior.store(2, Ordering::SeqCst);
    assert!(
        fixture
            .finish(fixture.spawn("ambiguous"), "ambiguous")
            .await
    );
    let metadata = fixture.metadata().await;
    assert!(model::read(&metadata).unwrap().unwrap().consumed);
    assert_eq!(metadata["launched_at"], "2026-10-15T13:00:01Z");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
}

/// WHY (backlog d777b20a). The gate capacity moved 3->4->3->4->3
/// between 2026-09-28 and 10-07, and green car gates went from a median
/// 6.0 to 34.6 minutes, but a gate-run carried neither the bound it was
/// admitted under nor the version that set it: the bay and its bound
/// went to the launcher's stderr only. A launched gate now records the
/// bay it took and the bound in force, beside `launched_at` — since item
/// 0a78f8f8 the `gates` station's bays and the row version that set them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launched_gate_records_the_bay_and_the_bound_it_was_admitted_under() {
    let fixture = Fixture::new().await;
    assert!(fixture.finish(fixture.spawn("one"), "one").await);
    let metadata = fixture.metadata().await;
    assert!(model::read(&metadata).unwrap().unwrap().consumed);
    let gates =
        boss_jobs::seed_loader::load_stations(boss_jobs::station_seed::platform_stations_path())
            .unwrap()
            .into_iter()
            .find(|row| row.name == boss_jobs::stations::GATES_STATION)
            .unwrap();
    let bays = gates.bays.unwrap();
    // Alone in the gates, so the bays occupied when it took its own are
    // its own claim (backlog 3d2bc001).
    let packet = &fixture.input.packet;
    assert_eq!(
        metadata["gate_bay"],
        json!({
            "bay": "gate-bay-0",
            // Bound at submission to the one declared host (design
            // f0a10a23 car 2, as amended 2026-12-10).
            "node": "w-1",
            "bound": bays,
            "station_bays": bays,
            "station": {"name": "gates", "version": gates.version},
            "occupied": 1,
            "occupants": [format!("gate-bay-0 for {}", &packet[..8])],
        }),
        "the gate-run names its bay and the bound in force: {metadata:#}"
    );
}

#[tokio::test]
async fn accepted_native_create_with_parent_deadline_is_confirmed_without_resending() {
    let fixture = Fixture::new().await;
    fixture.native.behavior.store(4, Ordering::SeqCst);
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-15T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (intent, bytes) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    let create = create_on(&doors, &intent, &bytes, now);
    tokio::pin!(create);
    tokio::time::pause();
    let backstop = std::time::Instant::now();
    while fixture.native.accepted.load(Ordering::SeqCst) != 1 {
        tokio::select! {
            result = &mut create => panic!("create ended before acceptance: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        assert!(
            backstop.elapsed() < WORKER_BACKSTOP,
            "native acceptance fixture did not answer"
        );
    }
    let accepted = fixture.native.jobs.lock().await.clone();
    // The real native subprocess has accepted the POST. Move the clock
    // that owns its unchanged 45-second parent deadline, not a separate
    // reexec runtime's clock. Keep yielding while real kill/reap and the
    // confirming HTTP read finish, so idle clock advancement cannot
    // turn OS scheduling into another deadline assertion.
    tokio::time::advance(std::time::Duration::from_secs(46)).await;
    let confirmed = loop {
        tokio::select! {
            result = &mut create => break result,
            _ = tokio::task::yield_now() => {}
        }
        assert!(
            backstop.elapsed() < WORKER_BACKSTOP,
            "native confirmation did not finish"
        );
    };
    tokio::time::resume();
    fixture.record_artifacts("parent-deadline").await;
    confirmed.unwrap();
    assert!(
        model::read(&fixture.metadata().await)
            .unwrap()
            .unwrap()
            .consumed
    );
    assert!(
        fixture
            .finish(
                fixture.spawn("after-parent-deadline"),
                "after-parent-deadline"
            )
            .await
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(*fixture.native.jobs.lock().await, accepted);
    let posts = fixture
        .native
        .requests
        .lock()
        .await
        .iter()
        .filter(|request| request.starts_with("POST /apis/batch/v1/namespaces/fixture/jobs"))
        .count();
    assert_eq!(
        posts, 1,
        "a timed-out possibly effective send cannot acquire a second native create"
    );
}

async fn killed_launcher(phase: u8, replacement: bool, disappear: bool) {
    use std::os::unix::process::ExitStatusExt;
    let fixture = Fixture::new().await;
    fixture.native.behavior.store(phase, Ordering::SeqCst);
    let mut child = fixture.spawn("killed");
    let pid = child.id().unwrap();
    fixture.started(&mut child, "killed").await;
    if tokio::time::timeout(WORKER_BACKSTOP, fixture.native.reached.notified())
        .await
        .is_err()
    {
        let _ = tokio::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .status()
            .await;
        let _ = fixture.finish(child, "killed").await;
        panic!("worker did not reach the controlled native acceptance barrier");
    }
    let before = fixture.metadata().await;
    assert!(
        before.get(model::INTENT).is_some(),
        "intent precedes the controlled acceptance point"
    );
    assert!(!model::read(&before).unwrap().unwrap().consumed);
    let accepted_before = fixture.native.jobs.lock().await.clone();
    assert_eq!(
        fixture.native.accepted.load(Ordering::SeqCst),
        usize::from(phase == 4)
    );
    assert_eq!(accepted_before.len(), usize::from(phase == 4));
    eprintln!(
        "acceptance barrier original {}",
        json!({"phase":phase,"pid":pid,"accepted":accepted_before,"metadata":before})
    );
    let marker = if replacement {
        let command =
            model::renew(&before, model::instant("2026-10-15T13:06:00Z").unwrap()).unwrap();
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::Automation("fixture-replacement".into()),
        );
        fixture
            .repo
            .conditional_job_metadata_at(
                &boss_core::job::JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap()),
                &command,
                None,
                &stamp,
            )
            .await
            .unwrap();
        fixture.metadata().await[model::KEY].clone()
    } else {
        before[model::KEY].clone()
    };
    assert!(
        tokio::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .status()
            .await
            .unwrap()
            .success()
    );
    let exit = child.wait().await.unwrap();
    assert_eq!(exit.signal(), Some(9));
    fixture
        .record_child("killed", &format!("{exit}; signal={:?}", exit.signal()))
        .await;
    fixture.native.release.notify_one();
    tokio::time::timeout(WORKER_BACKSTOP, fixture.native.finished.notified())
        .await
        .unwrap();
    let outcome = fixture.native.barrier_outcome.load(Ordering::SeqCst);
    assert!(
        matches!(outcome, 1 | 2),
        "barrier completion or cancellation is recorded"
    );
    eprintln!(
        "acceptance barrier terminal {}",
        json!({"phase":phase,"signal":exit.signal(),"outcome":if outcome==1 {"released"}else{"canceled"},"native":*fixture.native.jobs.lock().await,"metadata":fixture.metadata().await})
    );
    assert_eq!(
        fixture.native.accepted.load(Ordering::SeqCst),
        usize::from(phase == 4)
    );
    assert_eq!(
        fixture.metadata().await[model::KEY],
        marker,
        "death cannot spend either reservation"
    );
    assert!(
        model::stopped_reason(
            &fixture.metadata().await,
            Some(model::instant("2026-10-15T13:12:00Z").unwrap())
        )
        .is_some(),
        "a dead process leaves visible native reconciliation work"
    );
    fixture.native.behavior.store(0, Ordering::SeqCst);
    if disappear {
        fixture.native.jobs.lock().await.clear();
    }
    let success = fixture.finish(fixture.spawn("rejoin"), "rejoin").await;
    if phase == 3 || disappear {
        assert!(
            !success,
            "absence after an interrupted send is UNKNOWN, never proof of no effect"
        );
        assert_eq!(
            fixture.native.accepted.load(Ordering::SeqCst),
            usize::from(phase == 4)
        );
        assert!(fixture.native.jobs.lock().await.is_empty());
        assert_eq!(
            fixture.metadata().await[model::INTENT],
            before[model::INTENT]
        );
        assert!(
            !model::read(&fixture.metadata().await)
                .unwrap()
                .unwrap()
                .consumed
        );
        return;
    }
    assert!(
        success,
        "a fresh rejoin can reconcile the generation it explicitly observes"
    );
    assert_eq!(
        fixture.native.accepted.load(Ordering::SeqCst),
        1,
        "rejoin cannot create a second native identity"
    );
    let accepted_after = fixture.native.jobs.lock().await.clone();
    assert_eq!(accepted_after.len(), 1);
    if phase == 4 {
        assert_eq!(
            accepted_after, accepted_before,
            "rejoin keeps the complete accepted native identity"
        );
    }
    let after = fixture.metadata().await;
    assert_eq!(before[model::INTENT], after[model::INTENT]);
    if replacement {
        let mut consumed_marker = marker.clone();
        consumed_marker["consumed"] = json!(true);
        assert_eq!(
            after[model::KEY],
            consumed_marker,
            "a fresh transition consumes its observed generation without rewriting its identity"
        );
    } else {
        assert!(model::read(&after).unwrap().unwrap().consumed);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_before_native_acceptance_retains_intent_and_reservation() {
    killed_launcher(3, false, false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_after_native_acceptance_resumes_one_exact_job() {
    killed_launcher(4, false, false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_rejoin_after_process_death_observes_the_replacement_generation() {
    killed_launcher(4, true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_unrecorded_then_deleted_native_job_cannot_be_recreated() {
    killed_launcher(4, false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_live_transition_cannot_consume_a_replacement_after_native_acceptance() {
    let fixture = Fixture::new().await;
    fixture.native.behavior.store(4, Ordering::SeqCst);
    let mut child = fixture.spawn("old-live");
    fixture.started(&mut child, "old-live").await;
    tokio::time::timeout(WORKER_BACKSTOP, fixture.native.reached.notified())
        .await
        .unwrap();
    let before = fixture.metadata().await;
    let native = fixture.native.jobs.lock().await.clone();
    assert_eq!(native.len(), 1);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert!(!model::read(&before).unwrap().unwrap().consumed);
    let command = model::renew(&before, model::instant("2026-10-15T13:06:00Z").unwrap()).unwrap();
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::Automation("fixture-replacement".into()),
    );
    fixture
        .repo
        .conditional_job_metadata_at(
            &boss_core::job::JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap()),
            &command,
            None,
            &stamp,
        )
        .await
        .unwrap();
    let replacement = fixture.metadata().await[model::KEY].clone();
    assert_ne!(replacement, before[model::KEY]);
    eprintln!(
        "live stale transition original {}",
        json!({"before":before,"replacement":replacement,"native":native})
    );
    fixture.native.release.notify_one();
    assert!(
        !fixture.finish(child, "old-live").await,
        "the paused old transition must refuse the replacement"
    );
    let after = fixture.metadata().await;
    assert_eq!(after[model::KEY], replacement);
    assert_eq!(after[model::INTENT], before[model::INTENT]);
    assert_eq!(*fixture.native.jobs.lock().await, native);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.native.barrier_outcome.load(Ordering::SeqCst),
        1,
        "the old live response was explicitly released"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guarded_negative_claim_stops_an_already_prepared_native_request() {
    let fixture = Fixture::new().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T06:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (intent, bytes) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    let verdict = json!({"verdict":"withdrawn","withdrawn_because":"controlled stand-down"});
    settlement::claim_on(&doors, &fixture.input.packet, "fixture", &verdict, now)
        .await
        .unwrap();
    assert!(create_on(&doors, &intent, &bytes, now).await.is_err());
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    let md = fixture.metadata().await;
    assert_eq!(md["gate_orphan_claim"]["verdict_receipt"], verdict);
    assert_eq!(
        md["gate_orphan_claim"],
        md["_immutable_metadata"]["gate_orphan_claim"]
    );
    assert!(md.get(attempt::KEY).is_none());
    settlement::claim_on(&doors, &fixture.input.packet, "fixture", &verdict, now)
        .await
        .unwrap();
    assert_eq!(
        fixture.metadata().await["gate_orphan_claim"],
        md["gate_orphan_claim"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_possibly_effective_send_cannot_acquire_a_negative_claim() {
    let fixture = Fixture::new().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T06:00:00Z").unwrap();
    fixture.native.behavior.store(1, Ordering::SeqCst);
    let manifest = fixture_manifest(&fixture.input.packet, "");
    assert!(
        launch_legacy_on(
            &doors,
            &fixture.input.packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &manifest,
            now
        )
        .await
        .is_err()
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    let before = fixture.metadata().await;
    assert_eq!(before[attempt::KEY]["state"], "sending");
    assert!(
        settlement::claim_on(
            &doors,
            &fixture.input.packet,
            "fixture",
            &json!({"verdict":"lost"}),
            now
        )
        .await
        .is_err()
    );
    let after = fixture.metadata().await;
    assert!(after.get("gate_orphan_claim").is_none());
    assert_eq!(after[attempt::KEY], before[attempt::KEY]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_negative_no_child_decision_cannot_consume_a_later_conflicting_native_object() {
    let mut fixture = Fixture::new().await;
    fixture.input.create_program = Some(
        fixture
            ._files
            .path()
            .join("missing-create-program")
            .display()
            .to_string(),
    );
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T06:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (intent, bytes) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    assert!(create_on(&doors, &intent, &bytes, now).await.is_err());
    assert_eq!(
        fixture.metadata().await[attempt::KEY]["state"],
        "not_started"
    );
    settlement::claim_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        &json!({"verdict":"withdrawn","reason":"proved no child"}),
        now,
    )
    .await
    .unwrap();
    let mut conflicting: Value = serde_json::from_slice(&bytes).unwrap();
    conflicting["metadata"]["uid"] = json!("externally-created-conflicting-uid");
    conflicting["metadata"]["resourceVersion"] = json!("2");
    conflicting["metadata"]["creationTimestamp"] = json!("2026-10-16T06:01:00Z");
    fixture
        .native
        .jobs
        .lock()
        .await
        .insert(intent.name.clone(), conflicting);
    assert!(
        existing_on(&doors, "fixture", &fixture.input.packet)
            .await
            .is_err(),
        "a later contradicting native object requires reconciliation, never consumption over the original negative decision"
    );
    assert!(fixture.metadata().await.get(model::OBSERVATION).is_none());
    assert_eq!(fixture.metadata().await[model::KEY]["consumed"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repinned_submission_does_not_borrow_its_previous_protocol_acceptance() {
    let fixture = Fixture::new().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T06:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    submission::submit_on(&doors, &intent, &json!({}))
        .await
        .unwrap();
    let id = boss_core::job::JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
    let original = fixture
        .repo
        .get_job(&id)
        .await
        .unwrap()
        .unwrap()
        .workflow_version;
    fixture
        .repo
        .change_job_after_next_read(&id, |row| row.workflow_version += 1);
    fixture.repo.get_job(&id).await.unwrap();
    assert_eq!(
        fixture
            .repo
            .get_job(&id)
            .await
            .unwrap()
            .unwrap()
            .workflow_version,
        original + 1,
        "fixture must actually change the pinned row; ordinary update preserves it"
    );
    assert!(
        submission::original_on(&doors, &fixture.input.packet)
            .await
            .is_err(),
        "the original receipt qualifies its admitted protocol, not a later repin"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn actual_conductor_cannot_demote_an_unknown_train_priority_read_to_no_trains() {
    let fixture = Fixture::configured(None, true).await;
    let input = fixture.ordinary_input("conductor");
    fixture.native.priority_fault.store(1, Ordering::SeqCst);
    let success = fixture
        .finish(
            fixture.spawn_input("conductor-priority-unknown", &input),
            "conductor-priority-unknown",
        )
        .await;
    assert!(
        !success && fixture.native.accepted.load(Ordering::SeqCst) == 0,
        "unknown train priority must refuse actual conductor native creation; success={success}, accepted={}",
        fixture.native.accepted.load(Ordering::SeqCst)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_cli_commits_resident_default_and_explicit_staged_submissions_without_sending() {
    // Fault 0 is the bundle's own row, resident since v10 (e1943ef0); 7
    // forces resident. A row naming legacy is refused since the waiter
    // was retired (7d9fdff2), pinned beside the rollout skew below.
    for (operation, owner, selection, expected) in [
        ("ordinary", 0, "resident-default", "resident"),
        ("ordinary", 7, "resident-default", "resident"),
        ("ordinary-submit", 7, "explicit-submit", "resident"),
    ] {
        let fixture = Fixture::configured(None, true).await;
        let input = fixture.ordinary_input(operation);
        fixture.native.policy_fault.store(owner, Ordering::SeqCst);
        assert!(
            fixture
                .finish(fixture.spawn_input(operation, &input), operation)
                .await
        );
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = qualification_doors(&client, &input);
        let rows = api(
            &doors,
            reqwest::Method::GET,
            "/api/jobs?kind=gate-run&status=open&full=true&limit=50",
            None,
        )
        .await
        .unwrap()
        .unwrap();
        let submitted: Vec<_> = rows["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row.pointer("/metadata/gate_submission").is_some())
            .collect();
        assert_eq!(
            submitted.len(),
            1,
            "actual ordinary handler must commit one original packet-owned request"
        );
        let packet = submitted[0]["id"].as_str().unwrap();
        let (submission, receipt) = submission::original_on(&doors, packet).await.unwrap();
        assert_eq!(submission.source["gate_queue_selection"], selection);
        assert_eq!(
            submission.source["gate_queue_policy"]["gate_queue_owner"], expected,
            "fault {owner}"
        );
        assert_eq!(receipt.job_id.to_string(), packet);
    }
}

/// Backlog 68c9d3b7, through the actual verb: a gate launched as a
/// measurement is one to the yard's own reader once it is green, the same
/// gate without the flag is a change waiting for its car, and a measurement
/// that also asks for a car is refused before any packet is filed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gate_declared_a_measurement_is_never_a_change_waiting_for_its_car() {
    let green = [json!({"verdict": "green"})];
    for (measured, stuck) in [(true, false), (false, true)] {
        let fixture = Fixture::configured(None, true).await;
        let mut input = fixture.ordinary_input("ordinary");
        input.measurement = measured.then(|| "Time the web phase".to_string());
        assert!(
            fixture
                .finish(fixture.spawn_input("measured", &input), "measured")
                .await
        );
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let rows = api(
            &qualification_doors(&client, &input),
            reqwest::Method::GET,
            "/api/jobs?kind=gate-run&status=open&full=true&limit=50",
            None,
        )
        .await
        .unwrap()
        .unwrap();
        let submitted: Vec<_> = rows["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row.pointer("/metadata/gate_submission").is_some())
            .collect();
        assert_eq!(submitted.len(), 1);
        let found =
            boss_jobs::stranded::unparked_green(&submitted[0]["metadata"], green.iter(), |_| false);
        assert_eq!(found.is_some(), stuck, "measured={measured}: {found:?}");
    }

    let fixture = Fixture::configured(None, true).await;
    let mut input = fixture.ordinary_input("park-first");
    input.measurement = Some("Time the web phase".into());
    let before = fixture.native.jobs_requests.lock().await.len();
    let ok = fixture
        .finish(fixture.spawn_input("both", &input), "both")
        .await;
    let said = std::fs::read_to_string(fixture._files.path().join("both.stderr")).unwrap();
    assert!(
        !ok && said.contains("--measurement-only with --park-*"),
        "{said}"
    );
    let heard = fixture.native.jobs_requests.lock().await[before..].to_vec();
    assert!(heard.is_empty(), "nothing reached the jobs API: {heard:?}");
}

/// Review c12eba33 F4, through the actual verb: a marker on the packet that
/// the launcher never wrote is not submitted as theirs, so an ordinary
/// green still waits for its car.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ordinary_gate_is_no_measurement_by_another_hands_marker() {
    let fixture = Fixture::configured(None, true).await;
    fixture.native.filing_refused.store(2, Ordering::SeqCst);
    let input = fixture.ordinary_input("ordinary");
    let ok = fixture
        .finish(fixture.spawn_input("marked", &input), "marked")
        .await;
    let said = std::fs::read_to_string(fixture._files.path().join("marked.stderr")).unwrap();
    assert!(ok, "{said}");
    let row = submitted_gate_runs(&input).await.remove(0);
    let source = &row["metadata"]["gate_submission"]["source"];
    assert!(source.get("measurement_only").is_none(), "{source}");
    let green = [json!({"verdict": "green"})];
    assert!(
        boss_jobs::stranded::unparked_green(&row["metadata"], green.iter(), |_| false).is_some()
    );
}

/// Review c12eba33 F3, through the actual verb: a change and a measurement
/// at one head never share a gate-run, whichever was asked for first, nor
/// do two measurements made for different reasons. The same measurement
/// asked for again is told how to follow the run it already has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_and_a_measurement_never_share_a_gate_run_through_the_verb() {
    let web = Some("Time the web phase");
    for (first, second, told) in [
        (web, None, "REFUSED - open gate-run"),
        (None, web, "REFUSED - open gate-run"),
        (web, Some("Another reason"), "REFUSED - open gate-run"),
        (web, web, "Reattach with boss gate"),
    ] {
        let fixture = Fixture::configured(None, true).await;
        let mut input = fixture.ordinary_input("ordinary");
        input.measurement = first.map(str::to_string);
        let first_ok = fixture
            .finish(fixture.spawn_input("first", &input), "first")
            .await;
        assert!(first_ok, "{first:?}");
        input.measurement = second.map(str::to_string);
        let ok = fixture
            .finish(fixture.spawn_input("second", &input), "second")
            .await;
        let said = std::fs::read_to_string(fixture._files.path().join("second.stderr")).unwrap();
        assert!(
            !ok && said.contains(told),
            "{first:?} then {second:?}: {said}"
        );
        assert_eq!(submitted_gate_runs(&input).await.len(), 1);
    }
}

/// Backlog 0ddc437f, through the actual verb: a working directory whose
/// origin is not the estate's forge is refused BEFORE any packet is filed
/// — the jobs API hears nothing and no native Job is posted. The control
/// is every other ordinary test here, whose estate names the checkout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_origin_that_is_not_the_estate_forge_is_refused_before_any_packet() {
    let fixture = Fixture::configured(None, true).await;
    let input = fixture.ordinary_input("ordinary");
    let checkout = PathBuf::from(input.checkout.clone().unwrap());
    let forge = "http://forge.example.test:3000";
    std::fs::write(
        checkout.join(crate::gate::ESTATE_FILE),
        format!("forge_url = \"{forge}\"\nforge_repository = \"team/fixture.git\"\n"),
    )
    .unwrap();
    let jobs_before = fixture.native.jobs_requests.lock().await.len();
    let native_before = native_posts(&fixture.native.requests.lock().await);
    let ok = fixture
        .finish(
            fixture.spawn_input("not-the-forge", &input),
            "not-the-forge",
        )
        .await;
    let said = std::fs::read_to_string(fixture._files.path().join("not-the-forge.stderr")).unwrap();
    assert!(!ok, "refused: {said}");
    assert!(said.contains("REFUSED"), "{said}");
    assert!(said.contains(forge), "names the forge: {said}");
    assert!(
        said.contains(&checkout.display().to_string()),
        "names the origin: {said}"
    );
    let heard = fixture.native.jobs_requests.lock().await[jobs_before..].to_vec();
    assert!(heard.is_empty(), "nothing reached the jobs API: {heard:?}");
    assert_eq!(
        native_posts(&fixture.native.requests.lock().await),
        native_before
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_cli_rollout_skew_is_visible_and_a_declared_legacy_owner_is_refused() {
    let fixture = Fixture::configured(Some(json!({})), true).await;
    let input = fixture.ordinary_input("ordinary");
    fixture.native.policy_fault.store(1, Ordering::SeqCst);
    let skew_ok = fixture
        .finish(
            fixture.spawn_input("ordinary-skew", &input),
            "ordinary-skew",
        )
        .await;
    let skew_diag =
        std::fs::read_to_string(fixture._files.path().join("ordinary-skew.stderr")).unwrap();
    let before = fixture.native.accepted.load(Ordering::SeqCst);
    // A complete row that DECLARES legacy, named rather than inherited
    // from the bundle (e1943ef0). Until 7d9fdff2 this launched the
    // process-held waiter; that path is retired, so the verb refuses
    // and says why, rather than filing anything under a policy that
    // names an owner no code is.
    fixture.native.policy_fault.store(8, Ordering::SeqCst);
    let legacy_ok = fixture
        .finish(
            fixture.spawn_input("ordinary-legacy", &input),
            "ordinary-legacy",
        )
        .await;
    let legacy_diag =
        std::fs::read_to_string(fixture._files.path().join("ordinary-legacy.stderr")).unwrap();
    assert!(
        !skew_ok
            && before == 0
            && skew_diag.contains("gate_queue_owner")
            && !legacy_ok
            && legacy_diag.contains("7d9fdff2")
            && fixture.native.accepted.load(Ordering::SeqCst) == 0,
        "actual ordinary handler must diagnose old API ownership as unknown, then refuse a declared legacy owner; skew_ok={skew_ok} before={before} legacy_ok={legacy_ok} diag={skew_diag} legacy={legacy_diag}"
    );
    assert!(
        fixture.metadata().await.get(model::SUBMISSION).is_none(),
        "a refused legacy row files no submission"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conductor_rollout_skew_is_visible_and_legacy_runs_only_after_complete_policy_read() {
    let fixture = Fixture::configured(Some(json!({})), true).await;
    let input = fixture.ordinary_input("conductor");
    fixture.native.policy_fault.store(1, Ordering::SeqCst);
    let skew_ok = fixture
        .finish(
            fixture.spawn_input("conductor-skew", &input),
            "conductor-skew",
        )
        .await;
    let skew_diag =
        std::fs::read_to_string(fixture._files.path().join("conductor-skew.stderr")).unwrap();
    let before = fixture.native.accepted.load(Ordering::SeqCst);
    // A complete row that DECLARES legacy, named rather than inherited
    // from the bundle (e1943ef0).
    fixture.native.policy_fault.store(8, Ordering::SeqCst);
    let legacy_ok = fixture
        .finish(
            fixture.spawn_input("conductor-legacy", &input),
            "conductor-legacy",
        )
        .await;
    assert!(
        !skew_ok
            && before == 0
            && skew_diag.contains("gate_queue_owner")
            && legacy_ok
            && fixture.native.accepted.load(Ordering::SeqCst) == 1,
        "actual conductor producer must diagnose old API ownership as unknown, then select declared legacy after the new full read; skew_ok={skew_ok} before={before} legacy_ok={legacy_ok} diag={skew_diag}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn actual_writers_refuse_unknown_policy_and_legacy_submit_without_native_send() {
    for operation in ["ordinary", "conductor"] {
        let fixture = Fixture::configured(Some(json!({})), true).await;
        let mut input = fixture.ordinary_input(operation);
        // 0 is the bundle's own row: resident since v10 (e1943ef0), so a
        // legacy-pinned packet refuses under it exactly as under 7.
        for fault in [0, 1, 2, 3, 4, 5, 6, 7] {
            fixture.native.policy_fault.store(fault, Ordering::SeqCst);
            let label = format!("{operation}-policy-{fault}");
            assert!(
                !fixture
                    .finish(fixture.spawn_input(&label, &input), &label)
                    .await,
                "{operation}: policy uncertainty/resident legacy mismatch cannot select legacy ({fault})"
            );
            assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
        }
        if operation == "ordinary" {
            fixture.native.policy_fault.store(8, Ordering::SeqCst);
            input.operation = "ordinary-submit".into();
            assert!(
                !fixture
                    .finish(
                        fixture.spawn_input("legacy-submit", &input),
                        "legacy-submit"
                    )
                    .await
            );
            assert_eq!(
                fixture.native.accepted.load(Ordering::SeqCst),
                0,
                "explicit submit never adopts an old protocol"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mixed_protocols_and_modern_markers_never_select_legacy_transport() {
    for schema in [
        json!({"immutable_fields":null}),
        json!({"guarded_fields":[model::ATTEMPT]}),
        json!({"immutable_fields":[model::INTENT]}),
        json!({"conditional_fields":[model::KEY]}),
        json!({"immutable_fields":["other","other"]}),
    ] {
        let fixture = Fixture::configured(Some(schema), false).await;
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = qualification_doors(&client, &fixture.input);
        let error = launch_legacy_on(
            &doors,
            &fixture.input.packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &fixture_manifest(&fixture.input.packet, ""),
            chrono::Utc::now(),
        )
        .await;
        assert!(error.is_err());
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    }
    for key in [
        model::KEY,
        model::INTENT,
        model::OBSERVATION,
        model::SUBMISSION,
        model::ATTEMPT,
        "gate_orphan_claim",
        "_immutable_metadata",
        "_guarded_metadata",
    ] {
        let fixture = Fixture::configured(Some(json!({})), false).await;
        let id = boss_core::job::JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
        let mut row = fixture.repo.get_job(&id).await.unwrap().unwrap();
        row.metadata[key] = Value::Null;
        if fixture.repo.update_job(&row).await.is_err() {
            assert_eq!(
                fixture.native.accepted.load(Ordering::SeqCst),
                0,
                "storage refused forged binding {key}"
            );
            continue;
        }
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = qualification_doors(&client, &fixture.input);
        assert!(
            launch_legacy_on(
                &doors,
                &fixture.input.packet,
                "fixture",
                FIXTURE_HEAD,
                "full",
                &fixture_manifest(&fixture.input.packet, ""),
                chrono::Utc::now()
            )
            .await
            .is_err(),
            "{key}"
        );
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0, "{key}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_or_mixed_protocol_cannot_authorize_legacy_negative_settlement() {
    for schema in [
        json!({"immutable_fields":null}),
        json!({"guarded_fields":[model::ATTEMPT]}),
        json!({"conditional_fields":[model::KEY]}),
    ] {
        let fixture = Fixture::configured(Some(schema), false).await;
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = qualification_doors(&client, &fixture.input);
        assert!(
            settlement::guard_on(
                &doors,
                &fixture.input.packet,
                "fixture",
                &json!({"verdict":"lost"}),
                chrono::Utc::now()
            )
            .await
            .is_err(),
            "an incomplete protocol cannot authorize a negative effect"
        );
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
        assert!(fixture.metadata().await.get("gate_orphan_claim").is_none());
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resident_pass_retries_only_verified_no_child_without_claiming_a_bay() {
    let fixture = Fixture::new().await;
    let checkout = fixture._files.path().join("conductor-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Fixture source",
    ]);
    // A real local git remote proves the same exact-head query as the
    // conductor, with no credentials, provider, or global environment.
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    api(
        &doors,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{}/metadata", fixture.input.packet),
        Some(json!({"sha":head})),
    )
    .await
    .unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        &head,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    let receipt = submission::submit_on(
        &doors,
        &intent,
        &json!({"branch":"fixture","sha":head,"worktree":"original-builder-checkout"}),
    )
    .await
    .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let mut resident = qualification_doors(&client, &input);
    resident.create_program = Some(fixture._files.path().join("no-native-create-child"));
    assert!(
        submission::launch_on(&resident, &fixture.input.packet, now)
            .await
            .is_err()
    );
    assert_eq!(
        fixture.metadata().await[attempt::KEY]["state"],
        "not_started"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    resident.create_program = None;
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 1, now)
        .await
        .unwrap();
    fixture.record_artifacts("resident-pass").await;
    assert_eq!(report.launched, vec![fixture.input.packet.clone()]);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    let (_, original) = submission::original_on(&resident, &fixture.input.packet)
        .await
        .unwrap();
    assert_eq!(
        original, receipt,
        "a cadence pass cannot reset accepted order or replace the original request"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resident_policy_snapshot_is_the_complete_original_resolved_policy() {
    let fixture = Fixture::new().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = chrono::Utc::now();
    let original = staging::policy_on(&doors).await.unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &fixture_manifest(&fixture.input.packet, ""),
    )
    .await
    .unwrap();
    let receipt = submission::submit_on(&doors, &intent, &json!({}))
        .await
        .unwrap();
    let source = &receipt.job.metadata[model::SUBMISSION]["source"];
    assert_eq!(
        source["gate_queue_policy"], original,
        "source must retain the whole original resolved row, including adjacent policy data"
    );
    assert_eq!(source["gate_queue_selection"], "explicit-submit");
    // A later active row with a different owner than the one accepted.
    let other = if original["gate_queue_owner"] == "resident" {
        8
    } else {
        7
    };
    fixture.native.policy_fault.store(other, Ordering::SeqCst);
    let (accepted, again) = submission::original_on(&doors, &fixture.input.packet)
        .await
        .unwrap();
    assert_eq!(
        accepted.source["gate_queue_policy"], original,
        "a later active owner cannot rewrite acceptance"
    );
    assert_eq!(again, receipt);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resident_policy_read_failure_never_uses_compiled_capacity_or_launches() {
    let fixture = Fixture::new().await;
    let checkout = fixture._files.path().join("conductor-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Fixture source",
    ]);
    // A real local git remote proves the same exact-head query as the
    // conductor, with no credentials, provider, or global environment.
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    api(
        &doors,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{}/metadata", fixture.input.packet),
        Some(json!({"sha":head})),
    )
    .await
    .unwrap();
    let manifest = fixture_manifest(&fixture.input.packet, "");
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        &head,
        "full",
        &manifest,
    )
    .await
    .unwrap();
    let receipt = submission::submit_on(
        &doors,
        &intent,
        &json!({"branch":"fixture","sha":head,"worktree":"original-builder-checkout"}),
    )
    .await
    .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    fixture.native.policy_fault.store(3, Ordering::SeqCst);
    let observation = supervisor::observation_on(&resident, &checkout, "fixture", 1, now).await;
    assert_eq!(
        observation["state"], "unknown",
        "unreadable actual policy must not become a compiled fallback admission: {observation}"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    let (_, original) = submission::original_on(&resident, &fixture.input.packet)
        .await
        .unwrap();
    assert_eq!(original, receipt);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declared_source_claim_is_revalidated_without_requiring_a_live_model() {
    for fault in [
        "run-closed",
        "parent-closed",
        "step-moved",
        "backlink-moved",
        "holder-moved",
        "wrong-claim-receipt",
        "",
    ] {
        let fixture = Fixture::new().await;
        let (run, parent) = fixture.source_claim(fault).await;
        // A parent item the size real urgent items reach: e1943ef0 itself
        // carried 62 metadata keys when its builder's durable submission
        // (dec70bf9) recorded it whole, making a 499 KB gate packet whose
        // guarded withdrawal event (995,839 bytes) the bus bound refused.
        let parent_id = boss_core::job::JobId::from_uuid(Uuid::parse_str(&parent).unwrap());
        let mut bulky = fixture.repo.get_job(&parent_id).await.unwrap().unwrap();
        bulky.metadata["history"] = json!("x".repeat(300_000));
        fixture.repo.update_job(&bulky).await.unwrap();
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = qualification_doors(&client, &fixture.input);
        let now = chrono::Utc::now();
        renew_on(&doors, &fixture.input.packet, now).await.unwrap();
        let (intent, _) = prepare_on(
            &doors,
            &fixture.input.packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &fixture_manifest(&fixture.input.packet, ""),
        )
        .await
        .unwrap();
        let result = submission::submit_on(&doors, &intent, &json!({"agent_run":run})).await;
        if fault.is_empty() {
            let receipt = result.unwrap();
            assert_eq!(
                receipt.job.metadata[model::SUBMISSION]["source"]["gate_source_claim"]["packet"],
                parent
            );
            assert_eq!(
                receipt.job.metadata[model::SUBMISSION]["source"]["gate_source_claim"]["run"],
                run
            );
            // Each read is recorded as what was read and the digest of
            // its exact reply, never the reply: the system of record keeps
            // the history, and a copy makes every later guarded write on
            // this packet carry the parent item twice over.
            let reads = receipt.job.metadata[model::SUBMISSION]["source"]["gate_source_reads"]
                .as_array()
                .unwrap()
                .clone();
            assert!(!reads.is_empty());
            for read in &reads {
                assert!(read.get("reply").is_none(), "{read}");
                assert_eq!(read["sha256"].as_str().unwrap().len(), 64, "{read}");
            }
            let packet_bytes = serde_json::to_vec(&receipt.job.metadata).unwrap().len();
            assert!(
                packet_bytes < 100 * 1024,
                "the submitted gate packet is {packet_bytes} bytes beside a 300 KB parent"
            );
        } else {
            assert!(
                result.is_err(),
                "{fault} cannot authorize immutable submission"
            );
        }
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn source_claim_change_after_acceptance_refuses_the_actual_guarded_sender() {
    use boss_core::job::{JobId, JobStatus, Step, StepStatus};
    for fault in [
        "run-closed",
        "parent-closed",
        "step-moved",
        "backlink-moved",
        "holder-moved",
        "source-retargeted",
    ] {
        let fixture = Fixture::new().await;
        let (run, parent) = fixture.source_claim("").await;
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = qualification_doors(&client, &fixture.input);
        let now = chrono::Utc::now();
        renew_on(&doors, &fixture.input.packet, now).await.unwrap();
        let (intent, _) = prepare_on(
            &doors,
            &fixture.input.packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &fixture_manifest(&fixture.input.packet, ""),
        )
        .await
        .unwrap();
        let receipt = submission::submit_on(&doors, &intent, &json!({"agent_run":run}))
            .await
            .unwrap();
        let run_id = JobId::from_uuid(Uuid::parse_str(&run).unwrap());
        let parent_id = JobId::from_uuid(Uuid::parse_str(&parent).unwrap());
        match fault {
            "run-closed" | "parent-closed" => {
                let id = if fault == "run-closed" {
                    run_id
                } else {
                    parent_id
                };
                let mut row = fixture.repo.get_job(&id).await.unwrap().unwrap();
                row.status = JobStatus::Closed;
                fixture.repo.update_job(&row).await.unwrap();
            }
            "source-retargeted" => {
                let mut step = Step::new(parent_id, "task", "Another build", 1);
                step.spec_slug = Some("another-build".into());
                step.status = StepStatus::Active;
                step.assignee_id = Some("agent-test".into());
                step.metadata = json!({"agent_run":run});
                fixture.repo.add_step(&step).await.unwrap();
                let mut row = fixture.repo.get_job(&run_id).await.unwrap().unwrap();
                row.metadata["step"] = json!("another-build");
                fixture.repo.update_job(&row).await.unwrap();
            }
            _ => {
                let (mut step, version) = fixture
                    .repo
                    .list_steps_versioned(&parent_id)
                    .await
                    .unwrap()
                    .remove(0);
                match fault {
                    "step-moved" => step.status = StepStatus::Completed,
                    "backlink-moved" => step.metadata["agent_run"] = json!(Uuid::new_v4()),
                    "holder-moved" => step.assignee_id = Some("another-agent".into()),
                    _ => unreachable!(),
                }
                fixture
                    .repo
                    .update_step_if_unchanged_at(&step, version, chrono::Utc::now(), &[])
                    .await
                    .unwrap();
            }
        }
        let mut input = fixture.input.clone();
        input.operation = "supervise".into();
        let resident = qualification_doors(&client, &input);
        assert!(
            submission::launch_on(&resident, &fixture.input.packet, now)
                .await
                .is_err(),
            "{fault} cannot borrow the former source permission at the actual actuator"
        );
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0, "{fault}");
        assert!(
            fixture.metadata().await.get(attempt::KEY).is_none(),
            "source refusal precedes the irreversible sending claim"
        );
        let (_, again) = submission::original_on(&resident, &fixture.input.packet)
            .await
            .unwrap();
        assert_eq!(again, receipt);
    }
}

/// Backlog 9f510bcf. On 2026-11-08 four gates sat 1.7-2.7 h behind a
/// free bay, each retained on every resident pass with "original parent
/// step no longer links this source run": their builder had carried
/// several cars from one item, and `boss dispatch <item>` moved the item's
/// step backlink to each newer run. A backlink naming ANOTHER run proves
/// this one died only when that run is not a sibling: an OPEN agent-run on
/// the same step, held by the same holder, leaves the claim standing, at
/// acceptance and at the actual sender. A closed run, another holder or
/// another step still refuses, in the words it always used.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_step_moved_on_to_a_sibling_run_of_the_same_holder_keeps_the_claim() {
    for (case, holder, step, closed, admits) in [
        ("sibling", "agent-test", "build", false, true),
        (
            "another holder's run",
            "another-agent",
            "build",
            false,
            false,
        ),
        ("a closed sibling", "agent-test", "build", true, false),
        (
            "a run on another step",
            "agent-test",
            "review",
            false,
            false,
        ),
    ] {
        for at_acceptance in [false, true] {
            let fixture = Fixture::new().await;
            let (run, parent) = fixture.source_claim("").await;
            let client = crate::machine_http::MachineClient::unstamped(
                reqwest::Client::builder().no_proxy(),
            )
            .unwrap();
            let doors = qualification_doors(&client, &fixture.input);
            let now = chrono::Utc::now();
            renew_on(&doors, &fixture.input.packet, now).await.unwrap();
            let (intent, _) = prepare_on(
                &doors,
                &fixture.input.packet,
                "fixture",
                FIXTURE_HEAD,
                "full",
                &fixture_manifest(&fixture.input.packet, ""),
            )
            .await
            .unwrap();
            if at_acceptance {
                fixture
                    .relink_to_sibling(&parent, step, holder, closed)
                    .await;
            }
            let submitted = submission::submit_on(&doors, &intent, &json!({"agent_run":run})).await;
            let result = match submitted {
                Err(error) => Err(error),
                Ok(_) => {
                    if !at_acceptance {
                        fixture
                            .relink_to_sibling(&parent, step, holder, closed)
                            .await;
                    }
                    let mut input = fixture.input.clone();
                    input.operation = "supervise".into();
                    let resident = qualification_doors(&client, &input);
                    submission::launch_on(&resident, &fixture.input.packet, now).await
                }
            };
            let accepted = fixture.native.accepted.load(Ordering::SeqCst);
            if admits {
                assert!(result.is_ok(), "{case} ({at_acceptance}): {result:?}");
                assert_eq!(accepted, 1, "{case} ({at_acceptance})");
            } else {
                let error = format!("{:#}", result.unwrap_err());
                assert!(
                    error.contains("original parent step no longer links this source run"),
                    "{case} ({at_acceptance}): {error}"
                );
                assert_eq!(accepted, 0, "{case} ({at_acceptance})");
            }
        }
    }
}

/// A second queued gate under one run would be stranded when the first
/// green ends that run. Admission must refuse it before accepting intent.
async fn two_gate_requests_from_one_run() -> (Fixture, String, Vec<LaunchIntent>) {
    use boss_core::job::{JobId, StepId};
    let fixture = Fixture::new().await;
    let (run, _) = fixture.source_claim("").await;
    let first_id = JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
    let mut other = fixture.repo.get_job(&first_id).await.unwrap().unwrap();
    other.id = JobId::new();
    other.metadata["branch"] = json!("fix/second-partial-car");
    fixture.repo.create_job(&other).await.unwrap();
    for mut step in fixture.repo.list_steps(&first_id).await.unwrap() {
        step.id = StepId::new();
        step.job_id = other.id;
        fixture.repo.add_step(&step).await.unwrap();
    }
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = chrono::Utc::now();
    let mut intents = Vec::new();
    for packet in [&fixture.input.packet, &other.id.to_string()] {
        renew_on(&doors, packet, now).await.unwrap();
        let (intent, _) = prepare_on(
            &doors,
            packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &fixture_manifest(packet, ""),
        )
        .await
        .unwrap();
        intents.push(intent);
    }
    (fixture, run, intents)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_source_run_cannot_admit_a_second_gate_request() {
    let (fixture, run, intents) = two_gate_requests_from_one_run().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let first = submission::submit_on(&doors, &intents[0], &json!({"agent_run":run}))
        .await
        .unwrap();
    let before = fixture.metadata().await["gate_submission"].clone();
    // Also models a queued request from before request-binding receipts:
    // the population read must refuse it before trying any binding write.
    api(
        &doors,
        Method::PATCH,
        &format!("/api/jobs/{run}/metadata"),
        Some(json!({source_claim::GATE_REQUEST:Value::Null})),
    )
    .await
    .unwrap();
    fixture.native.binding_commands.lock().await.clear();
    let error = submission::submit_on(&doors, &intents[1], &json!({"agent_run":run}))
        .await
        .expect_err("a run already owns its first queued gate");
    let why = format!("{error:#}");
    assert!(
        why.contains("already bound to gate") && why.contains(&fixture.input.packet),
        "{why}"
    );
    let second_id = boss_core::job::JobId::from_uuid(Uuid::parse_str(&intents[1].packet).unwrap());
    let second = fixture.repo.get_job(&second_id).await.unwrap().unwrap();
    assert!(second.metadata.get("gate_submission").is_none());
    assert_eq!(fixture.metadata().await["gate_submission"], before);
    let (_, attached) = submission::original_on(&doors, &fixture.input.packet)
        .await
        .unwrap();
    assert_eq!(
        attached.command, first.command,
        "reattaching reads the original acceptance"
    );
    assert!(fixture.native.binding_commands.lock().await.is_empty());
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_runs_can_each_admit_a_gate_for_the_same_parent() {
    let (fixture, run, intents) = two_gate_requests_from_one_run().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    submission::submit_on(&doors, &intents[0], &json!({"agent_run":run}))
        .await
        .unwrap();
    let row = read_on(&doors, &run).await.unwrap();
    let parent = row["metadata"]["packet"].as_str().unwrap();
    let next = fixture
        .relink_to_sibling(parent, "build", "agent-test", false)
        .await;
    submission::submit_on(&doors, &intents[1], &json!({"agent_run":next}))
        .await
        .unwrap();
    for intent in &intents {
        assert!(
            submission::original_on(&doors, &intent.packet)
                .await
                .is_ok()
        );
    }
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_partial_source_gate_list_cannot_admit_a_new_request() {
    let (fixture, run, intents) = two_gate_requests_from_one_run().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    fixture.native.binding_list_fault.store(1, Ordering::SeqCst);
    let error = submission::submit_on(&doors, &intents[0], &json!({"agent_run":run}))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("source gate request list is incomplete"),
        "{error:#}"
    );
    assert!(fixture.native.binding_commands.lock().await.is_empty());
    assert!(fixture.metadata().await.get("gate_submission").is_none());
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_gate_requests_under_one_run_have_one_winner() {
    let (fixture, run, intents) = two_gate_requests_from_one_run().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    *fixture.native.binding_barrier.lock().await = Some(Arc::new(tokio::sync::Barrier::new(2)));
    let source = json!({"agent_run":run});
    let (one, two) = tokio::join!(
        submission::submit_on(&doors, &intents[0], &source),
        submission::submit_on(&doors, &intents[1], &source),
    );
    assert_eq!(
        fixture.native.binding_commands.lock().await.len(),
        2,
        "both writes reached the barrier before either could commit"
    );
    assert_eq!(
        usize::from(one.is_ok()) + usize::from(two.is_ok()),
        1,
        "{one:?} {two:?}"
    );
    let (winner, loser) = if one.is_ok() { (0, 1) } else { (1, 0) };
    let error = if winner == 0 {
        two.unwrap_err()
    } else {
        one.unwrap_err()
    };
    assert!(
        format!("{error:#}").contains(&intents[winner].packet),
        "{error:#}"
    );
    let losing = read_on(&doors, &intents[loser].packet).await.unwrap();
    assert!(losing["metadata"].get("gate_submission").is_none());
    let (_, receipt) = submission::original_on(&doors, &intents[winner].packet)
        .await
        .unwrap();
    assert_eq!(receipt.job_id.to_string(), intents[winner].packet);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retained_gate_binding_survives_reply_loss_and_projection_erasure() {
    let (fixture, run, intents) = two_gate_requests_from_one_run().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let mut reads = Vec::new();
    let claim = source_claim::read_claim(&doors, &json!({"agent_run":run}), &mut reads)
        .await
        .unwrap()
        .unwrap();
    fixture.native.binding_reply_lost.store(1, Ordering::SeqCst);
    source_claim::bind_request(&doors, &claim, &intents[0].packet, "agent-test", &mut reads)
        .await
        .unwrap();
    let attempts = fixture.native.binding_commands.lock().await.clone();
    assert_eq!(attempts.len(), 2);
    assert_eq!(
        attempts[0], attempts[1],
        "lost reply retries the identical operation"
    );
    api(
        &doors,
        Method::PATCH,
        &format!("/api/jobs/{run}/metadata"),
        Some(json!({source_claim::GATE_REQUEST:Value::Null})),
    )
    .await
    .unwrap();
    source_claim::bind_request(&doors, &claim, &intents[0].packet, "agent-test", &mut reads)
        .await
        .unwrap();
    let error =
        source_claim::bind_request(&doors, &claim, &intents[1].packet, "agent-test", &mut reads)
            .await
            .unwrap_err();
    assert!(
        format!("{error:#}").contains(&intents[0].packet),
        "{error:#}"
    );
    let row = read_on(&doors, &run).await.unwrap();
    assert!(
        row["metadata"].get(source_claim::GATE_REQUEST).is_none(),
        "the retained receipt, not the mutable projection, owns the binding"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
}

/// THE HAND-OFF'S EXIT DOES NOT KILL THE GATE (backlog 87d1ae40 with
/// f6fefad6). `boss gate` ends a run's `building` as `handed` at the
/// accepted submission, freeing its robot slot, and the run waits on
/// `verdict`. The resident supervisor re-reads the source claim when a bay
/// frees and launches only under it; read as "no longer active", every
/// handed car would be withdrawn at launch — f6fefad6's correct gate
/// withdrawn after 2h20m, made universal. A handed `building` whose run
/// still waits on an open verdict is the claim standing; a recorded
/// verdict, a protocol with no verdict step, or a `building` ended any
/// other way refuses exactly as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_source_run_handed_to_its_gate_keeps_the_claim_while_its_verdict_is_open() {
    use boss_core::job::{JobId, Step, StepStatus};
    for (case, result, verdict, admits) in [
        (
            "handed, verdict open",
            "handed",
            Some(StepStatus::Ready),
            true,
        ),
        (
            "handed, verdict recorded",
            "handed",
            Some(StepStatus::Completed),
            false,
        ),
        ("handed, no verdict step", "handed", None, false),
        (
            "ended another way",
            "refused",
            Some(StepStatus::Ready),
            false,
        ),
    ] {
        let fixture = Fixture::new().await;
        let (run, _) = fixture.source_claim("").await;
        let run_id = JobId::from_uuid(Uuid::parse_str(&run).unwrap());
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = qualification_doors(&client, &fixture.input);
        let now = chrono::Utc::now();
        renew_on(&doors, &fixture.input.packet, now).await.unwrap();
        let (intent, _) = prepare_on(
            &doors,
            &fixture.input.packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &fixture_manifest(&fixture.input.packet, ""),
        )
        .await
        .unwrap();
        submission::submit_on(&doors, &intent, &json!({"agent_run":run}))
            .await
            .unwrap();
        // This fixture's `building` bills nothing (the in-memory store
        // owns acquisition tokens and no pool is declared), so the claim
        // records no robot claim id — never an invented one.
        assert!(
            fixture.metadata().await["gate_submission"]["source"]["gate_source_claim"]
                .get(crate::gate::BUILDING_CLAIM)
                .is_none(),
            "{case}: a building holding no robot claim records none"
        );
        // The hand-off: `building` ends, the run waits on its verdict.
        let (mut building, version) = fixture
            .repo
            .list_steps_versioned(&run_id)
            .await
            .unwrap()
            .remove(0);
        building.status = StepStatus::Completed;
        building.metadata["result"] = json!(result);
        fixture
            .repo
            .update_step_if_unchanged_at(&building, version, chrono::Utc::now(), &[])
            .await
            .unwrap();
        if let Some(status) = verdict {
            let mut step = Step::new(run_id, "task", "Awaiting the gate's verdict", 1);
            step.spec_slug = Some("verdict".into());
            step.status = status;
            fixture.repo.add_step(&step).await.unwrap();
        }
        let mut input = fixture.input.clone();
        input.operation = "supervise".into();
        let resident = qualification_doors(&client, &input);
        let launched = submission::launch_on(&resident, &fixture.input.packet, now).await;
        let accepted = fixture.native.accepted.load(Ordering::SeqCst);
        if admits {
            assert!(launched.is_ok(), "{case}: {launched:?}");
            assert_eq!(accepted, 1, "{case}");
        } else {
            assert!(launched.is_err(), "{case} must not launch");
            assert_eq!(accepted, 0, "{case}");
        }
    }
}

/// Backlog 9f510bcf: a request the resident pass keeps in line says why
/// on its own packet, not only inside the cadence firing that ran the
/// pass, and a second pass with the same reason does not write it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retained_request_carries_its_reason_on_its_own_packet() {
    let fixture = Fixture::new().await;
    let (run, parent) = fixture.source_claim("").await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &fixture_manifest(&fixture.input.packet, ""),
    )
    .await
    .unwrap();
    submission::submit_on(&doors, &intent, &json!({"agent_run":run}))
        .await
        .unwrap();
    fixture
        .relink_to_sibling(&parent, "build", "another-agent", false)
        .await;
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    // The source claim is judged before the forge is read.
    let checkout = fixture._files.path().join("never-read-clone");
    let first = supervisor::pass_on(&resident, &checkout, "fixture", 1, now)
        .await
        .unwrap();
    assert!(first.launched.is_empty(), "{first:?}");
    let carried = fixture.metadata().await[crate::gate::QUEUE_RETAINED].clone();
    assert!(
        carried["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("original parent step no longer links this source run"),
        "{carried}"
    );
    assert_eq!(carried["since"], json!(now), "{carried}");
    let later = now + chrono::Duration::minutes(5);
    let second = supervisor::pass_on(&resident, &checkout, "fixture", 1, later)
        .await
        .unwrap();
    assert!(second.annotated.is_empty(), "{second:?}");
    assert_eq!(
        fixture.metadata().await[crate::gate::QUEUE_RETAINED],
        carried,
        "an unchanged reason keeps when it was first seen"
    );
}

/// Today's behaviour, kept (backlog 9f510bcf): a parent step that links
/// no run at all refuses nothing on that account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_step_that_links_no_run_still_admits() {
    let fixture = Fixture::new().await;
    let (run, _) = fixture.source_claim("no-backlink").await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = chrono::Utc::now();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &fixture_manifest(&fixture.input.packet, ""),
    )
    .await
    .unwrap();
    submission::submit_on(&doors, &intent, &json!({"agent_run":run}))
        .await
        .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    submission::launch_on(&resident, &fixture.input.packet, now)
        .await
        .unwrap();
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn immutable_submission_cannot_borrow_another_workers_own_run() {
    let fixture = Fixture::new().await;
    let (run, _) = fixture.source_claim("").await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut doors = qualification_doors(&client, &fixture.input);
    let now = chrono::Utc::now();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &fixture_manifest(&fixture.input.packet, ""),
    )
    .await
    .unwrap();
    doors.caller = Some(identity::Caller {
        id: "different-worker".into(),
        source: identity::Source::Env,
    });
    assert!(
        submission::submit_on(&doors, &intent, &json!({"agent_run":run}))
            .await
            .is_err(),
        "a caller must not attribute its request to another worker's still-open claim"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    assert!(fixture.metadata().await.get(model::SUBMISSION).is_none());
}

/// One resident request accepted under an open source run, then one half
/// of its source claim finished: `"run"` closes the agent-run with the
/// outcome `died` (the hourly silence clock's terminal), `"parent"`
/// closes the item the run builds; `"cancelled"` cancels the source run.
/// `"launched"` removes its accepted native Job before closing the run.
/// Returns the fixture, the run's id and one supervisor pass's report.
async fn a_resident_whose_source_finished(half: &str) -> (Fixture, String, supervisor::Report) {
    a_resident_whose_source_finished_with_note_fault(half, false).await
}

async fn a_resident_whose_source_finished_with_note_fault(
    half: &str,
    refuse_note: bool,
) -> (Fixture, String, supervisor::Report) {
    use boss_core::job::{JobId, JobStatus, Step, StepStatus};
    let fixture = Fixture::new().await;
    let id = JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
    let mut verdict = Step::new(id, "gate-verdict", "Record the receipt", 1);
    verdict.spec_slug = Some("record-verdict".into());
    verdict.status = StepStatus::Ready;
    fixture.repo.add_step(&verdict).await.unwrap();
    let (run, parent) = fixture.source_claim("").await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    renew_on(&doors, &fixture.input.packet, now).await.unwrap();
    let (intent, _) = prepare_on(
        &doors,
        &fixture.input.packet,
        "fixture",
        FIXTURE_HEAD,
        "full",
        &fixture_manifest(&fixture.input.packet, ""),
    )
    .await
    .unwrap();
    submission::submit_on(&doors, &intent, &json!({"agent_run":run}))
        .await
        .unwrap();
    if half == "launched" {
        let mut input = fixture.input.clone();
        input.operation = "supervise".into();
        let resident = qualification_doors(&client, &input);
        submission::launch_on(&resident, &fixture.input.packet, now)
            .await
            .unwrap();
        assert!(model::native_observed(&fixture.metadata().await));
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
        fixture.native.jobs.lock().await.clear();
    }
    let finished = JobId::from_uuid(
        Uuid::parse_str(if matches!(half, "run" | "cancelled" | "launched") {
            &run
        } else {
            &parent
        })
        .unwrap(),
    );
    let mut row = fixture.repo.get_job(&finished).await.unwrap().unwrap();
    row.status = if half == "cancelled" {
        JobStatus::Cancelled
    } else {
        JobStatus::Closed
    };
    if matches!(half, "run" | "launched") {
        row.metadata["outcome"] = json!("died");
    }
    if refuse_note {
        // A later edit of the dead run must not redirect the note away
        // from the owner in its immutable accepted submission claim.
        row.metadata["packet"] = json!(Uuid::new_v4().to_string());
    }
    fixture.repo.update_job(&row).await.unwrap();
    if refuse_note {
        *fixture.native.owner_note_refused.lock().await =
            Some(format!("/api/jobs/{parent}/metadata"));
    }
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    // The forge is never read for either half: the source claim is
    // judged first, so no checkout stands behind this path.
    let checkout = fixture._files.path().join("never-read-clone");
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 1, now)
        .await
        .unwrap();
    fixture
        .record_artifacts(&format!("source-{half}-finished"))
        .await;
    (fixture, run, report)
}

/// Cancellation is a permanent source-run terminal too (66e595a2).
/// Dropping it from source_claim must fail this real resident pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resident_whose_source_run_is_cancelled_is_settled() {
    let (fixture, run, report) = a_resident_whose_source_finished("cancelled").await;
    assert!(report.launched.is_empty(), "{report:?}");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    assert_eq!(
        report.settled.len(),
        1,
        "cancelled run must settle, not remain queued: {report:?}"
    );
    assert_eq!(report.settled[0]["packet"], fixture.input.packet);
    let step = verdict_step(&fixture).await;
    assert_eq!(step["status"], "completed");
    assert_eq!(step["metadata"]["verdict"], "withdrawn");
    let receipt: Value =
        serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
    let because = receipt["withdrawn_because"].as_str().unwrap();
    for expected in [run.as_str(), "cancelled", "re-gate"] {
        assert!(
            because.contains(expected),
            "{expected} absent from {because}"
        );
    }
    assert_eq!(receipt["settled_by"], "resident-supervisor");
    assert_eq!(receipt["evidence"]["operation"], "original-source-run");
    assert_eq!(receipt["evidence"]["run"], run);
    assert_eq!(receipt["evidence"]["status"], "cancelled");
    assert_eq!(
        fixture.metadata().await["gate_orphan_claim"]["verdict_receipt"],
        receipt
    );
}

/// Backlog 599aed02. Seven resident places sat unlaunched for eleven
/// hours on 2026-10-21 while newer gates launched around them: each was
/// accepted under a builder's agent-run that the hourly clock then closed
/// as `died`, and the supervisor launches only under the EXACT OPEN run,
/// so every pass retained each one with "original source run is not the
/// exact open agent-run" — forever, since a closed packet never reopens
/// (backlog 36352452), and nothing settled it. A closed source run is as
/// permanent as a moved branch (5db91d0e), so the pass settles it ONCE on
/// `withdrawn`, naming the run, its status and its outcome, so the yard
/// and the owner read why and the head can be re-gated from a live run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resident_whose_source_run_closed_is_settled_naming_the_run() {
    let (fixture, run, report) = a_resident_whose_source_finished("run").await;
    let packet = fixture.input.packet.clone();
    assert!(report.launched.is_empty(), "{report:?}");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    assert_eq!(
        report
            .settled
            .iter()
            .map(|s| s["packet"].as_str().unwrap_or_default())
            .collect::<Vec<_>>(),
        vec![packet.as_str()],
        "settled once, by the pass that read the closed run: {report:?}"
    );
    let step = verdict_step(&fixture).await;
    assert_eq!(step["status"], "completed", "{step}");
    assert_eq!(step["metadata"]["verdict"], "withdrawn", "{step}");
    let receipt: Value =
        serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
    let because = receipt["withdrawn_because"].as_str().unwrap_or_default();
    for named in [run.as_str(), "closed", "died", "re-gate"] {
        assert!(because.contains(named), "{named} missing from {because}");
    }
    assert_eq!(receipt["settled_by"], "resident-supervisor", "{receipt}");
    assert_eq!(receipt["evidence"]["operation"], "original-source-run");
    assert_eq!(receipt["evidence"]["run"], run.as_str(), "{receipt}");
    assert_eq!(receipt["evidence"]["status"], "closed", "{receipt}");
    assert_eq!(
        receipt["evidence"]["read"]["sha256"].as_str().map(str::len),
        Some(64)
    );
    assert_eq!(
        fixture.metadata().await["gate_orphan_claim"]["verdict_receipt"],
        receipt
    );
    // The owner must read the same receipt, not discover the failure by
    // opening an unrelated gate-run (backlog 6024b8da).
    let source = fixture
        .repo
        .get_job(&boss_core::job::JobId::from_uuid(
            Uuid::parse_str(&run).unwrap(),
        ))
        .await
        .unwrap()
        .unwrap();
    let owner_id = boss_core::job::JobId::from_uuid(
        Uuid::parse_str(source.metadata["packet"].as_str().unwrap()).unwrap(),
    );
    let owner = fixture.repo.get_job(&owner_id).await.unwrap().unwrap();
    let note_key = format!("gate_settlement_{packet}");
    let note = owner
        .metadata
        .get(&note_key)
        .expect("owning item has a settlement note");
    assert_eq!(note["gate_run"], packet);
    assert_eq!(note["source_run"], run);
    assert_eq!(note["receipt"], receipt, "receipt copied, not retyped");
    assert_eq!(note["next_action"], "Re-gate the head from a live run.");
    // The next pass finds it settled and settles nothing again.
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let again = supervisor::pass_on(
        &resident,
        &fixture._files.path().join("never-read-clone"),
        "fixture",
        1,
        model::instant("2026-10-16T13:01:00Z").unwrap(),
    )
    .await
    .unwrap();
    assert!(again.settled.is_empty(), "{again:?}");
    assert!(again.launched.is_empty(), "{again:?}");
    assert_eq!(verdict_step(&fixture).await, step);
    assert_eq!(
        fixture
            .repo
            .get_job(&owner_id)
            .await
            .unwrap()
            .unwrap()
            .metadata,
        owner.metadata
    );
}

/// An owner-note refusal is not a completed settlement. Retry the same
/// guarded receipt before closing the request, without duplicating a note.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_note_refusal_retries_before_the_gate_is_settled() {
    let (fixture, run, report) =
        a_resident_whose_source_finished_with_note_fault("run", true).await;
    assert!(report.settled.is_empty(), "{report:?}");
    assert!(
        report
            .retained
            .iter()
            .any(|entry| entry.to_string().contains("OwnerNoteUnavailable")),
        "owner write refusal is retained, not silence: {report:?}"
    );
    assert_eq!(verdict_step(&fixture).await["status"], "ready");
    let receipt = fixture.metadata().await["gate_orphan_claim"]["verdict_receipt"].clone();
    let path = fixture
        .native
        .owner_note_refused
        .lock()
        .await
        .take()
        .unwrap();
    let parent = path
        .strip_prefix("/api/jobs/")
        .unwrap()
        .strip_suffix("/metadata")
        .unwrap();
    let parent_id = boss_core::job::JobId::from_uuid(Uuid::parse_str(parent).unwrap());
    let note_key = format!("gate_settlement_{}", fixture.input.packet);
    assert!(
        fixture
            .repo
            .get_job(&parent_id)
            .await
            .unwrap()
            .unwrap()
            .metadata
            .get(&note_key)
            .is_none()
    );
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let doors = qualification_doors(&client, &input);
    *fixture.native.owner_note_refused.lock().await = Some(path.clone());
    fixture
        .native
        .owner_note_reply_lost
        .store(1, Ordering::SeqCst);
    let lost = supervisor::pass_on(
        &doors,
        &fixture._files.path().join("never-read-clone"),
        "fixture",
        1,
        model::instant("2026-10-16T13:01:00Z").unwrap(),
    )
    .await
    .unwrap();
    assert!(lost.settled.is_empty(), "{lost:?}");
    assert!(
        lost.retained
            .iter()
            .any(|entry| entry.to_string().contains("OwnerNoteCommittedReplyLost")),
        "committed-but-unacknowledged owner write is retained: {lost:?}"
    );
    assert_eq!(verdict_step(&fixture).await["status"], "ready");
    let committed = fixture.repo.get_job(&parent_id).await.unwrap().unwrap();
    assert_eq!(committed.metadata[&note_key]["receipt"], receipt);
    fixture.native.owner_note_refused.lock().await.take();
    let retry = supervisor::pass_on(
        &doors,
        &fixture._files.path().join("never-read-clone"),
        "fixture",
        1,
        model::instant("2026-10-16T13:02:00Z").unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(retry.settled.len(), 1, "{retry:?}");
    let owner = fixture.repo.get_job(&parent_id).await.unwrap().unwrap();
    assert_eq!(
        owner.metadata[&note_key]["receipt"], receipt,
        "retry copies the guarded decision"
    );
    assert_eq!(owner.metadata[&note_key]["source_run"], run);
    assert_eq!(verdict_step(&fixture).await["status"], "completed");
    let again = supervisor::pass_on(
        &doors,
        &fixture._files.path().join("never-read-clone"),
        "fixture",
        1,
        model::instant("2026-10-16T13:03:00Z").unwrap(),
    )
    .await
    .unwrap();
    assert!(again.settled.is_empty(), "{again:?}");
    let writes = fixture
        .native
        .jobs_requests
        .lock()
        .await
        .iter()
        .filter(|request| *request == &format!("PATCH {path}"))
        .count();
    assert_eq!(
        writes, 2,
        "one refused note write, one committed with lost reply, no duplicate"
    );
}

/// A recorded native acceptance remains a past fact after its Job goes
/// away. Closing its source does not turn it into a never-launched request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launched_request_retained_after_source_close_names_its_recorded_launch() {
    let (fixture, run, report) = a_resident_whose_source_finished("launched").await;
    assert!(report.launched.is_empty(), "{report:?}");
    assert!(report.settled.is_empty(), "{report:?}");
    assert_eq!(
        fixture.native.accepted.load(Ordering::SeqCst),
        1,
        "no relaunch"
    );
    assert!(model::native_observed(&fixture.metadata().await));
    assert!(fixture.metadata().await.get("gate_orphan_claim").is_none());
    assert_eq!(
        verdict_step(&fixture).await["status"],
        "ready",
        "no withdrawal"
    );
    let reason = report
        .retained
        .iter()
        .find(|entry| entry["packet"] == fixture.input.packet)
        .and_then(|entry| entry["reason"].as_str())
        .expect("retained reason");
    assert!(
        reason.contains("native launch already recorded"),
        "{reason}"
    );
    assert!(reason.contains("withdrawal was not completed"), "{reason}");
    assert!(
        reason.contains(&run) && reason.contains("closed"),
        "source evidence: {reason}"
    );
    assert!(
        !reason.contains("never launches") && !reason.contains("can never launch"),
        "{reason}"
    );
}

/// The control, and the scope: only the source RUN's own terminal settles
/// here. A closed parent item with its run still open is retained with
/// its reason, as before, and nothing is withdrawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resident_whose_parent_closed_under_an_open_run_is_retained() {
    let (fixture, _, report) = a_resident_whose_source_finished("parent").await;
    assert!(report.launched.is_empty(), "{report:?}");
    assert!(report.settled.is_empty(), "{report:?}");
    assert!(
        report.retained.iter().any(|r| {
            r["packet"] == fixture.input.packet.as_str()
                && r["reason"]
                    .as_str()
                    .is_some_and(|s| s.contains("original source parent is no longer open"))
        }),
        "{report:?}"
    );
    assert_eq!(verdict_step(&fixture).await["status"], "ready");
    assert!(fixture.metadata().await.get("gate_orphan_claim").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn existing_native_object_cannot_borrow_missing_protected_intent_observation_or_attempt() {
    for field in [model::INTENT, model::OBSERVATION, attempt::KEY] {
        let fixture = Fixture::new().await;
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let builder = qualification_doors(&client, &fixture.input);
        let now = chrono::Utc::now();
        renew_on(&builder, &fixture.input.packet, now)
            .await
            .unwrap();
        let (intent, _) = prepare_on(
            &builder,
            &fixture.input.packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &fixture_manifest(&fixture.input.packet, ""),
        )
        .await
        .unwrap();
        submission::submit_on(&builder, &intent, &json!({}))
            .await
            .unwrap();
        let mut input = fixture.input.clone();
        input.operation = "supervise".into();
        let resident = qualification_doors(&client, &input);
        submission::launch_on(&resident, &fixture.input.packet, now)
            .await
            .unwrap();
        let id = boss_core::job::JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
        fixture.repo.change_job_after_next_read(&id, move |row| {
            if field == attempt::KEY {
                row.metadata.as_object_mut().unwrap().remove(field);
            } else {
                row.metadata["_immutable_metadata"]
                    .as_object_mut()
                    .unwrap()
                    .remove(field);
            }
        });
        fixture.repo.get_job(&id).await.unwrap();
        let current = fixture.repo.get_job(&id).await.unwrap().unwrap();
        assert!(
            if field == attempt::KEY {
                current.metadata.get(field).is_none()
            } else {
                current.metadata["_immutable_metadata"].get(field).is_none()
            },
            "fault must actually land"
        );
        assert!(
            existing_on(&resident, "fixture", &fixture.input.packet)
                .await
                .is_err(),
            "matching native bytes do not replace missing original protected {field}"
        );
        assert_eq!(
            fixture.native.accepted.load(Ordering::SeqCst),
            1,
            "no repair resends native work"
        );
    }
}

fn native_posts(requests: &[String]) -> usize {
    requests
        .iter()
        .filter(|request| request.starts_with("POST /apis/batch/v1/namespaces/fixture/jobs"))
        .count()
}

/// THE LIVE DEFECT, through the actual caller (971c9006). Train 48bbc0b3's
/// conductor created its gate Job, the API server added only its own
/// defaults, and the exact read after CREATE refused the admitted Job as
/// "does not match the complete recorded request" — so an effective launch
/// read UNKNOWN and the train filed a second gate on the same head. With
/// the server defaults applied, both a plain create and a create whose
/// acknowledgement is lost bind on ONE native POST.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_actual_conductor_binds_a_server_defaulted_gate_job_on_one_native_post() {
    for (behavior, label) in [(0, "defaulted-create"), (2, "defaulted-lost-reply")] {
        let fixture = Fixture::configured(None, true).await;
        let input = fixture.ordinary_input("conductor");
        fixture.native.defaults.store(1, Ordering::SeqCst);
        fixture.native.behavior.store(behavior, Ordering::SeqCst);
        let success = fixture
            .finish(fixture.spawn_input(label, &input), label)
            .await;
        let diag = std::fs::read_to_string(fixture._files.path().join(format!("{label}.stderr")))
            .unwrap_or_default();
        assert!(success, "{label}: a defaulted Job must bind: {diag}");
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1, "{label}");
        assert_eq!(
            native_posts(&fixture.native.requests.lock().await),
            1,
            "{label}: zero second native POST"
        );
    }
}

/// A train and its gate, filed while every bay is taken: the guarded
/// conductor launch leaves the gate's durable request in the resident
/// line and sends nothing.
struct QueuedTrainGate {
    fixture: Fixture,
    input: Input,
    checkout: PathBuf,
    train: boss_core::job::Job,
    ci: boss_core::job::Step,
    gate_id: boss_core::job::JobId,
}

async fn a_train_gate_queued_behind_a_full_bay() -> QueuedTrainGate {
    use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};

    let fixture = Fixture::configured(None, true).await;
    let input = fixture.ordinary_input("supervise");
    let checkout = PathBuf::from(input.checkout.clone().unwrap());
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let head = git(&["rev-parse", "HEAD"]);
    git(&["branch", "train/fixture", &head]);

    let mut train = Job::new(
        "pr-train",
        Subject::new("custom", "fixture"),
        "Fixture train",
        identity::CONDUCTOR,
        Priority::Standard,
        chrono::Utc::now().date_naive(),
    );
    train.status = JobStatus::Open;
    train.metadata = json!({"train_ref":format!("train/fixture@{head}")});
    fixture.repo.create_job(&train).await.unwrap();
    let mut ci = Step::new(train.id, "task", "CI verdict", 1);
    ci.spec_slug = Some("ci".into());
    ci.status = StepStatus::Ready;
    fixture.repo.add_step(&ci).await.unwrap();

    let gate_id = JobId::from_uuid(Uuid::parse_str(&input.packet).unwrap());
    let mut gate = fixture.repo.get_job(&gate_id).await.unwrap().unwrap();
    gate.metadata = crate::train_gate::packet_marks(&train.id.to_string(), "Fixture train");
    gate.metadata["branch"] = json!("train/fixture");
    gate.metadata["sha"] = json!(head);
    fixture.repo.update_job(&gate).await.unwrap();

    for name in ["gate-a", "gate-b", "gate-c"] {
        fixture.native.jobs.lock().await.insert(
            name.into(),
            stored_gate_job(name, &Uuid::new_v4().to_string()),
        );
    }
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &input);
    let launch = launch_legacy_on(
        &doors,
        &input.packet,
        "fixture",
        &head,
        "--auto",
        &fixture_manifest(&input.packet, ""),
        chrono::Utc::now(),
    )
    .await
    .expect("a full bay leaves the train gate in the queue");
    assert_eq!(launch, crate::gate::ControlledLaunch::Queued);
    let queued = fixture.metadata().await;
    let submission = model::submission(&queued).unwrap().unwrap();
    assert_eq!(submission.intent.packet, input.packet);
    assert!(queued.get(attempt::KEY).is_none());
    assert!(queued.get(model::INTENT).is_none());
    assert!(queued.get(crate::gate::LAUNCHED_AT).is_none());
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    QueuedTrainGate {
        fixture,
        input,
        checkout,
        train,
        ci,
        gate_id,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_bay_keeps_one_train_gate_until_the_resident_can_send_it() {
    let QueuedTrainGate {
        fixture,
        input,
        checkout,
        mut train,
        gate_id,
        ..
    } = a_train_gate_queued_behind_a_full_bay().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();

    // A fresh resident sees the original submission even without the
    // train-side binding. The full pass takes no attempt; the freed bay
    // launches exactly this gate, once across another pass.
    let resident = qualification_doors(&client, &input);
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 3, chrono::Utc::now())
        .await
        .unwrap();
    assert!(report.launched.is_empty(), "{report:?}");
    assert_eq!(report.waiting[0]["packet"], input.packet);
    assert_eq!(report.waiting[0]["position"], 1);
    fixture.native.jobs.lock().await.remove("gate-a");
    train.metadata[crate::train_gate::KEY_RUN] = json!("another-gate");
    fixture.repo.update_job(&train).await.unwrap();
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 3, chrono::Utc::now())
        .await
        .unwrap();
    assert!(report.launched.is_empty(), "{report:?}");
    assert!(
        report.retained.iter().any(|entry| {
            entry["packet"] == input.packet
                && entry["reason"]
                    .as_str()
                    .unwrap()
                    .contains("eligible CI step")
        }),
        "{report:?}"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    train.metadata[crate::train_gate::KEY_RUN] = json!(input.packet);
    fixture.repo.update_job(&train).await.unwrap();
    let mut gate = fixture.repo.get_job(&gate_id).await.unwrap().unwrap();
    let train_mark = gate.metadata["train"].clone();
    gate.metadata["train"] = json!("another-train");
    fixture.repo.update_job(&gate).await.unwrap();
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 3, chrono::Utc::now())
        .await
        .unwrap();
    assert!(
        report.retained.iter().any(|entry| {
            entry["packet"] == input.packet
                && entry["reason"]
                    .as_str()
                    .unwrap()
                    .contains("mismatched identity")
        }),
        "{report:?}"
    );
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    gate.metadata["train"] = train_mark;
    fixture.repo.update_job(&gate).await.unwrap();
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 3, chrono::Utc::now())
        .await
        .unwrap();
    assert_eq!(report.launched, vec![input.packet.clone()], "{report:?}");
    supervisor::pass_on(&resident, &checkout, "fixture", 3, chrono::Utc::now())
        .await
        .unwrap();
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert!(model::native_observed(&fixture.metadata().await));
}

/// Review 3e407a24 F1 of car 6dd75044 (backlog bb8354b1): a train is
/// judged or closed while its gate still waits for a bay whenever forge
/// CI reds first, an operator cancels it, or the stall rule ends it. No
/// later pass can make that gate owed again, so the pass that reads the
/// ended train withdraws the request with that read as its evidence. The
/// bays stay full throughout: the withdrawal does not wait for one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_train_gate_is_withdrawn_once_its_train_has_ended() {
    use boss_core::job::{JobStatus, Step, StepStatus};

    // (the train's status, its ci step's, what the withdrawal says)
    for (status, ci_status, says) in [
        (JobStatus::Closed, StepStatus::Ready, Some("is closed")),
        (
            JobStatus::Cancelled,
            StepStatus::Ready,
            Some("is cancelled"),
        ),
        (
            JobStatus::Open,
            StepStatus::Completed,
            Some("CI step is completed"),
        ),
        (
            JobStatus::Open,
            StepStatus::Skipped,
            Some("CI step is skipped"),
        ),
        // The control: an open train whose ci step is not ready yet can
        // still come to owe this gate, so its request keeps its place.
        (JobStatus::Open, StepStatus::Pending, None),
    ] {
        let QueuedTrainGate {
            fixture,
            input,
            checkout,
            mut train,
            mut ci,
            gate_id,
        } = a_train_gate_queued_behind_a_full_bay().await;
        let mut verdict = Step::new(gate_id, "gate-verdict", "Record the receipt", 1);
        verdict.spec_slug = Some("record-verdict".into());
        verdict.status = StepStatus::Ready;
        fixture.repo.add_step(&verdict).await.unwrap();
        let (_, read) = fixture
            .repo
            .get_step_versioned(&ci.id)
            .await
            .unwrap()
            .unwrap();
        ci.status = ci_status;
        fixture
            .repo
            .update_step_if_unchanged_at(&ci, read, chrono::Utc::now(), &[])
            .await
            .unwrap();
        train.status = status;
        fixture.repo.update_job(&train).await.unwrap();

        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let resident = qualification_doors(&client, &input);
        let pass = || supervisor::pass_on(&resident, &checkout, "fixture", 3, chrono::Utc::now());
        let report = pass().await.unwrap();
        assert!(report.launched.is_empty(), "{says:?}: {report:?}");
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
        let Some(says) = says else {
            assert!(report.settled.is_empty(), "{report:?}");
            assert!(
                report
                    .retained
                    .iter()
                    .any(|entry| entry["packet"] == input.packet),
                "{report:?}"
            );
            assert_eq!(verdict_step(&fixture).await["status"], "ready");
            continue;
        };
        assert_eq!(
            report.settled.len(),
            1,
            "{says}: settled, not retained: {report:?}"
        );
        assert_eq!(report.settled[0]["packet"], input.packet);
        let step = verdict_step(&fixture).await;
        assert_eq!(step["status"], "completed", "{says}: {step}");
        assert_eq!(step["metadata"]["verdict"], "withdrawn", "{says}: {step}");
        let receipt: Value =
            serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
        let because = receipt["withdrawn_because"].as_str().unwrap();
        assert!(because.contains(says), "{says}: {because}");
        let evidence = &receipt["evidence"];
        assert_eq!(evidence["operation"], "queued-train-read", "{receipt}");
        assert_eq!(evidence["train"], train.id.to_string(), "{receipt}");
        let again = pass().await.unwrap();
        assert!(again.settled.is_empty(), "{says}: {again:?}");
        assert!(
            !again
                .retained
                .iter()
                .any(|entry| entry["packet"] == input.packet),
            "{says}: {again:?}"
        );
    }
}

/// BACKLOG fc994023, design e8abd8b3. A lost car gate's relaunch was the
/// one car-class launch that neither queued nor held a place: with every
/// bay busy it was refused unfiled each pass, 65 to 177 times per loss on
/// 2026-10-17 and 18, and handed back after six hours. Through the sweep's
/// own path, with the bays FULL, it now files one gate-run, takes its
/// place and records RELAUNCHED with no refusal, and the resident launches
/// it when a bay frees.
///
/// The lost run carries its builder's `agent_run`, as 16 of the 18 live
/// relaunches did, and the relaunch carries it on so its green lands that
/// run. The source claim is the BUILDER's to make and was spent on the
/// lost gate, so the conductor can neither borrow it nor bind it a second
/// time: run open or already closed, the relaunch takes its place without
/// one. The exemption is the conductor's own: control below.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_gates_relaunch_takes_a_place_under_a_full_bound_and_the_resident_launches_it() {
    use boss_jobs::lost_gate as lg;
    for builder in ["", "run-closed"] {
        let label = |what: &str| format!("lost-relaunch-{what}-{builder}");
        let fixture = Fixture::configured(None, true).await;
        let (run, _) = fixture.source_claim(builder).await;
        let mut input = fixture.ordinary_input("conductor-relaunch");
        let checkout = PathBuf::from(input.checkout.clone().unwrap());
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(&checkout)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["checkout", "-b", "lost"]);
        std::fs::write(checkout.join("lost.rs"), "fn only_here() {}\n").unwrap();
        git(&["add", "lost.rs"]);
        git(&[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "Work main lacks",
        ]);
        let head = git(&["rev-parse", "HEAD"]);

        let original = fixture
            .repo
            .get_job(&boss_core::job::JobId::from_uuid(
                Uuid::parse_str(&fixture.input.packet).unwrap(),
            ))
            .await
            .unwrap()
            .unwrap();
        let now = chrono::Utc::now();
        let mut lost = original.clone();
        lost.id = boss_core::job::JobId::from_uuid(Uuid::new_v4());
        lost.status = boss_core::job::JobStatus::Closed;
        lost.opened_at = Some(now - chrono::Duration::minutes(30));
        lost.metadata = json!({"branch":"lost","sha":head,"agent_run":run,
            "park_summary":"the lost car","park_partial_item":"item-1"});
        fixture.repo.create_job(&lost).await.unwrap();
        let mut verdict = boss_core::job::Step::new(lost.id, "task", "Record the gate verdict", 1);
        verdict.spec_slug = Some("record-verdict".into());
        verdict.status = boss_core::job::StepStatus::Completed;
        verdict.completed_at = Some(now - chrono::Duration::minutes(10));
        verdict.metadata = json!({"verdict":"lost"});
        fixture.repo.add_step(&verdict).await.unwrap();
        let lost_id = lost.id.to_string();

        for name in ["gate-a", "gate-b", "gate-c"] {
            fixture.native.jobs.lock().await.insert(
                name.into(),
                stored_gate_job(name, &Uuid::new_v4().to_string()),
            );
        }
        input.packet = lost_id.clone();
        let swept = fixture
            .finish(
                fixture.spawn_input(&label("sweep"), &input),
                &label("sweep"),
            )
            .await;
        let diag = std::fs::read_to_string(
            fixture
                ._files
                .path()
                .join(format!("{}.stderr", label("sweep"))),
        )
        .unwrap_or_default();
        assert!(swept, "the sweep answers the lost run: {diag}");
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);

        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = qualification_doors(&client, &input);
        let mut row = read_on(&doors, &lost_id).await.unwrap();
        let stamp = row["metadata"][lg::STAMP].clone();
        assert_eq!(stamp["action"], lg::RELAUNCHED, "{stamp} {diag}");
        assert!(row["metadata"].get(lg::REFUSALS).is_none(), "{row}");
        let filed = stamp["run"].as_str().unwrap().to_owned();
        row = read_on(&doors, &filed).await.unwrap();
        let metadata = &row["metadata"];
        assert_eq!(metadata[lg::RELAUNCH_OF], lost_id.as_str());
        let submission = model::submission(metadata)
            .unwrap()
            .expect("a durable place in the gate line");
        assert_eq!(submission.submitted_by, identity::CONDUCTOR);
        assert_eq!(submission.intent.mode, "--auto");
        assert_eq!(submission.intent.head, head);
        assert_eq!(submission.source["agent_run"], run.as_str());
        assert_eq!(submission.source["park_summary"], "the lost car");
        assert_eq!(submission.source["gate_queue_selection"], "lost-relaunch");
        assert!(submission.source.get("gate_source_claim").is_none());
        assert!(model::waiting_for_native(metadata));

        // CONTROL: the exemption is the conductor's. The same source under
        // any other requester is judged on its claim and refused.
        let source = Value::Object(submission.source.clone());
        assert!(
            source_claim::verify(&doors, &source, identity::CONDUCTOR, &mut vec![])
                .await
                .is_ok()
        );
        assert!(
            source_claim::verify(&doors, &source, "agent-other", &mut vec![])
                .await
                .is_err()
        );
        let mut plain = source.clone();
        plain.as_object_mut().unwrap().remove(lg::RELAUNCH_OF);
        assert!(
            source_claim::verify(&doors, &plain, identity::CONDUCTOR, &mut vec![])
                .await
                .is_err(),
            "a conductor request that is no relaunch keeps the claim check"
        );

        // A bay frees: the resident launches it.
        fixture.native.jobs.lock().await.clear();
        let mut resident = input.clone();
        resident.operation = "supervise".into();
        resident.packet = filed.clone();
        let launched = fixture
            .finish(
                fixture.spawn_input(&label("resident"), &resident),
                &label("resident"),
            )
            .await;
        let diag = std::fs::read_to_string(
            fixture
                ._files
                .path()
                .join(format!("{}.stderr", label("resident"))),
        )
        .unwrap_or_default();
        assert!(launched, "{diag}");
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);

        // Lost again, from the line: the second loss is handed back naming
        // both runs, read through the queued run's own submission.
        let mut second = read_on(&doors, &filed).await.unwrap();
        second["status"] = json!("closed");
        second["steps"] = json!([{"spec_slug":"record-verdict","status":"completed",
            "completed_at":now.to_rfc3339(),"metadata":{"verdict":"lost"}}]);
        let answered = lg::answer(&lg::Facts {
            lost: &second,
            branch_head: Ok(Some(&head)),
            others: &[],
            landed: lg::Landed::No,
            car: lg::CarStanding::NoCar,
            now,
        });
        assert!(
            matches!(&answered, Some(lg::Answer::FileFailure { first, second, .. })
                if *first == lost_id && *second == filed),
            "{answered:?}"
        );
    }
}

/// ONE ORDER, NOW THAT THE DOCK'S RE-GATE IS A RESIDENT REQUEST. Design
/// 11a51786 (backlog 70588cf4): past its bound main's full gate takes the
/// next bay, ahead of queued car gates AND dock re-gates, behind a waiting
/// train. Its supervisor term was written when the dock waited outside
/// this line, so this holds the order over both: the train, then main,
/// then the line, with the dock's re-gate (09530543) in its tier there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_resident_keeps_a_train_then_overdue_main_then_the_line_with_the_dock_in_it() {
    use boss_jobs::full_gate_on_main as full;
    let fixture = Fixture::new().await;
    let checkout = fixture._files.path().join("overdue-main-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Fixture",
    ]);
    git(&["branch", "stale"]);
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    let hours = |n: i64| now - chrono::Duration::hours(n);
    let job_id = |id: &str| boss_core::job::JobId::from_uuid(Uuid::parse_str(id).unwrap());
    let original = fixture
        .repo
        .get_job(&job_id(&fixture.input.packet))
        .await
        .unwrap()
        .unwrap();
    let row = |kind: &str, status: boss_core::job::JobStatus, metadata: Value| {
        let mut job = original.clone();
        job.id = boss_core::job::JobId::from_uuid(Uuid::new_v4());
        job.kind = kind.into();
        job.status = status;
        job.metadata = metadata;
        job
    };
    use boss_core::job::JobStatus::{Closed, Open};
    let step = |job: &boss_core::job::Job, slug: &str, title: &str, order: i32| {
        let mut step = boss_core::job::Step::new(job.id, "task", title, order);
        step.spec_slug = Some(slug.into());
        step.status = boss_core::job::StepStatus::Completed;
        step
    };

    // The builder's first gate, and after it the dock's re-gate of a car
    // released at the dock.
    let regate = row(
        "gate-run",
        Open,
        json!({"branch":"stale","sha":head,"worktree":"fixture-original-checkout"}),
    );
    fixture.repo.create_job(&regate).await.unwrap();
    let car = row(
        "ship-a-change",
        Open,
        json!({"branch":"stale","summary":"the car"}),
    );
    fixture.repo.create_job(&car).await.unwrap();
    let gated = step(&car, "gate", "Gate", 1);
    fixture.repo.add_step(&gated).await.unwrap();
    let mut review = step(&car, "review", "Open for review", 2);
    review.status = boss_core::job::StepStatus::Ready;
    fixture.repo.add_step(&review).await.unwrap();
    let first_gate = fixture.input.packet.clone();
    let regate = regate.id.to_string();
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    for (packet, branch) in [(&first_gate, "fixture"), (&regate, "stale")] {
        renew_on(&doors, packet, now).await.unwrap();
        api(
            &doors,
            reqwest::Method::PATCH,
            &format!("/api/jobs/{packet}/metadata"),
            Some(json!({"sha":head})),
        )
        .await
        .unwrap();
        let (intent, _) = prepare_on(
            &doors,
            packet,
            "fixture",
            &head,
            "full",
            &fixture_manifest(packet, ""),
        )
        .await
        .unwrap();
        let mut source = json!({"branch":branch,"sha":head,"worktree":"fixture-original-checkout"});
        if packet == &regate {
            source["dock_regate"] = json!({"car":car.id.to_string(),"main":head});
            source["gate_queue_selection"] = json!("dock-regate");
        }
        submission::submit_on(&doors, &intent, &source)
            .await
            .unwrap();
    }

    // Main was last judged nine hours ago, and a train has landed since.
    let main = "a".repeat(40);
    let mut judged = row(
        "gate-run",
        Closed,
        json!({"branch": full::BRANCH, "sha": "b".repeat(40), full::MARK: true, "verdict": "green"}),
    );
    judged.opened_at = Some(hours(9));
    fixture.repo.create_job(&judged).await.unwrap();
    let mut verdict = step(&judged, "record-verdict", "Record the receipt", 1);
    verdict.metadata = json!({"verdict": "green"});
    fixture.repo.add_step(&verdict).await.unwrap();
    let landed = row("pr-train", Closed, json!({"outcome": "arrived"}));
    fixture.repo.create_job(&landed).await.unwrap();
    let mut merged = step(&landed, "merged", "Merged into main", 1);
    merged.completed_at = Some(hours(8));
    merged.metadata = json!({"merge_ref": &main[..12]});
    fixture.repo.add_step(&merged).await.unwrap();
    let converged = step(&landed, "converged", "Cluster converged", 2);
    fixture.repo.add_step(&converged).await.unwrap();

    // Two of the three bays run other gates, and a train waits for one.
    for name in ["gate-other-a", "gate-other-b"] {
        fixture.native.jobs.lock().await.insert(
            name.into(),
            stored_gate_job(name, &Uuid::new_v4().to_string()),
        );
    }
    let waiting_train = row(
        "pr-train",
        Open,
        json!({ crate::train_gate::KEY_BOUND_WAIT: "every bay is occupied" }),
    );
    fixture.repo.create_job(&waiting_train).await.unwrap();
    *fixture.native.last_firing.lock().await = Some(json!({
        "firing_id":"cadence:train-reconcile:2026-10-16T12:59Z",
        "fired_at":"2026-10-16T12:59:00Z","rc":0}));
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let pass = || supervisor::pass_on(&resident, &checkout, "fixture", 3, now);
    let line = |report: &supervisor::Report| -> Vec<(String, u64)> {
        report
            .waiting
            .iter()
            .map(|w| {
                let place = w["position"].as_u64().unwrap();
                (w["packet"].as_str().unwrap().to_owned(), place)
            })
            .collect()
    };
    // What main's own launch decides on these same records: the dock's
    // request counts among the queued car gates and main passes both.
    let main_launch = |trains: usize, live: usize| {
        let (doors, main) = (&doors, &main);
        async move {
            let read = |path: String| async move {
                crate::train::rows(api(doors, reqwest::Method::GET, &path, None).await.unwrap())
                    .unwrap()
            };
            let runs = read(crate::gate::main_gate_history_path()).await;
            let landed = read(crate::gate::arrived_train_history_path()).await;
            let open =
                read("/api/jobs?kind=gate-run&status=open&full=true&limit=50".to_string()).await;
            let overdue = full::overdue(&runs, &landed, now);
            full::launch(&full::LaunchFacts {
                main_sha: main,
                runs: &runs,
                newer: &Default::default(),
                in_transit: None,
                overdue: overdue.as_ref(),
                bays: full::Bays {
                    live,
                    max: 3,
                    queued: full::car_gates_queued(&open),
                    train_claims: Ok(trains),
                    dock_claims: Ok(0),
                },
            })
        }
    };

    // The train takes the free bay: main yields to it, and the line stands
    // behind both.
    assert_eq!(
        main_launch(1, 2).await,
        full::Launch::Yield(full::OVERDUE_PLACE.into())
    );
    let report = pass().await.unwrap();
    assert!(report.launched.is_empty(), "{report:?}");
    assert_eq!(
        line(&report),
        vec![(regate.clone(), 3), (first_gate.clone(), 4)],
        "the re-gate stands in the line by its tier: {report:?}"
    );

    // No train waits: the free bay is main's, and neither the re-gate nor
    // the builder's gate may take it.
    api(
        &doors,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{}/metadata", waiting_train.id),
        Some(json!({ crate::train_gate::KEY_BOUND_WAIT: null })),
    )
    .await
    .unwrap();
    assert_eq!(
        main_launch(0, 2).await,
        full::Launch::Launch { sha: main.clone() }
    );
    let report = pass().await.unwrap();
    assert!(report.launched.is_empty(), "{report:?}");
    assert_eq!(
        line(&report),
        vec![(regate.clone(), 2), (first_gate.clone(), 3)],
        "{report:?}"
    );
    for waiting in &report.waiting {
        let reason = waiting["reason"].as_str().unwrap();
        assert!(reason.contains(full::OVERDUE_PLACE), "{reason}");
        // What a waiter is told beside its place (backlog 80f63289).
        assert_eq!(
            (&waiting["running"], &waiting["capacity"]),
            (&json!(2), &json!(3)),
            "{waiting}"
        );
        assert!(
            waiting["oldest_accepted_at"]
                .as_str()
                .is_some_and(|s| model::instant(s).is_some()),
            "{waiting}"
        );
    }
    assert_eq!(
        report.waiting[0]["oldest_accepted_at"],
        report.waiting[1]["oldest_accepted_at"]
    );

    // Two bays free: one stays main's, and the line's front, the re-gate,
    // takes the other.
    fixture.native.jobs.lock().await.remove("gate-other-b");
    let report = pass().await.unwrap();
    assert_eq!(report.launched, vec![regate.clone()], "{report:?}");
    assert_eq!(line(&report), vec![(first_gate.clone(), 2)], "{report:?}");

    // Main's gate judged, and the last bay is the line's: the control.
    let mut done = row(
        "gate-run",
        Closed,
        json!({"branch": full::BRANCH, "sha": main, full::MARK: true, "verdict": "green"}),
    );
    done.opened_at = Some(now - chrono::Duration::minutes(1));
    fixture.repo.create_job(&done).await.unwrap();
    let mut verdict = step(&done, "record-verdict", "Record the receipt", 1);
    verdict.metadata = json!({"verdict": "green"});
    fixture.repo.add_step(&verdict).await.unwrap();
    let report = pass().await.unwrap();
    assert_eq!(report.launched, vec![first_gate], "{report:?}");
}

/// The same defaults on the packet-owned path consume the original intent
/// and record its observation; a value at a defaulted site that is NOT the
/// default stays a refusal, is never consumed, and a restarted launcher
/// does not send again (971c9006: do not blanket-drop admitted fields).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_exact_server_defaults_consume_the_original_intent() {
    let fixture = Fixture::new().await;
    fixture.native.defaults.store(1, Ordering::SeqCst);
    assert!(
        fixture
            .finish(fixture.spawn("defaulted"), "defaulted")
            .await
    );
    let metadata = fixture.metadata().await;
    assert!(model::read(&metadata).unwrap().unwrap().consumed);
    assert!(metadata.get(model::OBSERVATION).is_some());
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);

    let fixture = Fixture::new().await;
    fixture.native.defaults.store(2, Ordering::SeqCst);
    assert!(!fixture.finish(fixture.spawn("changed"), "changed").await);
    assert!(
        !fixture
            .finish(fixture.spawn("restarted"), "restarted")
            .await
    );
    let metadata = fixture.metadata().await;
    assert!(!model::read(&metadata).unwrap().unwrap().consumed);
    assert!(metadata.get(model::OBSERVATION).is_none());
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(native_posts(&fixture.native.requests.lock().await), 1);
}

/// What the forge answers, after acceptance, for the branch a resident
/// request names (backlog 5db91d0e).
#[derive(Clone, Copy, Debug)]
enum Forge {
    /// The branch still carries the accepted head.
    Unmoved,
    /// A commit pushed after acceptance: the tip is another head.
    Moved,
    /// The branch deleted, the forge's HEAD still answering.
    Deleted,
    /// A remote that answers nothing at all — not even a HEAD — so its
    /// silence cannot be told from a wrong or empty target.
    Silent,
    /// A remote the read cannot reach.
    Unreachable,
}

/// What else stands beside a resident request when the pass reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Beside {
    Nothing,
    /// Another gate's live Job holds the one bay (until 7d9fdff2 retired
    /// the waiter, a live legacy place taken before the acceptance did).
    BayTaken,
    /// Its immutable source names another head than its immutable
    /// request (backlog 48b1b7b4).
    SourceNamesAnotherHead,
    /// An open car already carries a current green for this exact head
    /// (backlog 48b1b7b4).
    CarVouches,
    /// Its verdict step was completed after acceptance while the packet
    /// stayed open — a settle interrupted between its two writes
    /// (backlog 48b1b7b4).
    VerdictRecorded,
}

/// One accepted resident request, its forge answering as `forge` says,
/// and `beside` it what that names. Returns the fixture, the packet's
/// conductor doors' pass report, and the checkout the pass reads.
async fn a_resident_request_whose_forge_answers(
    forge: Forge,
    beside: Beside,
) -> (Fixture, supervisor::Report, PathBuf) {
    let fixture = Fixture::new().await;
    let id = boss_core::job::JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
    // The step a verdict lands on, as a filed gate-run carries it.
    let mut verdict = boss_core::job::Step::new(id, "gate-verdict", "Record the receipt", 1);
    verdict.spec_slug = Some("record-verdict".into());
    verdict.status = boss_core::job::StepStatus::Ready;
    fixture.repo.add_step(&verdict).await.unwrap();
    let checkout = fixture._files.path().join("forge-answer-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    let commit = |message: &str| {
        git(&[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            message,
        ])
    };
    commit("Accepted source");
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    let packet = fixture.input.packet.clone();
    renew_on(&doors, &packet, now).await.unwrap();
    api(
        &doors,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{packet}/metadata"),
        Some(json!({"sha":head})),
    )
    .await
    .unwrap();
    let (intent, _) = prepare_on(
        &doors,
        &packet,
        "fixture",
        &head,
        "full",
        &fixture_manifest(&packet, ""),
    )
    .await
    .unwrap();
    // The source's head is the request's, unless the case is that it is
    // not: both are written once, in the one immutable submission.
    let source_sha = if beside == Beside::SourceNamesAnotherHead {
        "2222222222222222222222222222222222222222".to_owned()
    } else {
        head.clone()
    };
    submission::submit_on(
        &doors,
        &intent,
        &json!({"branch":"fixture","sha":source_sha,"worktree":"fixture-original-checkout"}),
    )
    .await
    .unwrap();
    match forge {
        Forge::Unmoved => {}
        Forge::Moved => {
            commit("Pushed after acceptance");
        }
        Forge::Deleted => {
            git(&["checkout", "-b", "main"]);
            git(&["branch", "-D", "fixture"]);
        }
        Forge::Silent => {
            let empty = fixture._files.path().join("empty-remote.git");
            std::fs::create_dir(&empty).unwrap();
            let out = std::process::Command::new("git")
                .current_dir(&empty)
                .args(["init", "--bare"])
                .output()
                .unwrap();
            assert!(out.status.success());
            git(&["remote", "set-url", "origin", empty.to_str().unwrap()]);
        }
        Forge::Unreachable => {
            let gone = fixture._files.path().join("no-such-remote");
            git(&["remote", "set-url", "origin", gone.to_str().unwrap()]);
        }
    }
    match beside {
        Beside::Nothing | Beside::SourceNamesAnotherHead => {}
        Beside::BayTaken => {
            // Another gate's Job, live in the namespace: the census counts
            // it, so the one bay is taken and the resident waits.
            fixture.native.jobs.lock().await.insert(
                "gate-bay-holder".into(),
                stored_gate_job("gate-bay-holder", &Uuid::new_v4().to_string()),
            );
        }
        Beside::CarVouches => {
            // A car aboard a train, its receipt green at the accepted head:
            // the request has nothing left to decide.
            let mut car = fixture.repo.get_job(&id).await.unwrap().unwrap();
            car.id = boss_core::job::JobId::from_uuid(Uuid::new_v4());
            car.kind = "ship-a-change".into();
            car.metadata = json!({"branch":"fixture","train":Uuid::new_v4().to_string(),
                "regate_receipt":{"verdict":"green","head":head,"mode":"full"}});
            fixture.repo.create_job(&car).await.unwrap();
        }
        Beside::VerdictRecorded => {
            let (mut step, read) = fixture
                .repo
                .get_step_versioned(&verdict.id)
                .await
                .unwrap()
                .unwrap();
            step.status = boss_core::job::StepStatus::Completed;
            fixture
                .repo
                .update_step_if_unchanged_at(&step, read, now, &[])
                .await
                .unwrap();
        }
    }
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 1, now)
        .await
        .unwrap();
    fixture.record_artifacts(&format!("{forge:?}")).await;
    (fixture, report, checkout)
}

/// The packet's verdict step as a reader of the jobs API sees it.
async fn verdict_step(fixture: &Fixture) -> Value {
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let job = read_on(&doors, &fixture.input.packet).await.unwrap();
    crate::train::find_step(&job, "record-verdict", "Record the receipt")
        .cloned()
        .expect("the gate-run carries its verdict step")
}

/// Backlog 5db91d0e. A resident request whose branch moved (or was
/// deleted) after acceptance names a head the branch will never carry
/// again, and the supervisor refused it on every pass, forever: the
/// conductor's dead-gate clock no longer settles a resident still in line
/// (b56bfc29), so it held its place ahead of later waiters until someone
/// withdrew it by hand. The supervisor settles it itself, ONCE, on the
/// protocol's `withdrawn` terminal, naming the cause and the retained
/// forge read that proved it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resident_the_supervisor_will_never_launch_is_settled_once_with_its_cause() {
    for (forge, cause) in [(Forge::Moved, "moved"), (Forge::Deleted, "absent")] {
        let (fixture, report, checkout) =
            a_resident_request_whose_forge_answers(forge, Beside::Nothing).await;
        let packet = fixture.input.packet.clone();
        assert!(report.launched.is_empty(), "{forge:?}: {report:?}");
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
        assert_eq!(
            report
                .settled
                .iter()
                .map(|s| s["packet"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            vec![packet.as_str()],
            "{forge:?}: settled once, by the pass that proved it: {report:?}"
        );
        let step = verdict_step(&fixture).await;
        assert_eq!(step["status"], "completed", "{forge:?}: {step}");
        assert_eq!(
            step["metadata"]["verdict"], "withdrawn",
            "{forge:?}: {step}"
        );
        let receipt: Value =
            serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
        let because = receipt["withdrawn_because"].as_str().unwrap_or_default();
        assert!(because.contains(cause), "{forge:?}: {because}");
        assert_eq!(receipt["settled_by"], "resident-supervisor", "{receipt}");
        // The evidence is the forge read itself, retained on the packet.
        assert_eq!(
            receipt["evidence"]["operation"], "gate-queue-exact-branch",
            "{receipt}"
        );
        assert!(receipt["evidence"]["file_id"].is_string(), "{receipt}");
        assert_eq!(report.settled[0]["receipt"], receipt);
        // The guarded negative claim binds the same decision.
        assert_eq!(
            fixture.metadata().await["gate_orphan_claim"]["verdict_receipt"],
            receipt
        );
        // The next pass finds it settled and settles nothing again.
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let mut input = fixture.input.clone();
        input.operation = "supervise".into();
        let resident = qualification_doors(&client, &input);
        let again = supervisor::pass_on(
            &resident,
            &checkout,
            "fixture",
            1,
            model::instant("2026-10-16T13:01:00Z").unwrap(),
        )
        .await
        .unwrap();
        assert!(again.settled.is_empty(), "{forge:?}: {again:?}");
        assert!(again.launched.is_empty(), "{forge:?}: {again:?}");
        assert_eq!(verdict_step(&fixture).await, step);
    }
}

/// The control: a resident request whose branch is exactly where it was
/// accepted, waiting only because the one bay is taken, is a place in the
/// line — never settled, never retained as a refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resident_waiting_for_a_bay_is_not_settled() {
    let (fixture, report, _) =
        a_resident_request_whose_forge_answers(Forge::Unmoved, Beside::BayTaken).await;
    assert!(report.launched.is_empty(), "{report:?}");
    assert!(report.settled.is_empty(), "{report:?}");
    assert!(
        !report
            .retained
            .iter()
            .any(|r| r["packet"] == fixture.input.packet.as_str()),
        "{report:?}"
    );
    assert_eq!(verdict_step(&fixture).await["status"], "ready");
    assert!(fixture.metadata().await.get("gate_orphan_claim").is_none());
}

/// Backlog 48b1b7b4. After 5db91d0e the supervisor settled a resident
/// only when the forge proved its branch moved or gone; every OTHER
/// refusal was retained, and a legacy waiter still counted the request
/// ahead of itself, with no clock to settle it — a bay lost to a request
/// that would never launch, until someone withdrew it by hand. Two are as
/// permanent as a moved branch, and each is settled once with its cause
/// and the read that proved it: a source head that disagrees with the
/// request (both immutable), and a car already green at this exact head
/// (the withdrawal `gated_car_guard` itself prescribes).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_permanent_refusal_is_settled_with_its_cause() {
    for (beside, cause, operation) in [
        (
            Beside::SourceNamesAnotherHead,
            "disagrees",
            "immutable-submission",
        ),
        (Beside::CarVouches, "already green", "gated-car-guard"),
    ] {
        let (fixture, report, _) =
            a_resident_request_whose_forge_answers(Forge::Unmoved, beside).await;
        let packet = fixture.input.packet.clone();
        assert!(report.launched.is_empty(), "{beside:?}: {report:?}");
        assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
        assert_eq!(
            report
                .settled
                .iter()
                .map(|s| s["packet"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            vec![packet.as_str()],
            "{beside:?}: settled by the pass that read the refusal: {report:?}"
        );
        let step = verdict_step(&fixture).await;
        assert_eq!(step["metadata"]["verdict"], "withdrawn", "{beside:?}");
        let receipt: Value =
            serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
        let because = receipt["withdrawn_because"].as_str().unwrap_or_default();
        assert!(because.contains(cause), "{beside:?}: {because}");
        assert_eq!(receipt["settled_by"], "resident-supervisor", "{receipt}");
        assert_eq!(receipt["evidence"]["operation"], operation, "{receipt}");
    }
}

/// Backlog 48b1b7b4. A packet whose verdict is already recorded cannot be
/// withdrawn (`withdraw_refusal`), so the supervisor retains it, and
/// launches nothing for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resident_the_supervisor_refuses_off_its_packet_is_retained_unlaunched() {
    let (fixture, report, _) =
        a_resident_request_whose_forge_answers(Forge::Unmoved, Beside::VerdictRecorded).await;
    assert!(report.launched.is_empty(), "{report:?}");
    assert!(report.settled.is_empty(), "{report:?}");
    assert!(
        report
            .retained
            .iter()
            .any(|r| r["packet"] == fixture.input.packet.as_str()),
        "{report:?}"
    );
}

/// UNKNOWN holds. A forge read that fails, and one that answers nothing
/// at all — not the branch and not the forge's own HEAD, which is how a
/// wrong or empty target answers — prove nothing about the branch, so
/// the request is retained with the reason and nothing is settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_forge_answer_holds_the_request_unsettled() {
    for (forge, reason) in [
        (Forge::Unreachable, "exact source branch read failed"),
        (Forge::Silent, "neither the branch nor its own HEAD"),
    ] {
        let (fixture, report, _) =
            a_resident_request_whose_forge_answers(forge, Beside::Nothing).await;
        assert!(report.launched.is_empty(), "{forge:?}: {report:?}");
        assert!(report.settled.is_empty(), "{forge:?}: {report:?}");
        assert!(
            report.retained.iter().any(|r| {
                r["packet"] == fixture.input.packet.as_str()
                    && r["reason"].as_str().is_some_and(|s| s.contains(reason))
            }),
            "{forge:?}: an UNKNOWN is retained, with its reason: {report:?}"
        );
        assert_eq!(verdict_step(&fixture).await["status"], "ready", "{forge:?}");
        assert!(fixture.metadata().await.get("gate_orphan_claim").is_none());
    }
}

/// A gate Job as the launcher's manifest labels it
/// (infra/gate-runner/gate-runner.yaml: `app: gate-runner` and the packet
/// label on the Job's own metadata), stored as the server holds it.
fn stored_gate_job(name: &str, packet: &str) -> Value {
    json!({"apiVersion":"batch/v1","kind":"Job",
        "metadata":{"name":name,"namespace":"fixture","uid":Uuid::new_v4(),
            "resourceVersion":"1","creationTimestamp":"2026-11-14T05:40:12Z",
            "labels":{"app":"gate-runner","boss.dev/packet":packet}},
        "status":{"active":1}})
}

/// A BAY CLAIM IS NOT A SECOND GATE (backlog 5e07d2a0). Every bay claim
/// carries its gate-run's packet label beside `app=gate-bay-claim`
/// (`bay::claim_document`), so a census selecting on the packet label
/// alone counted the claim and the gate Job as two identities, and
/// `existing_on` refused with "multiple native Jobs carry this packet" —
/// measured live 2026-11-14 on gate-runs 2af1a5eb, c0763429 and c4e2ae93,
/// which held two of three bays with no verdict moving. The identity
/// read selects the gate Jobs: the claim beside the gate leaves exactly
/// one, and two real gate Jobs on one packet still refuse.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bay_claim_beside_its_gate_job_is_not_a_second_identity() {
    let fixture = Fixture::new().await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let packet = fixture.input.packet.clone();
    let mut claim = bay::claim_document(0, &packet, "fixture", "fixture.invalid/gate:img");
    claim["metadata"]["uid"] = json!(Uuid::new_v4());
    claim["metadata"]["resourceVersion"] = json!("1");
    fixture
        .native
        .bays
        .lock()
        .await
        .insert("gate-bay-0".into(), claim);
    let gate = format!("gate-{}", packet.replace('-', ""));
    fixture
        .native
        .jobs
        .lock()
        .await
        .insert(gate.clone(), stored_gate_job(&gate, &packet));
    assert_eq!(
        native_jobs(&doors, "fixture", &packet).await.unwrap(),
        vec![gate.clone()],
        "the bay claim carries the packet label and is still not a gate"
    );

    fixture
        .native
        .jobs
        .lock()
        .await
        .insert("gate-twin".into(), stored_gate_job("gate-twin", &packet));
    let refused = existing_on(&doors, "fixture", &packet)
        .await
        .expect_err("two gate Jobs on one packet are never chosen between");
    assert!(
        format!("{refused:#}").contains("multiple native Jobs carry this packet"),
        "{refused:#}"
    );
    assert!(
        !format!("{refused:#}").contains("gate-bay-0"),
        "the refusal names the two gates, not the claim: {refused:#}"
    );
}

/// The width trial's protocol-experiment, as an admitted open row.
async fn width_trial(fixture: &Fixture) -> String {
    let mut job = boss_core::job::Job::new(
        "protocol-experiment",
        boss_core::job::Subject::new("custom", "fixture"),
        "Gate width trial",
        "agent-test",
        boss_core::job::Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 10, 15).unwrap(),
    );
    job.status = boss_core::job::JobStatus::Open;
    fixture.repo.create_job(&job).await.unwrap();
    job.id.to_string()
}

/// The open gate-runs carrying a durable submission, read off the jobs
/// API the verb wrote to.
async fn submitted_gate_runs(input: &Input) -> Vec<Value> {
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, input);
    let rows = api(
        &doors,
        reqwest::Method::GET,
        "/api/jobs?kind=gate-run&status=open&full=true&limit=50",
        None,
    )
    .await
    .unwrap()
    .unwrap();
    rows["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row.pointer("/metadata/gate_submission").is_some())
        .cloned()
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn competing_gate_filings_keep_the_winners_park_intent() {
    let fixture = Fixture::configured(None, true).await;
    let first = fixture.ordinary_input("park-first");
    let mut second = first.clone();
    second.operation = "park-second".into();
    let (left, right) = tokio::join!(
        fixture.finish(fixture.spawn_input("park-first", &first), "park-first"),
        fixture.finish(fixture.spawn_input("park-second", &second), "park-second"),
    );
    let (winner, loser) = match (left, right) {
        (true, false) => ("park-first", "park-second"),
        (false, true) => ("park-second", "park-first"),
        outcomes => panic!("expected one accepted gate and one refusal, got {outcomes:?}"),
    };
    let diagnostic =
        std::fs::read_to_string(fixture._files.path().join(format!("{loser}.stderr"))).unwrap();
    assert!(diagnostic.contains("--park-*"), "{diagnostic}");
    let submitted = submitted_gate_runs(&first).await;
    assert_eq!(submitted.len(), 1);
    assert_eq!(submitted[0]["metadata"][crate::gate::PARK_SUMMARY], winner);
    let (open, _) = fixture
        .repo
        .list_jobs(
            &boss_jobs::port::JobFilter {
                kind: Some("gate-run".into()),
                status: Some(boss_core::job::JobStatus::Open),
                ..Default::default()
            },
            20,
            0,
        )
        .await
        .unwrap();
    let head = &submitted[0]["metadata"]["sha"];
    assert_eq!(
        open.iter()
            .filter(|job| job.metadata["branch"] == "fixture" && &job.metadata["sha"] == head)
            .count(),
        1
    );
}

/// ONE ARM OF THE WIDTH TRIAL, through the actual verb and the resident
/// launch (backlog 4d3550a8, design f9cad6eb D5 as amended 2026-11-27):
/// `boss gate --trial <experiment> --arm B` inside the window files one
/// gate-run that records the arm, and the Job the resident supervisor
/// sends runs 6 test binaries of 2 threads against a sidecar capped at
/// 150 connections. Until this car nothing could run a gate at an arm's
/// widths: the Job ran main's 2 threads and cap 100 whatever was asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_trial_arm_runs_at_its_widths_and_its_gate_run_says_which_arm() {
    let fixture = Fixture::configured(None, true).await;
    let trial = width_trial(&fixture).await;
    let mut input = fixture.ordinary_input("ordinary");
    input.trial_arm = Some((trial.clone(), "B".into()));
    input.at = Some("2026-10-15T07:00:00Z".into());
    let ok = fixture
        .finish(fixture.spawn_input("trial-arm", &input), "trial-arm")
        .await;
    let said = std::fs::read_to_string(fixture._files.path().join("trial-arm.stderr")).unwrap();
    assert!(ok, "an arm inside its window is admitted: {said}");
    let submitted = submitted_gate_runs(&input).await;
    assert_eq!(submitted.len(), 1, "one gate-run for the arm");
    assert_eq!(
        submitted[0]["metadata"][crate::gate::trial_arm::KEY],
        json!({"trial": trial, "arm": "B", "test_binaries": 6, "test_threads": 2,
               "max_connections": 150}),
        "the gate-run records the arm and the widths it was handed"
    );

    // The resident supervisor sends what the submission retained.
    let mut supervise = fixture.input.clone();
    supervise.operation = "supervise".into();
    supervise.packet = submitted[0]["id"].as_str().unwrap().to_string();
    assert!(
        fixture
            .finish(
                fixture.spawn_input("trial-arm-launch", &supervise),
                "trial-arm-launch"
            )
            .await
    );
    let sent = fixture.native.jobs.lock().await;
    let job = sent
        .values()
        .find(|job| job.to_string().contains(&supervise.packet))
        .unwrap_or_else(|| panic!("the arm's Job was sent: {:?}", sent.keys()));
    let text = job.to_string();
    for wanted in [
        "\"max_connections=150\"",
        r#"{"name":"BOSS_TEST_BINARIES_WIDE","value":"6"}"#,
        r#"{"name":"RUST_TEST_THREADS","value":"2"}"#,
        r#"{"name":"BOSS_TRIAL_ARM","value":"B"}"#,
    ] {
        assert!(text.contains(wanted), "the sent Job carries {wanted}");
    }
    assert!(
        !text.contains("\"max_connections=100\""),
        "main's cap is not also sent"
    );
}

/// Outside 06:00-14:00Z the same arm is refused BEFORE a packet exists:
/// no gate-run is filed and nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_trial_arm_after_1400_utc_is_refused_before_any_packet() {
    let fixture = Fixture::configured(None, true).await;
    let trial = width_trial(&fixture).await;
    let mut input = fixture.ordinary_input("ordinary");
    input.trial_arm = Some((trial, "B".into()));
    input.at = Some("2026-10-15T15:00:00Z".into());
    let ok = fixture
        .finish(
            fixture.spawn_input("trial-arm-late", &input),
            "trial-arm-late",
        )
        .await;
    let said =
        std::fs::read_to_string(fixture._files.path().join("trial-arm-late.stderr")).unwrap();
    assert!(!ok, "refused: {said}");
    assert!(said.contains("14:00"), "names the window: {said}");
    assert!(
        submitted_gate_runs(&input).await.is_empty(),
        "no gate-run filed"
    );
    assert_eq!(native_posts(&fixture.native.requests.lock().await), 0);
}

/// `arms.len()` accepted resident requests on one fixture head, each
/// carrying the trial arm named (None: an ordinary gate), as the verb
/// leaves them: durable submission, then the arm's record on the packet.
async fn accepted_arms(
    fixture: &Fixture,
    trial: &str,
    arms: &[Option<&str>],
    at: chrono::DateTime<chrono::Utc>,
) -> (std::path::PathBuf, Vec<String>) {
    let checkout = fixture._files.path().join("trial-resident-clone");
    std::fs::create_dir(&checkout).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--initial-branch=fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "user.name", "Fixture"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Fixture",
    ]);
    git(&["remote", "add", "origin", checkout.to_str().unwrap()]);
    let head = git(&["rev-parse", "HEAD"]);
    let original = fixture
        .repo
        .get_job(&boss_core::job::JobId::from_uuid(
            Uuid::parse_str(&fixture.input.packet).unwrap(),
        ))
        .await
        .unwrap()
        .unwrap();
    let mut packets = vec![fixture.input.packet.clone()];
    for _ in 1..arms.len() {
        let mut row = original.clone();
        row.id = boss_core::job::JobId::from_uuid(Uuid::new_v4());
        row.metadata =
            json!({"branch":"fixture","sha":head,"worktree":"fixture-original-checkout"});
        fixture.repo.create_job(&row).await.unwrap();
        packets.push(row.id.to_string());
    }
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    for (packet, arm) in packets.iter().zip(arms) {
        renew_on(&doors, packet, at).await.unwrap();
        api(
            &doors,
            reqwest::Method::PATCH,
            &format!("/api/jobs/{packet}/metadata"),
            Some(json!({"sha":head})),
        )
        .await
        .unwrap();
        let (intent, _) = prepare_on(
            &doors,
            packet,
            "fixture",
            &head,
            "full",
            &fixture_manifest(packet, ""),
        )
        .await
        .unwrap();
        submission::submit_on(
            &doors,
            &intent,
            &json!({"branch":"fixture","sha":head,"worktree":"fixture-original-checkout"}),
        )
        .await
        .unwrap();
        if let Some(arm) = arm {
            let record = crate::gate::trial_arm::TrialArm::parse(trial, arm)
                .unwrap()
                .record();
            api(
                &doors,
                reqwest::Method::PATCH,
                &format!("/api/jobs/{packet}/metadata"),
                Some(json!({crate::gate::trial_arm::KEY: record})),
            )
            .await
            .unwrap();
        }
    }
    (checkout, packets)
}

/// Review d8454f22 finding 1: ONE ARM AT A TIME IS THE RESIDENT'S RULE,
/// not only the CLI's census. Two arms accepted (as two submissions on
/// different heads could both be, each passing the census before the
/// other's record existed) and two bays free: the resident sends one,
/// and the other keeps its place, saying which arm holds the capacity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_resident_sends_only_one_of_two_accepted_arms_with_two_bays_free() {
    let fixture = Fixture::new().await;
    let trial = width_trial(&fixture).await;
    let now = model::instant("2026-10-16T07:00:00Z").unwrap();
    let (checkout, packets) = accepted_arms(&fixture, &trial, &[Some("A"), Some("B")], now).await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 2, now)
        .await
        .unwrap();
    fixture.record_artifacts("resident-one-arm-at-a-time").await;
    assert_eq!(report.launched.len(), 1, "one arm takes a bay: {report:?}");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    let sent = &report.launched[0];
    let other = packets.iter().find(|p| *p != sent).unwrap();
    let waiting = report
        .waiting
        .iter()
        .find(|w| w["packet"] == json!(other))
        .unwrap_or_else(|| panic!("the other arm keeps its place: {report:?}"));
    let reason = waiting["reason"].as_str().unwrap();
    assert!(
        reason.contains(&sent[..8]) && reason.contains("one arm"),
        "{reason}"
    );
}

/// Review d8454f22 finding 2: THE WINDOW IS JUDGED WHEN THE RESIDENT
/// WOULD SEND. An arm accepted inside the window but still unsent when
/// a pass runs at 14:05Z is settled as never launching, naming the
/// window; nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_arm_still_unsent_at_1405_utc_is_settled_never_launched() {
    use boss_core::job::{JobId, Step, StepStatus};
    let fixture = Fixture::new().await;
    // A filed gate-run carries its record-verdict step (the census at the
    // top of this file asserts it); the withdrawal writes through it.
    let id = JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
    let mut verdict = Step::new(id, "gate-verdict", "Record the receipt", 1);
    verdict.spec_slug = Some("record-verdict".into());
    verdict.status = StepStatus::Ready;
    fixture.repo.add_step(&verdict).await.unwrap();
    let trial = width_trial(&fixture).await;
    let accepted = model::instant("2026-10-16T13:58:00Z").unwrap();
    let (checkout, _) = accepted_arms(&fixture, &trial, &[Some("B")], accepted).await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let later = model::instant("2026-10-16T14:05:00Z").unwrap();
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 1, later)
        .await
        .unwrap();
    fixture.record_artifacts("resident-arm-past-window").await;
    assert!(report.launched.is_empty(), "{report:?}");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    assert_eq!(report.settled.len(), 1, "settled, not retained: {report:?}");
    let step = verdict_step(&fixture).await;
    assert_eq!(step["metadata"]["verdict"], "withdrawn");
    let receipt: Value =
        serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
    let because = receipt["withdrawn_because"].as_str().unwrap();
    assert!(because.contains("14:00"), "{because}");
    assert_eq!(receipt["evidence"]["operation"], "trial-arm-window");
}

/// Review 4c66f724: THE WINDOW IS JUDGED BY THE CLOCK AT THE SEND, not
/// the one the pass began with. A pass that starts at 13:59:30Z, inside
/// the window, and reaches the native create at 14:00:01Z (after a line
/// lock wait or slow reads) sends nothing: the arm is settled as never
/// launching, naming the window and the time it was judged at.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_that_crosses_1400_utc_before_the_send_sends_no_arm() {
    use boss_core::job::{JobId, Step, StepStatus};
    let fixture = Fixture::new().await;
    let id = JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
    let mut verdict = Step::new(id, "gate-verdict", "Record the receipt", 1);
    verdict.spec_slug = Some("record-verdict".into());
    verdict.status = StepStatus::Ready;
    fixture.repo.add_step(&verdict).await.unwrap();
    let trial = width_trial(&fixture).await;
    let accepted = model::instant("2026-10-16T13:58:00Z").unwrap();
    let (checkout, _) = accepted_arms(&fixture, &trial, &[Some("B")], accepted).await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let began = model::instant("2026-10-16T13:59:30Z").unwrap();
    let at_send = model::instant("2026-10-16T14:00:01Z").unwrap();
    let report =
        supervisor::pass_on_sending_at(&resident, &checkout, "fixture", 1, began, &move || at_send)
            .await
            .unwrap();
    fixture
        .record_artifacts("resident-arm-crosses-window")
        .await;
    assert!(report.launched.is_empty(), "{report:?}");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    assert_eq!(report.settled.len(), 1, "settled, not retained: {report:?}");
    let step = verdict_step(&fixture).await;
    assert_eq!(step["metadata"]["verdict"], "withdrawn");
    let receipt: Value =
        serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
    let because = receipt["withdrawn_because"].as_str().unwrap();
    assert!(because.contains("14:00"), "{because}");
    assert_eq!(receipt["evidence"]["operation"], "trial-arm-window");
    assert_eq!(receipt["evidence"]["judged_at"], json!(at_send));
}

/// Review ce17eda5: THE WINDOW CAN CLOSE DURING THE BAY RESERVATION OR
/// THE ATTEMPT CLAIM. The clock reads 13:59:59Z at the first check, before
/// the bay is taken, and 14:00:01Z at every read after. The window is
/// judged again after the last awaited reservation and claim, at the
/// native send: nothing is sent, the claim is recorded as a terminal
/// no-child attempt with its retained proof, the bay is given back, and
/// the arm is settled as never launching, judged at the later clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_that_closes_during_the_reservation_or_claim_sends_no_arm() {
    use boss_core::job::{JobId, Step, StepStatus};
    let fixture = Fixture::new().await;
    let id = JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
    let mut verdict = Step::new(id, "gate-verdict", "Record the receipt", 1);
    verdict.spec_slug = Some("record-verdict".into());
    verdict.status = StepStatus::Ready;
    fixture.repo.add_step(&verdict).await.unwrap();
    let trial = width_trial(&fixture).await;
    let accepted = model::instant("2026-10-16T13:58:00Z").unwrap();
    let (checkout, _) = accepted_arms(&fixture, &trial, &[Some("B")], accepted).await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let began = model::instant("2026-10-16T13:59:30Z").unwrap();
    let first = model::instant("2026-10-16T13:59:59Z").unwrap();
    let later = model::instant("2026-10-16T14:00:01Z").unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let clock = move || {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            first
        } else {
            later
        }
    };
    let report = supervisor::pass_on_sending_at(&resident, &checkout, "fixture", 1, began, &clock)
        .await
        .unwrap();
    fixture
        .record_artifacts("resident-arm-window-closes-during-claim")
        .await;
    assert!(
        reads.load(Ordering::SeqCst) >= 2,
        "the window was judged again after the reservation and claim"
    );
    assert!(report.launched.is_empty(), "{report:?}");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    assert!(
        fixture.native.bays.lock().await.is_empty(),
        "the bay taken before the claim is given back"
    );
    let metadata = fixture.metadata().await;
    assert_eq!(metadata[attempt::KEY]["state"], "not_started");
    assert!(
        metadata[attempt::KEY]["no_child"]["file_id"].is_string(),
        "the withheld send keeps its retained no-child proof: {metadata}"
    );
    assert_eq!(report.settled.len(), 1, "settled, not retained: {report:?}");
    let step = verdict_step(&fixture).await;
    assert_eq!(step["metadata"]["verdict"], "withdrawn");
    let receipt: Value =
        serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
    let because = receipt["withdrawn_because"].as_str().unwrap();
    assert!(because.contains("14:00"), "{because}");
    assert_eq!(receipt["evidence"]["operation"], "trial-arm-window");
    assert_eq!(receipt["evidence"]["judged_at"], json!(later));
}

/// The same pass with the send still inside the window sends the arm:
/// the clock at send decides, in both directions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_whose_send_is_still_inside_the_window_sends_the_arm() {
    let fixture = Fixture::new().await;
    let trial = width_trial(&fixture).await;
    let accepted = model::instant("2026-10-16T13:58:00Z").unwrap();
    let (checkout, _) = accepted_arms(&fixture, &trial, &[Some("B")], accepted).await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let began = model::instant("2026-10-16T13:59:30Z").unwrap();
    let at_send = model::instant("2026-10-16T13:59:59Z").unwrap();
    let report =
        supervisor::pass_on_sending_at(&resident, &checkout, "fixture", 1, began, &move || at_send)
            .await
            .unwrap();
    assert_eq!(report.launched.len(), 1, "{report:?}");
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
}

/// Review d8454f22 finding 3, through the actual verb: an ORDINARY
/// `boss gate` at the head an arm's packet is open on does not report
/// that arm's packet as its own; the same arm again reattaches.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ordinary_gate_is_not_reused_as_an_arms_packet_but_the_same_arm_is() {
    let fixture = Fixture::configured(None, true).await;
    let trial = width_trial(&fixture).await;
    let mut input = fixture.ordinary_input("ordinary");
    input.trial_arm = Some((trial.clone(), "B".into()));
    input.at = Some("2026-10-15T07:00:00Z".into());
    assert!(
        fixture
            .finish(fixture.spawn_input("arm-first", &input), "arm-first")
            .await
    );
    assert_eq!(submitted_gate_runs(&input).await.len(), 1);

    let again = fixture
        .finish(fixture.spawn_input("arm-again", &input), "arm-again")
        .await;
    let said =
        std::fs::read_to_string(fixture._files.path().join("arm-again.stdout")).unwrap_or_default();
    assert!(again, "the same arm reattaches: {said}");

    let mut plain = input.clone();
    plain.trial_arm = None;
    let ok = fixture
        .finish(fixture.spawn_input("plain-at-arm", &plain), "plain-at-arm")
        .await;
    let said = std::fs::read_to_string(fixture._files.path().join("plain-at-arm.stderr")).unwrap();
    assert!(!ok, "an ordinary gate is not the arm's packet: {said}");
    assert!(said.contains("arm B"), "names the arm it is not: {said}");
    assert_eq!(
        submitted_gate_runs(&input).await.len(),
        1,
        "and files no second packet"
    );
}

/// A live gate Job bound to `node`, as `node_binding::bind` binds one.
fn gate_job_on(name: &str, packet: &str, node: &str) -> Value {
    let mut job = stored_gate_job(name, packet);
    job["spec"] = json!({"template":{"spec":{"affinity":{"nodeAffinity":{
        "requiredDuringSchedulingIgnoredDuringExecution":{"nodeSelectorTerms":[
            {"matchExpressions":[{"key":"kubernetes.io/hostname","operator":"In",
                "values":[node]}]}]}}}}}});
    job
}

/// THE LINE IS COUNTED WHEN A REQUEST IS BOUND TO ITS NODE (backlog
/// 7fe00359), through the real doors: the open gate-runs off the jobs
/// API, each waiting request's node off its retained bytes, the bays off
/// the native census. Every bay is busy throughout, so the choice before
/// this read zero free on both hosts and bound every request to w-1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_request_is_bound_to_the_host_whose_line_is_shorter() {
    let fixture = Fixture::configured_with(None, false, false, &["w-1", "w-4"]).await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    let now = model::instant("2026-10-15T13:00:00Z").unwrap();
    let original = fixture
        .repo
        .get_job(&boss_core::job::JobId::from_uuid(
            Uuid::parse_str(&fixture.input.packet).unwrap(),
        ))
        .await
        .unwrap()
        .unwrap();
    let mut packets = Vec::new();
    for _ in 0..3 {
        let mut row = original.clone();
        row.id = boss_core::job::JobId::from_uuid(Uuid::new_v4());
        fixture.repo.create_job(&row).await.unwrap();
        packets.push(row.id.to_string());
    }
    for (name, node) in [
        ("a", "w-1"),
        ("b", "w-1"),
        ("c", "w-1"),
        ("d", "w-4"),
        ("e", "w-4"),
    ] {
        fixture
            .native
            .jobs
            .lock()
            .await
            .insert(name.into(), gate_job_on(name, name, node));
    }
    let bound = async |packet: &str| {
        renew_on(&doors, packet, now).await.unwrap();
        let (intent, bytes) = prepare_on(
            &doors,
            packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &fixture_manifest(packet, ""),
        )
        .await
        .expect("no read of the line may refuse a gate");
        let request: Value = serde_json::from_slice(&bytes).unwrap();
        (
            crate::gate::node_binding::bound_node(&request).unwrap(),
            intent,
        )
    };

    // Nobody waits: the tie is w-1's, and the request joins its line.
    let first = &fixture.input.packet;
    let (node, intent) = bound(first).await;
    assert_eq!(node, "w-1");
    submission::submit_on(
        &doors,
        &intent,
        &json!({"branch":"fixture","sha":FIXTURE_HEAD,"worktree":"fixture-original-checkout"}),
    )
    .await
    .unwrap();

    // One waits on w-1 and none on w-4.
    assert_eq!(bound(&packets[0]).await.0, "w-4");

    // The first request's Job runs in one of w-1's three bays, and its
    // packet does not say so yet: one load, not two.
    let ended = {
        let mut jobs = fixture.native.jobs.lock().await;
        let ended = jobs.remove("c").unwrap();
        jobs.insert("first".into(), gate_job_on("first", first, "w-1"));
        ended
    };
    assert_eq!(bound(&packets[1]).await.0, "w-1");

    // It waits again and the line cannot be read: the choice is the one
    // made on bays alone, and the gate is not refused.
    {
        let mut jobs = fixture.native.jobs.lock().await;
        jobs.remove("first");
        jobs.insert("c".into(), ended);
    }
    fixture.repo.fail_jobs_list("gate-run", 0);
    assert_eq!(bound(&packets[2]).await.0, "w-1");
}

/// A CLAIM WHOSE GATE JOB IS GONE FREES ITS BAY AT SUBMISSION TOO (backlog
/// 8b3ee014), through the real doors. On 2026-12-24 w-4's then one bay was
/// claimed for a gate-run of 12-18 whose Job had aged out, and the
/// submission judged that claim at the epoch, where nothing is ever past
/// its grace: w-4 read full, all 65 requests measured that day were bound
/// to w-1, and only one bound to w-4 could have retaken the bay. Judged by
/// the clock it was handed, the submission reads the bay free, and the
/// send retakes it. A claim inside its grace still holds the bay: its gate
/// Job may be on its way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_whose_gate_job_is_gone_does_not_hold_its_host_at_submission() {
    let fixture = Fixture::configured_with(None, false, false, &["w-1", "w-4"]).await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = qualification_doors(&client, &fixture.input);
    // The clock `prepare_on` hands `choose_on` in this file.
    let now = model::instant("2026-10-15T13:00:00Z").unwrap();
    let packet = &fixture.input.packet;
    renew_on(&doors, packet, now).await.unwrap();

    // w-1's three bays run three gates and w-4's second runs one; w-4's
    // first bay is claimed for a gate-run with no gate Job.
    let claim = |index: usize, packet: &str, age_secs: i64| {
        let mut claim = bay::claim_document(index, packet, "fixture", "fixture.invalid/gate");
        claim["metadata"]["uid"] = json!(format!("uid-{packet}"));
        claim["metadata"]["creationTimestamp"] =
            json!((now - chrono::Duration::seconds(age_secs)).to_rfc3339());
        claim
    };
    for (index, name, node) in [
        (0, "a", "w-1"),
        (1, "b", "w-1"),
        (2, "c", "w-1"),
        (4, "d", "w-4"),
    ] {
        let mut jobs = fixture.native.jobs.lock().await;
        jobs.insert(name.into(), gate_job_on(name, name, node));
        let mut bays = fixture.native.bays.lock().await;
        bays.insert(bay::bay_name(index), claim(index, name, 1_200));
    }
    let bound_beside_a_claim_aged = async |age_secs: i64| {
        fixture
            .native
            .bays
            .lock()
            .await
            .insert(bay::bay_name(3), claim(3, "gone", age_secs));
        let (_, bytes) = prepare_on(
            &doors,
            packet,
            "fixture",
            FIXTURE_HEAD,
            "full",
            &fixture_manifest(packet, ""),
        )
        .await
        .unwrap();
        let request: Value = serde_json::from_slice(&bytes).unwrap();
        (
            crate::gate::node_binding::bound_node(&request).unwrap(),
            request,
        )
    };

    // Young: held. Neither host has a bay free, and the tie is w-1's.
    let young = bound_beside_a_claim_aged(bay::PENDING_GRACE_SECS - 1).await;
    assert_eq!(young.0, "w-1", "a claim inside its grace holds its bay");

    // Past its grace: free, and w-4 is the one host with a bay.
    let (node, request) = bound_beside_a_claim_aged(bay::PENDING_GRACE_SECS).await;
    assert_eq!(node, "w-4", "a claim whose gate Job is gone holds no bay");

    // The send retakes that bay, so the stale claim ends here.
    let (held, record) = bay::reserve_on(&doors, "fixture", packet, &request, now)
        .await
        .unwrap();
    assert_eq!(
        (held.name, &record["node"]),
        (bay::bay_name(3), &json!("w-4"))
    );
    let bays = fixture.native.bays.lock().await;
    assert_eq!(
        bays[&bay::bay_name(3)]["metadata"]["labels"]["boss.dev/packet"],
        json!(packet)
    );
}

/// One bay, and a request accepted before another, moved to a second host
/// by a successor submitted after both (design ba7d80d1). `withdrawn`:
/// whether the original's guarded claim names that successor. Answers the
/// pass's report with the original, the successor and the other request.
/// `early`: how long before the original's own acceptance both records
/// put its place. `tied`: the ids of the original and the other request,
/// when all three are to be accepted at one instant.
async fn a_pass_over_a_moved_request(
    withdrawn: bool,
    early: chrono::Duration,
    tied: Option<[Uuid; 2]>,
) -> (Fixture, supervisor::Report, [String; 3]) {
    use boss_jobs::gate_move;
    let fixture = Fixture::new().await;
    let (checkout, head) = fixture.forge_clone();
    let own = Uuid::parse_str(&fixture.input.packet).unwrap();
    let [first, other] = tied.unwrap_or_else(|| [own, Uuid::new_v4()]);
    let template = fixture
        .repo
        .get_job(&boss_core::job::JobId::from_uuid(own))
        .await
        .unwrap()
        .unwrap();
    let source = json!({"branch":"fixture","sha":head,"worktree":"fixture-original-checkout"});
    let packets = [first, gate_move::successor_of(first), other];
    for id in packets.iter().filter(|id| **id != own) {
        let mut row = template.clone();
        row.id = boss_core::job::JobId::from_uuid(*id);
        row.metadata = source.clone();
        fixture.repo.create_job(&row).await.unwrap();
    }
    let [original, successor, other] = packets.map(|id| id.to_string());
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let builder = qualification_doors(&client, &fixture.input);
    let mut input = fixture.input.clone();
    input.operation = "supervise".into();
    let resident = qualification_doors(&client, &input);
    let now = model::instant("2026-10-16T13:00:00Z").unwrap();
    let submit = async |doors: &Doors<'_>, packet: &str, extra: Value| {
        renew_on(doors, packet, now).await.unwrap();
        let mut patch = source.clone();
        for (key, value) in extra.as_object().unwrap() {
            patch[key] = value.clone();
        }
        api(
            doors,
            reqwest::Method::PATCH,
            &format!("/api/jobs/{packet}/metadata"),
            Some(json!({"sha":head})),
        )
        .await
        .unwrap();
        let manifest = fixture_manifest(packet, "");
        let (intent, _) = prepare_on(doors, packet, "fixture", &head, "full", &manifest)
            .await
            .unwrap();
        submission::submit_on(doors, &intent, &patch).await.unwrap()
    };
    // Both under one source run, so the queue pass judges the successor on
    // its original's claim (review df01ef90 A1). A move whose two records
    // disagree has none: acceptance would refuse it before the line could.
    let run = if withdrawn && early.is_zero() {
        Some(fixture.source_claim("").await.0)
    } else {
        None
    };
    let accepted = submit(&builder, &original, json!({"agent_run": run})).await;
    let between = submit(&builder, &other, json!({})).await;
    let mut moved = gate_move::HostMove::of(&accepted.job, &accepted, "w-1", "w-4").unwrap();
    moved.accepted_at -= early;
    let mut receipt = withdrawal_receipt("moved to w-4", None);
    receipt[gate_move::MOVED_TO] = json!(moved);
    if withdrawn {
        settlement::claim_on(&resident, &original, "fixture", &receipt, now)
            .await
            .unwrap();
    }
    let late = submit(
        &resident,
        &successor,
        json!({gate_move::KEY: moved, "agent_run": run}),
    )
    .await;
    if withdrawn {
        // The move's last write, which lets its successor go.
        let id = boss_core::job::JobId::from_uuid(first);
        let mut verdict = boss_core::job::Step::new(id, "gate-verdict", "Record the receipt", 1);
        verdict.spec_slug = Some("record-verdict".into());
        verdict.status = boss_core::job::StepStatus::Completed;
        verdict.metadata = json!({"receipt": receipt.to_string()});
        fixture.repo.add_step(&verdict).await.unwrap();
    }
    assert!(accepted.applied_at < between.applied_at && between.applied_at < late.applied_at);
    assert_eq!(late.actor, gate_move::SUPERVISOR);
    assert_eq!(identity::CONDUCTOR, gate_move::SUPERVISOR);
    if tied.is_some() {
        *fixture.native.one_instant.lock().await = Some(accepted.applied_at);
    }
    let report = supervisor::pass_on(&resident, &checkout, "fixture", 1, now)
        .await
        .unwrap();
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 1);
    (fixture, report, [original, successor, other])
}

/// A MOVED REQUEST KEEPS ITS PLACE AND RUNS ONCE (design ba7d80d1, backlog
/// 7fe00359). The successor was accepted last and takes the one bay from
/// the request accepted between; the original, read still open though the
/// move's last write is made, launches nothing and counts ahead of nobody,
/// and its packet says where it went.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_request_launches_once_at_the_place_it_was_accepted() {
    let (fixture, report, [original, successor, other]) =
        a_pass_over_a_moved_request(true, chrono::Duration::zero(), None).await;
    assert_eq!(
        report.launched,
        std::slice::from_ref(&successor),
        "{report:?}"
    );
    assert_eq!(report.waiting.len(), 1, "{report:?}");
    assert_eq!(report.waiting[0]["packet"], json!(other));
    assert_eq!(report.waiting[0]["position"], json!(1), "{report:?}");
    let kept = fixture.metadata().await;
    let why = kept[crate::gate::QUEUE_RETAINED]["reason"]
        .as_str()
        .unwrap_or_default();
    assert!(
        why.contains("moved from w-1 to w-4") && why.contains(&successor),
        "{kept}"
    );
    assert!(kept.get(attempt::KEY).is_none(), "{original} was sent");
}

/// ONE BRANCH NEVER RUNS TWICE. While the original's record does not say
/// it was withdrawn for this successor, the original launches and the
/// successor does not, whatever place it claims.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_successor_waits_until_its_original_is_withdrawn_for_it() {
    let (_fixture, report, [original, successor, _]) =
        a_pass_over_a_moved_request(false, chrono::Duration::zero(), None).await;
    assert_eq!(
        report.launched,
        std::slice::from_ref(&original),
        "{report:?}"
    );
    assert!(
        report.retained.iter().any(|kept| {
            kept["packet"] == json!(successor)
                && kept["reason"]
                    .as_str()
                    .is_some_and(|why| why.contains("does not record its withdrawal"))
        }),
        "{report:?}"
    );
}

/// The place inherited is the one the original's own receipt gives, even
/// when both records agree on an older one: the next request goes first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inherited_place_is_held_to_the_originals_own_receipt() {
    let (_fixture, report, [_, successor, other]) =
        a_pass_over_a_moved_request(true, chrono::Duration::hours(1), None).await;
    assert_eq!(report.launched, [other], "{report:?}");
    assert!(
        report.retained.iter().any(|kept| {
            kept["packet"] == json!(successor)
                && kept["reason"]
                    .as_str()
                    .is_some_and(|why| why.contains("inherits a place at"))
        }),
        "{report:?}"
    );
}

/// THE TIE IS THE ORIGINAL'S (review 2504a449 F1). Two requests accepted
/// at one instant and one bay: the moved one launches first only if its
/// original's id sorts first, wherever its successor's id sorts, and the
/// successor is what is launched and reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_request_keeps_its_side_of_a_tie() {
    for (own, peer, ahead) in [(1, 2, true), (u128::MAX - 1, u128::MAX - 2, false)] {
        let ids = [own, peer].map(Uuid::from_u128);
        let (_fixture, report, [_, successor, other]) =
            a_pass_over_a_moved_request(true, chrono::Duration::zero(), Some(ids)).await;
        assert_eq!(successor > other, ahead, "its own id sorts the other way");
        let [first, second] = if ahead {
            [successor, other]
        } else {
            [other, successor]
        };
        assert_eq!(report.launched, [first], "{report:?}");
        assert_eq!(report.waiting.len(), 1, "{report:?}");
        assert_eq!(report.waiting[0]["packet"], json!(second), "{report:?}");
        assert_eq!(report.waiting[0]["position"], json!(1), "{report:?}");
    }
}

/// A gate request under a source run, accepted from its builder, and the
/// successor packet design ba7d80d1 derives for it, prepared but not yet
/// submitted (backlog 7fe00359).
struct MovedUnderARun {
    fixture: Fixture,
    run: String,
    parent: String,
    client: crate::machine_http::MachineClient,
    /// The original's accepted source, less what a submission makes itself.
    source: Value,
    moved: boss_jobs::gate_move::HostMove,
    intent: LaunchIntent,
}

impl MovedUnderARun {
    async fn new() -> Self {
        use boss_core::job::{JobId, StepId};
        use boss_jobs::gate_move;
        let fixture = Fixture::new().await;
        let (run, parent) = fixture.source_claim("").await;
        let first = JobId::from_uuid(Uuid::parse_str(&fixture.input.packet).unwrap());
        let mut next = fixture.repo.get_job(&first).await.unwrap().unwrap();
        next.id = JobId::from_uuid(gate_move::successor_of(*first.inner().as_uuid()));
        fixture.repo.create_job(&next).await.unwrap();
        for mut step in fixture.repo.list_steps(&first).await.unwrap() {
            step.id = StepId::new();
            step.job_id = next.id;
            fixture.repo.add_step(&step).await.unwrap();
        }
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let builder = qualification_doors(&client, &fixture.input);
        let mut intents = Vec::new();
        for packet in [first.to_string(), next.id.to_string()] {
            renew_on(&builder, &packet, chrono::Utc::now())
                .await
                .unwrap();
            let manifest = fixture_manifest(&packet, "");
            let (intent, _) = prepare_on(
                &builder,
                &packet,
                "fixture",
                FIXTURE_HEAD,
                "full",
                &manifest,
            )
            .await
            .unwrap();
            intents.push(intent);
        }
        let accepted = submission::submit_on(
            &builder,
            &intents[0],
            &json!({"agent_run":run,"hold":"waits for its review"}),
        )
        .await
        .unwrap();
        let mut source = accepted.job.metadata[model::SUBMISSION]["source"].clone();
        for made in [
            "gate_source_claim",
            "gate_source_reads",
            "gate_queue_policy",
        ] {
            source.as_object_mut().unwrap().remove(made);
        }
        let moved = gate_move::HostMove::of(&accepted.job, &accepted, "w-1", "w-4").unwrap();
        Self {
            run,
            parent,
            client,
            source,
            moved,
            intent: intents.remove(1),
            fixture,
        }
    }

    fn resident(&self) -> Doors<'_> {
        let mut input = self.fixture.input.clone();
        input.operation = "supervise".into();
        qualification_doors(&self.client, &input)
    }

    /// The original's guarded negative claim, in favour of `moved`.
    async fn withdraw(&self) {
        let mut receipt = withdrawal_receipt("moved to w-4", None);
        receipt[boss_jobs::gate_move::MOVED_TO] = json!(self.moved);
        let original = self.moved.from.to_string();
        settlement::claim_on(
            &self.resident(),
            &original,
            "fixture",
            &receipt,
            chrono::Utc::now(),
        )
        .await
        .unwrap();
    }

    /// The successor's submission by the resident: the original's source
    /// and the move, with `change` over both.
    async fn submit(&self, change: Value) -> Result<Receipt> {
        self.submit_as(&self.resident(), change).await
    }
    async fn submit_as(&self, doors: &Doors<'_>, change: Value) -> Result<Receipt> {
        let mut patch = self.source.clone();
        patch[boss_jobs::gate_move::KEY] = json!(self.moved);
        for (key, value) in change.as_object().unwrap() {
            patch[key] = value.clone();
        }
        submission::submit_on(doors, &self.intent, &patch).await
    }

    async fn close(&self, id: &str) {
        let id = boss_core::job::JobId::from_uuid(Uuid::parse_str(id).unwrap());
        let mut row = self.fixture.repo.get_job(&id).await.unwrap().unwrap();
        row.status = boss_core::job::JobStatus::Closed;
        self.fixture.repo.update_job(&row).await.unwrap();
    }

    async fn successor(&self) -> Value {
        read_on(&self.resident(), &self.moved.to.to_string())
            .await
            .unwrap()
    }
}

/// A MOVED REQUEST CARRIES ITS ORIGINAL'S SOURCE CLAIM (backlog 7fe00359).
/// The run made one claim and bound one gate, the original. The successor
/// holds that same claim, the binding still names the original and is
/// written once, and the successor launches, before its original's close
/// and after it. The original never does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_request_launches_under_its_originals_source_claim() {
    for closed in [false, true] {
        let moved = MovedUnderARun::new().await;
        let binding = moved.fixture.native.binding_commands.lock().await.clone();
        moved.withdraw().await;
        moved.submit(json!({})).await.unwrap();
        let of = |row: &Value| row[model::SUBMISSION]["source"]["gate_source_claim"].clone();
        let claim = of(&moved.fixture.metadata().await);
        assert_eq!(claim["run"], json!(moved.run));
        assert_eq!(of(&moved.successor().await["metadata"]), claim);
        assert_eq!(
            *moved.fixture.native.binding_commands.lock().await,
            binding,
            "a move writes no second binding"
        );
        let run = read_on(&moved.resident(), &moved.run).await.unwrap();
        assert_eq!(
            run["metadata"][source_claim::GATE_REQUEST]["gate_run"],
            json!(moved.moved.from)
        );
        if closed {
            moved.close(&moved.moved.from.to_string()).await;
        }
        let now = chrono::Utc::now();
        let from = moved.moved.from.to_string();
        assert!(
            submission::launch_on(&moved.resident(), &from, now)
                .await
                .is_err()
        );
        let to = moved.moved.to.to_string();
        submission::launch_on(&moved.resident(), &to, now)
            .await
            .unwrap();
        assert_eq!(moved.fixture.native.accepted.load(Ordering::SeqCst), 1);
    }
}

/// THE CLAIM GOES ONLY THROUGH THE RECORDED MOVE. Each case is one fact
/// short of it: the second request of the run is refused at acceptance,
/// writes no submission, and nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_source_claim_is_carried_only_by_the_recorded_move_of_the_same_request() {
    use boss_jobs::gate_move::{HostMove, KEY};
    for (case, why) in [
        ("not withdrawn", "does not record its withdrawal"),
        (
            "its builder",
            "only automation:train-conductor moves a request",
        ),
        // Judged as any request is, on who holds the run: this fixture
        // serves no registry that could name the conductor its holder.
        ("no move named", "/api/agents"),
        ("another host", "does not record its withdrawal"),
        ("another acceptance", "was accepted at"),
        ("a dropped hold", "`hold`"),
        ("another worktree", "`worktree`"),
        ("a park intent", "`park_summary`"),
        ("another head", "another head, mode or namespace"),
        ("another mode", "another head, mode or namespace"),
        ("a run bound elsewhere", "is bound to gate"),
        ("a closed run", "is not the exact open agent-run"),
        (
            "a closed parent",
            "original source parent is no longer open",
        ),
    ] {
        let mut moved = MovedUnderARun::new().await;
        if case != "not withdrawn" && case != "another acceptance" {
            moved.withdraw().await;
        }
        let mut change = json!({});
        match case {
            "no move named" => change[KEY] = Value::Null,
            "another host" => {
                let to_node = "w-9".to_string();
                change[KEY] = json!(HostMove {
                    to_node,
                    ..moved.moved.clone()
                });
            }
            "another acceptance" => {
                moved.moved.accepted_at -= chrono::Duration::hours(1);
                moved.withdraw().await;
            }
            "a dropped hold" => change["hold"] = Value::Null,
            "another worktree" => change["worktree"] = json!("elsewhere"),
            "a park intent" => change["park_summary"] = json!("not asked for"),
            "another head" => moved.intent.head = "2".repeat(40),
            "another mode" => moved.intent.mode = "--auto".into(),
            "a run bound elsewhere" => moved
                .fixture
                .native
                .binding_list_fault
                .store(2, Ordering::SeqCst),
            "a closed run" => moved.close(&moved.run).await,
            "a closed parent" => moved.close(&moved.parent).await,
            _ => {}
        }
        let refused = if case == "its builder" {
            let builder = qualification_doors(&moved.client, &moved.fixture.input);
            moved.submit_as(&builder, change).await
        } else {
            moved.submit(change).await
        };
        let error = format!("{:#}", refused.expect_err(case));
        assert!(error.contains(why), "{case}: {error}");
        let row = moved.successor().await;
        assert!(row["metadata"].get(model::SUBMISSION).is_none(), "{case}");
        assert_eq!(
            moved.fixture.native.accepted.load(Ordering::SeqCst),
            0,
            "{case}"
        );
    }
}

/// THE SEND JUDGES IT AGAIN, as it judges every claim: a run that ended or
/// a parent that closed after the move, and a successor that no longer
/// names its original's run or claim, launch nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_requests_claim_is_judged_again_at_the_send() {
    for (case, why) in [
        ("a closed run", "is not the exact open agent-run"),
        (
            "a closed parent",
            "original source parent is no longer open",
        ),
        ("no run", "`agent_run`"),
        ("another claim", "source claim is not its original's"),
    ] {
        let moved = MovedUnderARun::new().await;
        moved.withdraw().await;
        // With no run named there is no claim to judge at acceptance.
        let change = match case {
            "no run" => json!({"agent_run": null}),
            _ => json!({}),
        };
        moved.submit(change).await.unwrap();
        match case {
            "a closed run" => moved.close(&moved.run).await,
            "a closed parent" => moved.close(&moved.parent).await,
            _ => {}
        }
        let to = moved.moved.to.to_string();
        let error = if case == "another claim" {
            let (mut accepted, _) = submission::original_on(&moved.resident(), &to)
                .await
                .unwrap();
            accepted.source["gate_source_claim"]["holder"] = json!("agent-other");
            source_claim::verify_on(&moved.resident(), &accepted, &mut vec![])
                .await
                .unwrap_err()
        } else {
            submission::launch_on(&moved.resident(), &to, chrono::Utc::now())
                .await
                .unwrap_err()
        };
        let error = format!("{error:#}");
        assert!(error.contains(why), "{case}: {error}");
        assert_eq!(
            moved.fixture.native.accepted.load(Ordering::SeqCst),
            0,
            "{case}"
        );
    }
}

/// A REQUEST MOVES ONCE. A successor of a successor is refused, though its
/// own original records the withdrawal in its favour.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_is_not_carried_through_a_second_move() {
    use boss_jobs::gate_move;
    let mut moved = MovedUnderARun::new().await;
    moved.withdraw().await;
    let receipt = moved.submit(json!({})).await.unwrap();
    moved.moved = gate_move::HostMove {
        from: moved.moved.to,
        to: gate_move::successor_of(moved.moved.to),
        from_node: "w-4".into(),
        to_node: "w-1".into(),
        accepted_at: receipt.applied_at,
        ..moved.moved
    };
    moved.withdraw().await;
    let to = moved.moved.from.to_string();
    let (mut again, _) = submission::original_on(&moved.resident(), &to)
        .await
        .unwrap();
    again.intent.packet = moved.moved.to.to_string();
    again.source[gate_move::KEY] = json!(moved.moved);
    let error = source_claim::verify_on(&moved.resident(), &again, &mut vec![])
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("moves once"), "{error:#}");
}

fn runner_manifest(fixture: &Fixture) -> PathBuf {
    let path = fixture._files.path().join("conductor-gate-runner.yaml");
    let source = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../infra/gate-runner/gate-runner.yaml"),
    )
    .unwrap()
    .replace("namespace: boss-dev", "namespace: fixture");
    std::fs::write(&path, source).unwrap();
    path
}

fn conductor<'a>(client: &'a crate::machine_http::MachineClient, input: &Input) -> Doors<'a> {
    let mut input = input.clone();
    input.operation = "supervise".into();
    qualification_doors(client, &input)
}

/// `boss gate --ask` through the actual verb, by a process whose cluster
/// credentials name nothing: every native read it made would fail. The
/// conductor renders the Job from its own manifest, never the filer's tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gate_is_asked_for_without_a_cluster_and_the_conductor_renders_it() {
    let fixture = Fixture::configured(None, true).await;
    let mut input = fixture.ordinary_input("ordinary-ask");
    input.kubeconfig = "/nonexistent/kubeconfig".into();
    let theirs = std::fs::read_to_string(input.manifest.as_ref().unwrap()).unwrap();
    std::fs::write(
        input.manifest.as_ref().unwrap(),
        theirs.replace("image: ", "image: unreviewed.invalid/"),
    )
    .unwrap();
    let mut filer = fixture.spawn_input("ask", &input);
    fixture.started(&mut filer, "ask").await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let doors = conductor(&client, &fixture.input);
    let manifest = runner_manifest(&fixture);
    let now = model::instant("2026-10-15T13:00:00Z").unwrap();
    let took = tokio::time::timeout(WORKER_BACKSTOP, async {
        loop {
            let answer = asked::pass(&doors, "fixture", &manifest, now).await;
            assert_eq!(answer["refused"], json!([]), "{answer}");
            if let Some(packet) = answer["submitted"][0].as_str() {
                return packet.to_owned();
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    });
    let packet = took.await.expect("the filer asks");
    assert!(
        fixture.finish(filer, "ask").await,
        "the filer sees its gate submitted and ends"
    );
    let (submission, _) = submission::original_on(&doors, &packet).await.unwrap();
    assert_eq!(submission.submitted_by, identity::CONDUCTOR);
    assert_eq!(submission.source[asked::KEY]["requested_by"], "agent-test");
    assert_eq!(
        submission.source["gate_queue_selection"], "resident-default",
        "what the filer selected"
    );
    let bytes = request_bytes(&doors, &submission.intent).await.unwrap();
    let job = String::from_utf8(bytes).unwrap();
    assert!(!job.contains("unreviewed.invalid"), "{job}");
    let job: Value = serde_json::from_str(&job).unwrap();
    let executor = gate_executor(&job).unwrap();
    let environment = job.pointer(&executor).unwrap()["env"].as_array().unwrap();
    let branch = environment
        .iter()
        .find(|entry| entry["name"] == "GATE_BRANCH")
        .unwrap();
    assert_eq!(branch["value"], submission.source["branch"]);
    assert_eq!(fixture.native.accepted.load(Ordering::SeqCst), 0);
    let again = asked::pass(&doors, "fixture", &manifest, now).await;
    assert_eq!(again["submitted"], json!([]), "one request, one submission");
}

/// The claim behind an asked gate is its requester's, bound to this one
/// gate, and stands at the send although the conductor submitted it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_asked_gate_rests_on_its_requesters_own_run() {
    let fixture = Fixture::new().await;
    let (run, parent) = fixture.source_claim("").await;
    let client =
        crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
            .unwrap();
    let packet = fixture.input.packet.clone();
    let fields = json!({"agent_run": run, "hold": "waits for its review"});
    let mut stranger = qualification_doors(&client, &fixture.input);
    stranger.caller = Some(identity::Caller {
        id: "agent-other".into(),
        source: identity::Source::Env,
    });
    let error = asked::ask_on(&stranger, &packet, FIXTURE_HEAD, "full", &fields)
        .await
        .unwrap_err();
    // Judged on who holds the run: this fixture serves no registry that
    // could name another actor its holder.
    assert!(format!("{error:#}").contains("/api/agents"), "{error:#}");
    assert!(fixture.metadata().await.get(asked::KEY).is_none());

    let doors = qualification_doors(&client, &fixture.input);
    asked::ask_on(&doors, &packet, FIXTURE_HEAD, "full", &fields)
        .await
        .unwrap();
    let conductor = conductor(&client, &fixture.input);
    let now = chrono::Utc::now();
    let manifest = runner_manifest(&fixture);
    let answer = asked::pass(&conductor, "fixture", &manifest, now).await;
    assert_eq!(answer["submitted"], json!([packet]), "{answer}");
    let (submission, _) = submission::original_on(&conductor, &packet).await.unwrap();
    assert_eq!(submission.source["gate_source_claim"]["run"], json!(run));
    assert_eq!(
        submission.source["gate_source_claim"]["packet"],
        json!(parent)
    );
    source_claim::verify_on(&conductor, &submission, &mut Vec::new())
        .await
        .expect("the requester's claim stands at the send");
    let mut other = submission.clone();
    other.source[asked::KEY]["requested_by"] = json!("different-worker");
    source_claim::verify_on(&conductor, &other, &mut Vec::new())
        .await
        .expect_err("another actor's name carries no claim to this run");
}

/// WHAT THE CONDUCTOR WILL NOT SUBMIT. It holds the cluster key, so a row
/// only somebody wrote is not a request: the receipt must show the named
/// actor asked for exactly what stands on the packet. The reason is kept
/// there, and written once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_conductor_submits_only_what_a_receipt_shows_was_asked_for() {
    for (case, reason) in [
        ("a request nobody made", "no receipt of agent-test"),
        ("another actor named", "no receipt of agent-other"),
        ("another mode", "not the one its receipt retains"),
        ("the hold taken off", "`hold` changed"),
        ("the head moved", "another branch or head"),
        ("a run it did not name", "`agent_run` changed"),
    ] {
        let fixture = Fixture::new().await;
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let packet = fixture.input.packet.clone();
        let doors = qualification_doors(&client, &fixture.input);
        let mut change = if case == "a request nobody made" {
            json!({(asked::KEY): {"contract_version": 1, "command": Uuid::new_v4(),
                "requested_by": "agent-test", "branch": "fixture", "head": FIXTURE_HEAD,
                "mode": "full", "facts": {}}})
        } else {
            let hold = json!({"hold": "waits for its review"});
            asked::ask_on(&doors, &packet, FIXTURE_HEAD, "full", &hold)
                .await
                .unwrap();
            json!({(asked::KEY): fixture.metadata().await[asked::KEY]})
        };
        match case {
            "another actor named" => change[asked::KEY]["requested_by"] = json!("agent-other"),
            "another mode" => change[asked::KEY]["mode"] = json!("-p boss-core"),
            "the hold taken off" => change = json!({"hold": null}),
            "the head moved" => change = json!({"sha": "f".repeat(40)}),
            "a run it did not name" => change = json!({"agent_run": Uuid::new_v4()}),
            _ => {}
        }
        let path = format!("/api/jobs/{packet}/metadata");
        api(&doors, reqwest::Method::PATCH, &path, Some(change))
            .await
            .unwrap();
        let conductor = conductor(&client, &fixture.input);
        let manifest = runner_manifest(&fixture);
        let now = chrono::Utc::now();
        let answer = asked::pass(&conductor, "fixture", &manifest, now).await;
        assert_eq!(answer["submitted"], json!([]), "{case}: {answer}");
        let kept = fixture.metadata().await;
        let why = kept[asked::REFUSED]["reason"].as_str().unwrap_or_default();
        assert!(why.contains(reason), "{case}: {why}");
        assert!(kept.get(model::SUBMISSION).is_none(), "{case}");
        let later = now + chrono::Duration::minutes(5);
        asked::pass(&conductor, "fixture", &manifest, later).await;
        assert_eq!(
            fixture.metadata().await[asked::REFUSED],
            kept[asked::REFUSED],
            "{case}: the same reason is written once"
        );
        let waited = asked::answered_on(
            &doors,
            &packet,
            std::time::Duration::ZERO,
            std::time::Duration::ZERO,
        )
        .await
        .unwrap();
        assert!(waited.is_none(), "{case}: the request stands");
    }
}

/// WHAT A REQUEST WRITTEN BY HAND CANNOT ADD. `ask_on` runs in the asker's
/// own process, so its checks bind only an honest asker: the same command
/// sent straight to the jobs API gets a receipt too, and here it is genuine
/// in every case. The conductor still refuses what no operator may ask for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_written_by_hand_adds_nothing_an_operator_may_not_ask() {
    let quoted = "fixture\"\n            - name: ADDED\n              value: \"1";
    for (case, branch, facts, extra, reason) in [
        (
            "the conductor's own relaunch",
            "fixture",
            json!({}),
            json!({(boss_jobs::lost_gate::RELAUNCH_OF): Uuid::new_v4()}),
            "machine provenance relaunch_of",
        ),
        (
            "a relaunch among its facts",
            "fixture",
            json!({(boss_jobs::lost_gate::RELAUNCH_OF): Uuid::new_v4()}),
            json!({}),
            "invalid operator submission fact: relaunch_of",
        ),
        (
            "a queue policy of its own",
            "fixture",
            json!({"gate_queue_policy": {}}),
            json!({}),
            "invalid operator submission fact: gate_queue_policy",
        ),
        (
            "a branch that writes manifest text",
            quoted,
            json!({}),
            json!({"branch": quoted}),
            "invalid Git branch",
        ),
    ] {
        let fixture = Fixture::new().await;
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let packet = fixture.input.packet.clone();
        let doors = qualification_doors(&client, &fixture.input);
        let id = Uuid::new_v4();
        let mut patch = extra.as_object().unwrap().clone();
        patch.insert(
            asked::KEY.into(),
            json!({"contract_version": 1, "command": id, "requested_by": "agent-test",
                "branch": branch, "head": FIXTURE_HEAD, "mode": "full", "facts": facts}),
        );
        let command = Command {
            contract_version: 2,
            idempotency_key: id,
            expected: submission::expectations(&fixture.metadata().await, patch.keys().cloned()),
            patch,
            immutable_keys: vec![],
            expected_step: None,
            guarded_keys: vec![],
        };
        let receipt = apply_on(&doors, &packet, &command).await.unwrap();
        assert_eq!(receipt.actor, "agent-test", "{case}: a genuine receipt");

        let conductor = conductor(&client, &fixture.input);
        let manifest = runner_manifest(&fixture);
        let answer = asked::pass(&conductor, "fixture", &manifest, chrono::Utc::now()).await;
        assert_eq!(answer["submitted"], json!([]), "{case}: {answer}");
        let kept = fixture.metadata().await;
        let why = kept[asked::REFUSED]["reason"].as_str().unwrap_or_default();
        assert!(why.contains(reason), "{case}: {why}");
        assert!(kept.get(model::SUBMISSION).is_none(), "{case}");
    }
}
