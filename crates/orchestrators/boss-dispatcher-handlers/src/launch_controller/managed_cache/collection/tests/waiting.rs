//! A collector asks as soon as its container runs, and its plan can only be
//! written once the broker has seen that Pod Running, so the first ask can
//! come before the plan (68e53553 S4). These pin what is answered then, to
//! whom, and that the answer leaves nothing behind.
use super::tests::{endpoint_fixture, request};
use super::*;
use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, unlinkat};
use serde_json::json;
use std::{collections::BTreeMap, io::Write, os::fd::AsRawFd, path::Path};
use tower::ServiceExt;

const HIDDEN: &str = "not-yet";

fn plan_name(identity: &Identity) -> String {
    format!("collection-{}.json", identity.run)
}
/// The endpoint as it stands between the collector's CREATE and its plan.
fn before_the_plan() -> (Arc<Endpoint>, String, Identity, std::path::PathBuf) {
    let made = endpoint_fixture();
    moved(&made.0, &plan_name(&made.2), HIDDEN);
    made
}
/// A rename, which is how a written plan appears: whole or not there.
fn moved(endpoint: &Endpoint, from: &str, to: &str) {
    endpoint
        .records
        .in_directory(|directory| {
            renameat(directory, from, directory, to).unwrap();
            Ok(())
        })
        .unwrap();
}
fn put(endpoint: &Endpoint, name: &str, bytes: &[u8], mode: u32) {
    endpoint
        .records
        .in_directory(|directory| {
            let _ = unlinkat(directory, name, AtFlags::empty());
            let mut file = std::fs::File::from(
                openat(
                    directory,
                    name,
                    OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
                    // mode-bits-ok: private synthetic broker fixture, never executable
                    Mode::from_bits_truncate(mode),
                )
                .unwrap(),
            );
            file.write_all(bytes).unwrap();
            Ok(())
        })
        .unwrap();
}
/// Every name and byte of the records directory and the login's store.
fn kept(endpoint: &Endpoint, store: &Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
    let files = |path: &Path| -> Vec<_> {
        std::fs::read_dir(path)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (path.clone(), std::fs::read(path).unwrap_or_default())
            })
            .collect()
    };
    let mut all: BTreeMap<_, _> = files(store).into_iter().collect();
    endpoint
        .records
        .in_directory(|directory| {
            for (path, bytes) in files(Path::new(&format!(
                "/proc/self/fd/{}",
                directory.as_raw_fd()
            ))) {
                all.insert(Path::new("records").join(path.file_name().unwrap()), bytes);
            }
            Ok(())
        })
        .unwrap();
    all
}
async fn answer(
    endpoint: &Arc<Endpoint>,
    asked: axum::http::Request<axum::body::Body>,
) -> (u16, Value) {
    let response = router(Some(endpoint.clone())).oneshot(asked).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}
fn said(identity: &Identity, status: &str) -> Value {
    json!({"schema":1,"run":identity.run,"nonce":identity.nonce,"pod_uid":identity.pod_uid,
        "workspace_uid":identity.workspace_uid,"status":status})
}
fn refusal() -> (u16, Value) {
    (403, json!({"schema":1,"status":"refused"}))
}

/// Any read of the registry or the cluster is counted.
struct Counted(
    Arc<dyn scope::Metadata>,
    Arc<std::sync::atomic::AtomicUsize>,
);
#[async_trait::async_trait]
impl scope::Metadata for Counted {
    async fn run(&self, id: uuid::Uuid) -> Result<Value, CacheError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.run(id).await
    }
    async fn credential(&self, id: &str) -> Result<Value, CacheError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.credential(id).await
    }
    async fn native(&self, r: scope::Resource, n: &str) -> Result<Value, CacheError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.native(r, n).await
    }
}

#[tokio::test]
async fn a_collector_that_asks_before_its_plan_is_told_so_and_nothing_is_spent() {
    let (mut endpoint, token, identity, store) = before_the_plan();
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let inner = endpoint.metadata.clone();
    Arc::get_mut(&mut endpoint).unwrap().metadata = Arc::new(Counted(inner, reads.clone()));
    let before = kept(&endpoint, &store);
    let ask = || request(&token, &identity, "authorize", axum::body::Body::empty());
    for _ in 0..3 {
        assert_eq!(
            answer(&endpoint, ask()).await,
            (200, said(&identity, "plan-not-written"))
        );
    }
    assert_eq!(kept(&endpoint, &store), before);
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);

    // The plan appears, and the same collector is authorized and collected
    // once, as if it had asked only now.
    moved(&endpoint, HIDDEN, &plan_name(&identity));
    assert_eq!(
        answer(&endpoint, ask()).await,
        (200, said(&identity, "authorized"))
    );
    let body = || axum::body::Body::from("synthetic private cache");
    let (status, receipt) = answer(&endpoint, request(&token, &identity, "collect", body())).await;
    assert_eq!((status, &receipt["status"]), (200, &json!("retained")));
    // Once it is spent, a plan that is gone again never reads as "not yet".
    moved(&endpoint, &plan_name(&identity), HIDDEN);
    assert_eq!(answer(&endpoint, ask()).await, refusal());
}

#[tokio::test]
async fn only_the_runs_own_collector_is_told_its_plan_is_not_written() {
    for fault in [
        "forged",
        "nonce",
        "pod",
        "workspace",
        "collect",
        "empty-collect",
        "body",
        "quarantined",
        "spent",
        "no-record",
        "unprotected-record",
    ] {
        let (endpoint, token, identity, store) = before_the_plan();
        let mut named = identity.clone();
        let (mut bearer, mut phase, mut body) = (token.as_str(), "authorize", "");
        let record = format!("{}.json", identity.run);
        match fault {
            "forged" => bearer = "synthetic.forged.bearer",
            "nonce" => named.nonce = uuid::Uuid::new_v4(),
            "pod" => named.pod_uid = uuid::Uuid::new_v4(),
            "workspace" => named.workspace_uid = "another".into(),
            "collect" => (phase, body) = ("collect", "synthetic private cache"),
            "empty-collect" => phase = "collect",
            "body" => body = "x",
            "quarantined" => {
                let path = store.join("state.json");
                let super::super::State::Leased(lease) =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
                else {
                    panic!("the fixture leases its login")
                };
                std::fs::write(
                    path,
                    serde_json::to_vec(&super::super::State::Quarantined(lease)).unwrap(),
                )
                .unwrap();
            }
            "spent" => std::fs::write(
                store.join(format!("upload-{}-intent.private", identity.nonce)),
                b"{}",
            )
            .unwrap(),
            "no-record" => moved(&endpoint, &record, "gone"),
            "unprotected-record" => {
                let bytes = kept(&endpoint, &store)
                    .remove(&Path::new("records").join(&record))
                    .unwrap();
                let mut value: Value = serde_json::from_slice(&bytes).unwrap();
                value["prompt_sha256"] = json!("not-a-sha256");
                put(
                    &endpoint,
                    &record,
                    &serde_json::to_vec(&value).unwrap(),
                    0o600,
                );
            }
            _ => unreachable!(),
        }
        let before = kept(&endpoint, &store);
        let asked = request(
            bearer,
            &named,
            phase,
            if body.is_empty() {
                axum::body::Body::empty()
            } else {
                axum::body::Body::from(body)
            },
        );
        assert_eq!(answer(&endpoint, asked).await, refusal(), "{fault}");
        assert_eq!(kept(&endpoint, &store), before, "{fault}");
    }
}

#[tokio::test]
async fn a_plan_that_is_there_but_cannot_be_read_is_refused_and_never_awaited() {
    for fault in ["mode", "garbage", "empty", "dangling", "directory"] {
        let (endpoint, token, identity, store) = before_the_plan();
        let name = plan_name(&identity);
        match fault {
            "mode" => put(&endpoint, &name, b"{}", 0o400),
            "garbage" => put(&endpoint, &name, b"{", 0o600),
            "empty" => put(&endpoint, &name, b"", 0o600),
            _ => endpoint
                .records
                .in_directory(|directory| {
                    if fault == "dangling" {
                        rustix::fs::symlinkat("nowhere", directory, &name).unwrap();
                    } else {
                        // mode-bits-ok: private synthetic broker directory, never executable
                        rustix::fs::mkdirat(directory, &name, Mode::from_bits_truncate(0o700))
                            .unwrap();
                    }
                    Ok(())
                })
                .unwrap(),
        }
        let before = kept(&endpoint, &store);
        let asked = request(&token, &identity, "authorize", axum::body::Body::empty());
        assert_eq!(answer(&endpoint, asked).await, refusal(), "{fault}");
        assert_eq!(kept(&endpoint, &store), before, "{fault}");
    }
}
