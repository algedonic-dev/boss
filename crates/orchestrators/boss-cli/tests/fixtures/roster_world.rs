use boss_core::{port::EventBus, publisher::DomainPublisher};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

#[derive(Default)]
pub(crate) struct ResponseFence {
    pub(crate) entered: AtomicBool,
    pub(crate) status: AtomicU16,
    pub(crate) release: tokio::sync::Notify,
}

const NATIVE: &str = include_str!("native-roster.jsonl");
pub(crate) struct World {
    pub(crate) root: tempfile::TempDir,
    pub(crate) jobs: Arc<InMemoryJobs>,
    pub(crate) base: String,
    server: tokio::task::JoinHandle<()>,
}

// Exercise Q7 admission through its real port: the responsible human
// owns the packet, while the signed agent performs the capture.
struct HumanRoster;

#[async_trait::async_trait]
impl boss_jobs::owner_resolution::RosterLookup for HumanRoster {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        Ok(if role == "platform-admin" {
            vec!["emp-david".to_string()]
        } else {
            vec![]
        })
    }

    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == "emp-david")
    }
}
impl Drop for World {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl World {
    pub(crate) async fn new_with_fence(
        allow: bool,
        mode: &'static str,
        fence: Option<Arc<ResponseFence>>,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("fixture-token")).unwrap();
        std::fs::write(
            root.path().join("fixture-token/current"),
            "synthetic-roster-fixture",
        )
        .unwrap();
        std::fs::write(root.path().join("native.jsonl"), NATIVE).unwrap();
        let jobs = Arc::new(InMemoryJobs::new());
        let workflows = Arc::new(InMemoryWorkflows::for_fixture());
        let spec = boss_jobs::seed_loader::load_workflows(
            boss_testing::repo_root().join("infra/platform/workflows"),
        )
        .unwrap()
        .into_iter()
        .find(|s| s.kind == "runtime-roster-capture")
        .unwrap();
        workflows.seed(spec).unwrap();
        let policy: Arc<dyn PolicyClient> = if allow {
            Arc::new(
                FakePolicyClient::builder()
                    .allow(
                        "platform-admin",
                        Action::Create,
                        Resource::job(),
                        Scope::All,
                    )
                    .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
                    .allow(
                        "platform-admin",
                        Action::Update,
                        Resource::step(),
                        Scope::All,
                    )
                    .build(),
            )
        } else {
            Arc::new(FakePolicyClient::builder().build())
        };
        let bus = boss_testing::RecordingEventBus::new();
        let dynbus: Arc<dyn EventBus> = bus.clone();
        let state = JobsApiState {
            kind_registry: Some(workflows as Arc<dyn WorkflowRegistry>),
            roster: (mode == "human-owner").then(|| {
                Arc::new(HumanRoster) as Arc<dyn boss_jobs::owner_resolution::RosterLookup>
            }),
            ..JobsApiState::minimal(
                jobs.clone(),
                bus,
                DomainPublisher::new(dynbus, "jobs"),
                policy,
                Arc::new(boss_clock_client::WallClockClient),
            )
        };
        let response_fence = fence.clone();
        let app = router(state).layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let fence = response_fence.clone();
                async move {
                    let post =
                        req.method() == axum::http::Method::POST && req.uri().path() == "/api/jobs";
                    let patch = req.method() == axum::http::Method::PATCH;
                    let read = req.method() == axum::http::Method::GET;
                    let mut response = next.run(req).await;
                    if mode == "silent-write" && patch {
                        *response.body_mut() = axum::body::Body::empty();
                        *response.status_mut() = axum::http::StatusCode::OK;
                    }
                    if mode == "wrong-readback" && read {
                        *response.body_mut() = axum::body::Body::from("{\"id\":\"other\"}");
                    }
                    if post && let Some(fence) = fence {
                        fence
                            .status
                            .store(response.status().as_u16(), Ordering::SeqCst);
                        fence.entered.store(true, Ordering::SeqCst);
                        fence.release.notified().await;
                    }
                    response
                }
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            root,
            jobs,
            base,
            server,
        }
    }
}
