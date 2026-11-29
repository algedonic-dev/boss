//! Backlog 9392ed15. `boss workflow publish` creates a draft and then
//! promotes it; when the promote failed (a 503 from the policy coverage
//! snapshot on 2026-11-03), the verb exited with ITS OWN draft still in
//! the registry. `POST /api/workflows/{kind}/publish` takes no body and
//! promotes whatever draft exists, so a stranded draft is armed: the
//! next publish by any road puts it live in place of the row meant
//! (a publish-to-github v16 draft sat stranded that way from
//! 2026-11-16). The verb's own retry refused it, too, sending the
//! operator to a discard that bumped the version.
//!
//! These drive the real executable against a stub registry that keeps
//! its own version list, so what is asserted is the registry the verb
//! leaves behind, not what it printed.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const KIND: &str = "stub-kind";

/// What the stub's publish does before it answers 503.
#[derive(Clone, Copy)]
enum Promote {
    /// Nothing: the draft stays a draft (the 2026-11-03 coverage 503).
    Not,
    /// Promotes the draft, then still answers 503 — a reply lost after
    /// the write committed. The draft is live and must not be touched.
    ThenFail,
    /// Leaves the draft a draft; the DELETE of it lands, and then the
    /// version list answers 503 — the cleanup happened and its
    /// confirmation was lost (review of car baa758b0, 2026-11-18).
    CleanupReadFails,
    /// Leaves the draft a draft; the DELETE answers 503 and removes
    /// nothing. Whether the row is still a draft is not the verb's to
    /// infer from a failed call.
    DeleteRefused,
    /// Leaves the draft a draft; the DELETE answers 204 and removes
    /// nothing, so the read-back finds it — the one case where the verb
    /// has READ that the draft is still armed.
    DeleteKeeps,
}

struct Registry {
    versions: Vec<Value>,
    requests: Vec<String>,
    deleted: bool,
}

fn row(version: i64, status: &str, title: &str) -> Value {
    json!({
        "kind": KIND, "version": version, "status": status, "label": "Stub",
        "owning_team": "platform",
        "steps": [{"slug": "a", "title": title, "kind": "task"}],
    })
}

fn answer(
    reg: &mut Registry,
    promote: Promote,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, String) {
    let base = format!("/api/workflows/{KIND}");
    let draft_at = reg.versions.iter().position(|v| v["status"] == "draft");
    match (method, path) {
        ("GET", p) if p == base => {
            let active = reg.versions.iter().find(|v| v["status"] == "active");
            (200, active.cloned().unwrap_or(Value::Null).to_string())
        }
        ("GET", p) if p == format!("{base}/versions") => match promote {
            Promote::CleanupReadFails if reg.deleted => (
                503,
                json!({"error": "version list unavailable"}).to_string(),
            ),
            _ => (200, Value::from(reg.versions.clone()).to_string()),
        },
        ("POST", "/api/workflows/_validate") => (200, json!({"problems": []}).to_string()),
        ("PUT", p) if p == base => {
            let mut spec: Value = serde_json::from_str(body).unwrap();
            let next = reg
                .versions
                .iter()
                .filter_map(|v| v["version"].as_i64())
                .max()
                .unwrap_or(0)
                + 1;
            spec["version"] = json!(next);
            spec["status"] = json!("draft");
            reg.versions.push(spec.clone());
            (200, spec.to_string())
        }
        ("POST", p) if p == format!("{base}/publish") => {
            if let (Promote::ThenFail, Some(i)) = (promote, draft_at) {
                for v in reg.versions.iter_mut().filter(|v| v["status"] == "active") {
                    v["status"] = json!("retired");
                }
                reg.versions[i]["status"] = json!("active");
            }
            (
                503,
                json!({"error": "coverage snapshot unavailable"}).to_string(),
            )
        }
        ("DELETE", p) if p.starts_with(&format!("{base}/versions/")) => {
            let n: i64 = p.rsplit('/').next().unwrap().parse().unwrap();
            match reg.versions.iter().position(|v| v["version"] == n) {
                _ if matches!(promote, Promote::DeleteRefused) => {
                    (503, json!({"error": "registry unavailable"}).to_string())
                }
                Some(i) if reg.versions[i]["status"] == "draft" => {
                    if !matches!(promote, Promote::DeleteKeeps) {
                        reg.versions.remove(i);
                        reg.deleted = true;
                    }
                    (204, String::new())
                }
                _ => (409, json!({"error": "not a draft"}).to_string()),
            }
        }
        _ => (
            404,
            json!({"error": "no such route in the stub"}).to_string(),
        ),
    }
}

fn serve(stream: &mut TcpStream, reg: &Mutex<Registry>, promote: Promote) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let mut raw = Vec::new();
    let mut buf = [0; 8192];
    let head_end = loop {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0, "the client closed before sending a request head");
        raw.extend_from_slice(&buf[..n]);
        if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let length = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    while raw.len() < head_end + length {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0, "the client closed mid-body");
        raw.extend_from_slice(&buf[..n]);
    }
    let body = String::from_utf8_lossy(&raw[head_end..head_end + length]).into_owned();
    let mut words = head.split_whitespace();
    let method = words.next().unwrap().to_string();
    let path = words.next().unwrap().split('?').next().unwrap().to_string();
    let (status, reply) = {
        let mut reg = reg.lock().unwrap();
        reg.requests.push(format!("{method} {path}"));
        answer(&mut reg, promote, &method, &path, &body)
    };
    let response = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

/// Run `boss workflow publish` once against a registry holding v1
/// active, and hand back the output plus the registry as it was left.
fn publish_against_stub(promote: Promote) -> (std::process::Output, Registry) {
    let root = boss_testing::scratch_dir("a-failed-publish-leaves-no-draft");
    let token_dir = root.join("fixture-token");
    std::fs::create_dir_all(&token_dir).unwrap();
    std::fs::write(token_dir.join("current"), "synthetic-fixture-credential").unwrap();
    let spec = root.join("spec.json");
    std::fs::write(
        &spec,
        json!({"kind": KIND, "label": "Stub", "steps": [{"slug": "a", "title": "New", "kind": "task"}]})
            .to_string(),
    )
    .unwrap();

    let reg = Arc::new(Mutex::new(Registry {
        versions: vec![row(1, "active", "Old")],
        requests: vec![],
        deleted: false,
    }));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let (shared, done) = (reg.clone(), stopped.clone());
    let server = std::thread::spawn(move || {
        while !done.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => serve(&mut stream, &shared, promote),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(e) => panic!("fixture listener: {e}"),
            }
        }
    });
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_boss"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &root)
        .env("BOSS_ACTOR", "fixture-builder")
        .env("BOSS_JOBS_URL", format!("http://{address}"))
        .env("BOSS_MACHINE_TOKEN_DIR", &token_dir)
        .env("BOSS_MACHINE_TOKEN_HOSTS", "127.0.0.1")
        .env("BOSS_SOR_ENV", root.join("absent-sor.env"))
        .current_dir(&root)
        .args(["workflow", "publish", KIND])
        .arg(&spec)
        .output()
        .unwrap();
    stopped.store(true, Ordering::SeqCst);
    server.join().unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    let reg = Arc::try_unwrap(reg).ok().unwrap().into_inner().unwrap();
    (output, reg)
}

fn said(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_publish_that_fails_after_creating_its_draft_discards_that_draft() {
    let (output, reg) = publish_against_stub(Promote::Not);
    let text = said(&output);
    assert!(
        !output.status.success(),
        "the publish failed, so the verb must too:\n{text}"
    );
    assert!(
        reg.requests
            .iter()
            .any(|r| r == &format!("DELETE /api/workflows/{KIND}/versions/2")),
        "the verb left its own draft v2 armed for the next publish; requests: {:?}\n{text}",
        reg.requests
    );
    let drafts: Vec<_> = reg
        .versions
        .iter()
        .filter(|v| v["status"] == "draft")
        .collect();
    assert!(
        drafts.is_empty(),
        "a draft is still in the registry: {drafts:?}\n{text}"
    );
    assert_eq!(
        reg.versions,
        vec![row(1, "active", "Old")],
        "the registry is not as it was"
    );
    assert!(
        text.contains("503"),
        "the refusal must carry the publish's own failure:\n{text}"
    );
    assert!(
        text.contains("v2") && text.contains("discarded"),
        "the refusal must say the draft it created was discarded:\n{text}"
    );
}

#[test]
fn a_publish_whose_reply_failed_after_it_went_live_is_confirmed_never_discarded() {
    let (output, reg) = publish_against_stub(Promote::ThenFail);
    let text = said(&output);
    assert!(
        !reg.requests.iter().any(|r| r.starts_with("DELETE ")),
        "the draft went live; nothing may be discarded: {:?}\n{text}",
        reg.requests
    );
    assert!(
        output.status.success(),
        "v2 is live with the steps sent, read back — that is a publish:\n{text}"
    );
    assert!(text.contains("v2 is live"), "{text}");
}

/// A cleanup whose outcome the verb could not read must say exactly
/// that: the publish's own failure, the cleanup's cause, NOT KNOWN, and
/// a read before any further discard — never a categorical STILL ARMED
/// (review of car baa758b0, 2026-11-18: a landed DELETE behind a lost
/// confirmation read printed "v2 is STILL ARMED" over an empty registry).
fn says_the_outcome_is_unknown(text: &str, cause: &str) {
    assert!(
        !text.contains("STILL ARMED"),
        "the verb never read that v2 is still a draft, so it may not say so:\n{text}"
    );
    assert!(
        text.contains("coverage snapshot unavailable"),
        "the publish's own failure must survive the cleanup's:\n{text}"
    );
    assert!(
        text.contains(cause),
        "the cleanup's own cause must be carried:\n{text}"
    );
    assert!(text.contains("NOT KNOWN"), "{text}");
    assert!(
        text.contains(&format!("GET /api/workflows/{KIND}/versions")),
        "an unknown outcome must prescribe the read that establishes it:\n{text}"
    );
}

#[test]
fn a_cleanup_that_landed_but_could_not_be_confirmed_is_not_called_armed() {
    let (output, reg) = publish_against_stub(Promote::CleanupReadFails);
    let text = said(&output);
    assert!(!output.status.success(), "{text}");
    assert_eq!(
        reg.versions,
        vec![row(1, "active", "Old")],
        "the fixture's DELETE landed, so the registry holds no draft"
    );
    says_the_outcome_is_unknown(&text, "version list unavailable");
}

#[test]
fn a_refused_cleanup_is_not_called_armed_either() {
    let (output, _) = publish_against_stub(Promote::DeleteRefused);
    let text = said(&output);
    assert!(!output.status.success(), "{text}");
    says_the_outcome_is_unknown(&text, "registry unavailable");
}

#[test]
fn a_draft_read_back_after_its_delete_is_named_still_armed() {
    let (output, reg) = publish_against_stub(Promote::DeleteKeeps);
    let text = said(&output);
    assert!(!output.status.success(), "{text}");
    assert!(
        reg.versions.iter().any(|v| v["status"] == "draft"),
        "the fixture kept the draft"
    );
    assert!(
        text.contains("STILL ARMED") && text.contains("coverage snapshot unavailable"),
        "a draft READ back after the DELETE is armed, and says so:\n{text}"
    );
    assert!(!text.contains("NOT KNOWN"), "{text}");
}
