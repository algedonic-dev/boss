//! `infra/maintenance/forge-token-audit.py` is RUN, not read.
//!
//! The script's whole value is a verdict — exit 0 clean, exit 2 drift — that a
//! systemd unit turns into an alert. A test that greps the source for the word
//! "UNDECLARED" would pass on a script that never reaches the branch. So each
//! case here builds a throwaway Forgejo database and a declaration, executes
//! the real script against them, and asserts on what it actually decided.
//!
//! One of these tests is not about drift at all: the audit reads a table whose
//! other columns are a credential hash and its salt, and
//! `no_credential_material_reaches_the_output` pins that neither ever reaches
//! stdout. That property is the reason this script is allowed to exist.
//! `no_run_of_a_tokens_last_eight_reaches_the_output` pins the same for the
//! last eight characters the forge stores beside each token (backlog
//! 0d9a9b86, design c55a1862 D4).

use boss_testing::{PROXY_VARS, credential_runs, repo_root, without_proxy};
use std::path::{Path, PathBuf};
use std::process::Command;

fn script() -> PathBuf {
    repo_root().join("infra/maintenance/forge-token-audit.py")
}

/// A scratch directory per case, so cases cannot see each other's fixtures.
fn scratch(case: &str) -> PathBuf {
    // Per-uid and per-process, and it REFUSES by name if a
    // leftover cannot be cleared — see `boss_testing::scratch`.
    boss_testing::scratch_dir(&format!("forge-token-audit-{case}"))
}

/// The secret-shaped values the fixture stores. If either ever appears in the
/// audit's output, the script is leaking the thing it exists to avoid touching.
const HASH: &str = "d3adb33fd3adb33fd3adb33fd3adb33fd3adb33fd3adb33fd3adb33fd3adb33f";
const SALT: &str = "s4ltysaltysalty";
/// The last eight characters of a token, which Forgejo stores beside it as
/// `token_last_eight`. They are part of the token, so no run of them may
/// reach the output either (design c55a1862 D4).
const LAST8: &str = "Qz7kWp3x";

/// Build a Forgejo-shaped SQLite database holding `tokens`, each
/// `(name, scope, last_used_unix)`.
fn forge_db(dir: &Path, tokens: &[(&str, &str, i64)]) -> PathBuf {
    let db = dir.join("gitea.db");
    let mut py = String::from(
        "import sqlite3,sys\n\
         con=sqlite3.connect(sys.argv[1])\n\
         con.execute('CREATE TABLE user (id INTEGER PRIMARY KEY, lower_name TEXT)')\n\
         con.execute('CREATE TABLE access_token (id INTEGER PRIMARY KEY, uid INTEGER, \
             name TEXT, token_hash TEXT, token_salt TEXT, token_last_eight TEXT, \
             created_unix INTEGER, updated_unix INTEGER, scope TEXT)')\n\
         con.execute(\"INSERT INTO user VALUES (1,'david')\")\n",
    );
    for (i, (name, scope, used)) in tokens.iter().enumerate() {
        py.push_str(&format!(
            "con.execute('INSERT INTO access_token VALUES (?,?,?,?,?,?,?,?,?)',\
             ({id},1,'{name}','{HASH}','{SALT}','{LAST8}',1000000,{used},'{scope}'))\n",
            id = i + 1,
        ));
    }
    py.push_str("con.commit()\n");

    let out = Command::new("python3")
        .arg("-c")
        .arg(&py)
        .arg(&db)
        .output()
        .expect("python3 builds the fixture database");
    assert!(
        out.status.success(),
        "fixture db failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    db
}

/// Write a declaration holding `tokens`, each `(name, consumer, scope)`.
fn declaration(dir: &Path, tokens: &[(&str, &str, &str)]) -> PathBuf {
    let path = dir.join("forge-tokens.toml");
    let mut toml = String::new();
    for (name, consumer, scope) in tokens {
        toml.push_str(&format!(
            "[[token]]\nname = \"{name}\"\nconsumer = \"{consumer}\"\n\
             scope = \"{scope}\"\ninstalled_at = \"somewhere\"\n\n"
        ));
    }
    std::fs::write(&path, toml).expect("write declaration");
    path
}

/// Write a credentials-registry fixture — the `GET /api/credentials`
/// response shape — holding forgejo rows, each `(id, scopes)`.
fn registry(dir: &Path, rows: &[(&str, &[&str])]) -> PathBuf {
    let path = dir.join("credentials.json");
    let rows: Vec<serde_json::Value> = rows
        .iter()
        .map(|(id, scopes)| {
            serde_json::json!({
                "id": id,
                "kind": "forgejo-access-token",
                "issuer": "forgejo (10.20.0.15)",
                "principal": "user david",
                "scopes": scopes,
                "storage_location": format!("k8s Secret somewhere/{id}"),
                "consumers": [],
                "rotation_policy": "on-demand",
                "rotated_at": null,
                "notes": "",
            })
        })
        .collect();
    std::fs::write(&path, serde_json::to_string(&rows).unwrap()).expect("write registry");
    path
}

/// Run the audit. Returns (exit code, stdout).
fn run(db: &Path, decl: &Path, now: i64) -> (i32, String) {
    run_args(db, decl, now, &[])
}

/// Run the audit with extra flags (the registry direction).
fn run_args(db: &Path, decl: &Path, now: i64, extra: &[&std::ffi::OsStr]) -> (i32, String) {
    // No machine token, whatever the machine running the tests holds: the
    // token cells bring their own mount (`run_env`).
    let nowhere = db.with_file_name("no-machine-token-mount");
    let (code, out, _) = run_env(
        db,
        decl,
        now,
        extra,
        &[("BOSS_MACHINE_TOKEN_DIR", nowhere.as_os_str())],
    );
    (code, out)
}

/// Run the audit with extra flags and environment. Returns (exit code,
/// stdout, stderr).
fn run_env(
    db: &Path,
    decl: &Path,
    now: i64,
    extra: &[&std::ffi::OsStr],
    env: &[(&str, &std::ffi::OsStr)],
) -> (i32, String, String) {
    // A run strips every proxy variable before it sets its own, so a
    // developer shell with a proxy exported cannot turn a cell red for a
    // reason the script did not cause (backlog 50708d76, F-b of review
    // 0a666c59) — through the one list, boss_testing::PROXY_VARS.
    let mut cmd = Command::new("python3");
    without_proxy(&mut cmd);
    let out = cmd
        .arg(script())
        .arg("--db")
        .arg(db)
        .arg("--declaration")
        .arg(decl)
        .arg("--now")
        .arg(now.to_string())
        .args(extra)
        .env("BOSS_SOR_ENV", db.with_file_name("no-sor.env"))
        .env_remove("RUNTIME_DIRECTORY")
        .envs(env.iter().copied())
        .output()
        .expect("the audit script runs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

const NOW: i64 = 1_800_000_000;

#[test]
fn a_forge_matching_its_declaration_is_clean() {
    let dir = scratch("clean");
    let db = forge_db(&dir, &[("boss-gcp", "write:repository", NOW - 3600)]);
    let decl = declaration(&dir, &[("boss-gcp", "the conductor", "write:repository")]);

    let (code, out) = run(&db, &decl, NOW);
    assert_eq!(code, 0, "expected a clean exit, got:\n{out}");
    assert!(out.contains("clean"), "{out}");
}

#[test]
fn a_token_the_declaration_does_not_mention_is_reported_and_fails_the_run() {
    let dir = scratch("undeclared");
    let db = forge_db(
        &dir,
        &[
            ("boss-gcp", "write:repository", NOW - 3600),
            ("push-20260818", "write:repository", NOW - 3600),
        ],
    );
    let decl = declaration(&dir, &[("boss-gcp", "the conductor", "write:repository")]);

    let (code, out) = run(&db, &decl, NOW);
    assert_eq!(code, 2, "undeclared token must fail the run:\n{out}");
    assert!(out.contains("UNDECLARED"), "{out}");
    assert!(
        out.contains("push-20260818"),
        "the finding must NAME the token, or it cannot be acted on:\n{out}"
    );
}

#[test]
fn a_declared_token_missing_from_the_forge_is_reported() {
    // The direction that catches a revocation nobody wrote down - and warns
    // before the consumer that still holds it discovers the loss itself.
    let dir = scratch("missing");
    let db = forge_db(&dir, &[("boss-gcp", "write:repository", NOW - 3600)]);
    let decl = declaration(
        &dir,
        &[
            ("boss-gcp", "the conductor", "write:repository"),
            ("boss-dev-read", "the dev pod", "read:repository"),
        ],
    );

    let (code, out) = run(&db, &decl, NOW);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("MISSING"), "{out}");
    assert!(out.contains("boss-dev-read"), "{out}");
    assert!(
        out.contains("the dev pod"),
        "naming the consumer is the point - it says who is about to break:\n{out}"
    );
}

#[test]
fn a_scope_that_widened_behind_our_back_is_reported() {
    let dir = scratch("scope");
    let db = forge_db(&dir, &[("boss-dev-read", "write:repository", NOW - 3600)]);
    let decl = declaration(&dir, &[("boss-dev-read", "the dev pod", "read:repository")]);

    let (code, out) = run(&db, &decl, NOW);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("SCOPE-DRIFT"), "{out}");
}

#[test]
fn an_unattributed_consumer_is_counted_even_when_nothing_else_drifts() {
    // consumer = UNKNOWN is the debt itself, so a forge that matches the
    // declaration perfectly must still NOT come back clean while one exists.
    let dir = scratch("unknown");
    let db = forge_db(&dir, &[("cluster-registry", "write:package", NOW - 3600)]);
    let decl = declaration(&dir, &[("cluster-registry", "UNKNOWN", "write:package")]);

    let (code, out) = run(&db, &decl, NOW);
    assert_eq!(
        code, 2,
        "an unattributable live credential is not a clean state:\n{out}"
    );
    assert!(out.contains("UNATTRIBUTED"), "{out}");
}

// ---------------------------------------------------------------------------
// The credentials-registry direction (packet 7ee101aa, second leg):
// live forge tokens vs registry rows of kind forgejo-access-token,
// both ways. The registry fixture is the GET /api/credentials shape.
// ---------------------------------------------------------------------------

#[test]
fn a_forge_matching_the_registry_is_clean_and_prefix_matching_covers_rotation_names() {
    // The rotation-minted instance carries a packet-derived name
    // (`{id}-{packet8}`); the registry row holds the durable id. If
    // matching were exact-name, every rotated token would false-alarm.
    let dir = scratch("reg-clean");
    let db = forge_db(
        &dir,
        &[(
            "boss-dev-forge-token-7ee101aa",
            "write:repository",
            NOW - 3600,
        )],
    );
    let decl = declaration(
        &dir,
        &[(
            "boss-dev-forge-token-7ee101aa",
            "the dev pod",
            "write:repository",
        )],
    );
    let reg = registry(&dir, &[("boss-dev-forge-token", &["write:repository"])]);

    let (code, out) = run_args(&db, &decl, NOW, &["--registry-json".as_ref(), reg.as_ref()]);
    assert_eq!(code, 0, "expected clean:\n{out}");
    assert!(out.contains("credentials registry"), "{out}");
    assert!(
        !out.contains("REG-"),
        "no registry finding expected:\n{out}"
    );
}

#[test]
fn a_live_token_absent_from_the_registry_names_itself() {
    let dir = scratch("reg-undeclared");
    let db = forge_db(
        &dir,
        &[
            (
                "boss-dev-forge-token-7ee101aa",
                "write:repository",
                NOW - 3600,
            ),
            ("rogue-token", "write:package", NOW - 3600),
        ],
    );
    // The TOML declares both, so every finding here is the registry's.
    let decl = declaration(
        &dir,
        &[
            (
                "boss-dev-forge-token-7ee101aa",
                "the dev pod",
                "write:repository",
            ),
            ("rogue-token", "somebody", "write:package"),
        ],
    );
    let reg = registry(&dir, &[("boss-dev-forge-token", &["write:repository"])]);

    let (code, out) = run_args(&db, &decl, NOW, &["--registry-json".as_ref(), reg.as_ref()]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("REG-UNDECLARED"), "{out}");
    assert!(
        out.contains("'rogue-token'"),
        "the finding must NAME the token:\n{out}"
    );
    assert_eq!(
        out.matches("REG-UNDECLARED").count(),
        1,
        "exactly one — the rotation-named instance belongs to its row:\n{out}"
    );
}

#[test]
fn a_registry_row_the_forge_does_not_know_is_reported() {
    // The broker-root seed ships exactly this way — storage known,
    // forge-side token name unrecorded — so the message must offer
    // both readings: revoked-without-updating, or name-not-recorded.
    let dir = scratch("reg-missing");
    let db = forge_db(&dir, &[("boss-gcp", "write:repository", NOW - 3600)]);
    let decl = declaration(&dir, &[("boss-gcp", "the conductor", "write:repository")]);
    let reg = registry(
        &dir,
        &[
            ("boss-gcp", &["write:repository"]),
            ("boss-credential-broker-root", &[]),
        ],
    );

    let (code, out) = run_args(&db, &decl, NOW, &["--registry-json".as_ref(), reg.as_ref()]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("REG-MISSING"), "{out}");
    assert!(out.contains("boss-credential-broker-root"), "{out}");
    assert!(
        out.contains("does not record its forge-side token name"),
        "the honest second reading must be offered:\n{out}"
    );
}

#[test]
fn registry_scope_drift_and_unverified_scopes_are_reported() {
    let dir = scratch("reg-scope");
    let db = forge_db(
        &dir,
        &[
            ("drifted-token", "write:repository", NOW - 3600),
            ("unverified-token", "read:user", NOW - 3600),
        ],
    );
    let decl = declaration(
        &dir,
        &[
            ("drifted-token", "somebody", "write:repository"),
            ("unverified-token", "somebody", "read:user"),
        ],
    );
    let reg = registry(
        &dir,
        &[
            // The registry believes read-only; the forge says write.
            ("drifted-token", &["read:repository"]),
            // The seeded honest-gap shape: scopes empty, audit fills.
            ("unverified-token", &[]),
        ],
    );

    let (code, out) = run_args(&db, &decl, NOW, &["--registry-json".as_ref(), reg.as_ref()]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("REG-SCOPE-DRIFT"), "{out}");
    assert!(
        out.contains("REG-SCOPE-UNVERIFIED"),
        "an empty scopes array is a gap to fill, not a pass:\n{out}"
    );
    assert!(
        out.contains("'read:user'"),
        "the fill-me finding must SAY what the forge says, so recording it \
         is a copy rather than a re-derivation:\n{out}"
    );
}

#[test]
fn an_unreachable_registry_makes_the_run_honestly_partial() {
    // Port 1 refuses fast on any host. An otherwise-clean run that
    // could not check a configured direction must not exit 0.
    let dir = scratch("reg-unreachable");
    let db = forge_db(&dir, &[("boss-gcp", "write:repository", NOW - 3600)]);
    let decl = declaration(&dir, &[("boss-gcp", "the conductor", "write:repository")]);

    let (code, out) = run_args(
        &db,
        &decl,
        NOW,
        &["--registry-url".as_ref(), "http://127.0.0.1:1".as_ref()],
    );
    assert_eq!(code, 1, "partial is not clean:\n{out}");
    assert!(out.contains("LIMIT"), "{out}");
    assert!(
        out.contains("NOT checked"),
        "the run must say exactly what it could not do:\n{out}"
    );
}

/// THE REGISTRY READ IS SIGNED (backlog e84de48e). The jobs API stopped
/// trusting a request with no `x-boss-user` on 2026-09-25, and this read
/// was the one caller of `/api/credentials` that relied on it — the unit
/// file even said so. A one-shot socket stands in for the jobs API, the
/// way its door does: it answers 403 to an unsigned read and the rows to
/// one signed at the auditor tier, so the run is clean only if the
/// script presents the identity.
#[test]
fn the_registry_read_is_signed_as_the_audits_own_reader() {
    use std::io::{Read, Write};
    let dir = scratch("reg-signed");
    let db = forge_db(&dir, &[("boss-gcp", "write:repository", NOW - 3600)]);
    let decl = declaration(&dir, &[("boss-gcp", "the conductor", "write:repository")]);
    let rows =
        std::fs::read_to_string(registry(&dir, &[("boss-gcp", &["write:repository"])])).unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = conn.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            req.extend_from_slice(&buf[..n]);
        }
        let req = String::from_utf8_lossy(&req).to_string();
        let user = req
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("x-boss-user")
                    .then(|| v.trim().to_string())
            })
            .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok());
        let signed = user.as_ref().is_some_and(|u| {
            u["id"] == "automation:forge-token-audit" && u["access_tier"] == "auditor"
        });
        let (status, body) = if signed {
            ("200 OK", rows)
        } else {
            ("403 Forbidden", String::new())
        };
        write!(
            conn,
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        (req, user)
    });

    let (code, out) = run_args(&db, &decl, NOW, &["--registry-url".as_ref(), url.as_ref()]);
    let (req, user) = server.join().unwrap();
    assert!(
        req.starts_with("GET /api/credentials "),
        "the read goes to the registry: {req}"
    );
    let user = user.unwrap_or_else(|| panic!("the read carried no x-boss-user:\n{req}"));
    assert_eq!(user["id"], "automation:forge-token-audit", "{user}");
    assert_eq!(
        user["access_tier"], "auditor",
        "a reader, never an operator: {user}"
    );
    assert_eq!(
        code, 0,
        "a signed read of an agreeing registry is clean:\n{out}"
    );
}

#[test]
fn no_credential_material_reaches_the_output() {
    // THE PROPERTY THAT LETS THIS SCRIPT EXIST. It reads a table whose other
    // columns are a credential hash and its salt. Every case above is run
    // again here against one output, because a leak in any branch is a leak.
    let dir = scratch("noleak");
    let db = forge_db(
        &dir,
        &[
            ("boss-gcp", "write:repository", NOW - 3600),
            ("stale-one", "write:package", NOW - 90 * 86400),
            ("undeclared-one", "read:repository", NOW - 3600),
        ],
    );
    let decl = declaration(
        &dir,
        &[
            ("boss-gcp", "the conductor", "write:repository"),
            ("stale-one", "UNKNOWN", "write:package"),
            ("gone-one", "somebody", "read:repository"),
        ],
    );

    let (_code, out) = run(&db, &decl, NOW);
    assert!(!out.contains(HASH), "the token hash reached stdout:\n{out}");
    assert!(!out.contains(SALT), "the token salt reached stdout:\n{out}");
    // Sanity: this fixture really did exercise the reporting paths.
    assert!(
        out.contains("UNDECLARED") && out.contains("MISSING"),
        "{out}"
    );
}

/// Backlog 0d9a9b86 car 2 (design c55a1862 D4; held finding B6 of
/// 2026-11-30): the two findings that name a token nobody declared printed
/// it as "ends <its last eight>", copying the forge's `token_last_eight`
/// into the journal and the maintenance record of every run. The forge
/// shows that column only to its admin; a record shows it to every reader,
/// for the token's whole life. A token is named by its forge NAME and its
/// forge id instead, which identify it and are no part of it.
#[test]
fn no_run_of_a_tokens_last_eight_reaches_the_output() {
    let dir = scratch("no-last-eight");
    let db = forge_db(
        &dir,
        &[
            ("boss-gcp", "write:repository", NOW - 3600),
            ("undeclared-one", "read:repository", NOW - 3600),
        ],
    );
    let decl = declaration(&dir, &[("boss-gcp", "the conductor", "write:repository")]);
    let reg = registry(&dir, &[("boss-gcp", &["write:repository"])]);

    let (code, out) = run_args(&db, &decl, NOW, &["--registry-json".as_ref(), reg.as_ref()]);
    assert_eq!(code, 2, "{out}");
    // The control: both findings that used to print the suffix ran, so an
    // empty answer below is a judgement and not a path never taken.
    assert!(
        out.contains("  UNDECLARED ") && out.contains("  REG-UNDECLARED "),
        "{out}"
    );
    assert_eq!(
        out.matches("'undeclared-one' (forge id 2, read:repository)")
            .count(),
        2,
        "each finding names the token by its forge name and id:\n{out}"
    );
    let runs = credential_runs(LAST8, &out);
    assert!(
        runs.is_empty(),
        "{runs:?} of a token's last eight reached the output:\n{out}"
    );
}

// ---------------------------------------------------------------------
// THE MACHINE TOKEN (design 6805c764; backlog 44b2087e, df38075a F2,
// 7369b078 F3)
// ---------------------------------------------------------------------
//
// The registry read is the one request this audit sends to a gated port,
// and it is Python: `urllib`, not curl, so no shell pin saw that it
// signed `x-boss-user` and presented nothing. It now asks the ONE shell
// reader (infra/lib/secret-header.sh, run as a child that is handed the
// library's path and the URL and nothing else) and takes the header line
// from the child's stdout, a pipe. Each cell below runs the real script
// against a one-shot socket standing in for the jobs API and reads the
// request it actually sent.

/// One run against a socket that answers an agreeing registry. Returns
/// (exit code, stdout, stderr, the request as sent, what is left under
/// TMPDIR and the runtime directory).
fn run_against_a_socket(
    tag: &str,
    slot: Option<&str>,
    hosts: &str,
    runtime: bool,
    redirect_to: Option<&str>,
) -> (i32, String, String, String, Vec<String>) {
    use std::io::{Read, Write};
    let dir = scratch(&format!("token-{tag}"));
    let db = forge_db(&dir, &[("boss-gcp", "write:repository", NOW - 3600)]);
    let decl = declaration(&dir, &[("boss-gcp", "the conductor", "write:repository")]);
    let rows =
        std::fs::read_to_string(registry(&dir, &[("boss-gcp", &["write:repository"])])).unwrap();
    let (mount, tmp, run) = (dir.join("mount"), dir.join("tmp"), dir.join("run"));
    for d in [&mount, &tmp, &run] {
        boss_testing::create_dir(d);
    }
    if let Some(value) = slot {
        boss_testing::write_file(&mount.join("current"), value);
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let redirect = redirect_to.map(str::to_string);
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = conn.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            req.extend_from_slice(&buf[..n]);
        }
        match redirect {
            Some(to) => write!(
                conn,
                "HTTP/1.1 302 Found\r\nlocation: {to}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            ),
            None => write!(
                conn,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{rows}",
                rows.len()
            ),
        }
        .unwrap();
        String::from_utf8_lossy(&req).to_string()
    });

    let mut env: Vec<(&str, &std::ffi::OsStr)> = vec![
        ("BOSS_MACHINE_TOKEN_DIR", mount.as_os_str()),
        ("BOSS_MACHINE_TOKEN_HOSTS", hosts.as_ref()),
        ("TMPDIR", tmp.as_os_str()),
    ];
    if runtime {
        env.push(("RUNTIME_DIRECTORY", run.as_os_str()));
    }
    let (code, out, err) = run_env(
        &db,
        &decl,
        NOW,
        &["--registry-url".as_ref(), url.as_ref()],
        &env,
    );
    let req = server.join().unwrap();
    let left = [&tmp, &run]
        .iter()
        .flat_map(|d| std::fs::read_dir(d).unwrap())
        .filter_map(Result::ok)
        .map(|e| e.path().display().to_string())
        .collect();
    (code, out, err, req, left)
}

/// The value of one header of a raw request, whatever its case.
fn header<'a>(req: &'a str, name: &str) -> Option<&'a str> {
    req.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

const MACHINE_TOKEN: &str = "synthetic-machine-fixture";

/// PRESENTED, NEVER REQUIRED. With a slot in the mount the read carries
/// its value; with none, with a slot no header can carry, or with a slot
/// that is not one printable word, the read is the read it was — signed,
/// answered, clean — and nothing is left behind in either case.
#[test]
fn the_registry_read_presents_the_machine_token_and_is_never_stopped_by_it() {
    let (code, out, _, req, left) = run_against_a_socket("absent", None, "", false, None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(header(&req, "x-boss-machine-token"), None, "{req}");
    assert!(header(&req, "x-boss-user").is_some(), "{req}");
    assert!(left.is_empty(), "{left:?}");

    let fixture = format!("{MACHINE_TOKEN}\n");
    let (code, out, err, req, left) =
        run_against_a_socket("present", Some(&fixture), "", false, None);
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(
        header(&req, "x-boss-machine-token"),
        Some(MACHINE_TOKEN),
        "the read carries the slot's value: {req}"
    );
    assert!(header(&req, "x-boss-user").is_some(), "{req}");
    assert!(
        !out.contains(MACHINE_TOKEN) && !err.contains(MACHINE_TOKEN),
        "the token is on the audit's output:\n{out}\n{err}"
    );
    assert!(
        left.is_empty(),
        "the reader's header directory outlived the run: {left:?}"
    );

    for (tag, slot) in [
        ("line-break", format!("{MACHINE_TOKEN}\nsecond-line\n")),
        ("not-a-word", format!("{MACHINE_TOKEN} \u{e9}\n")),
    ] {
        let (code, out, err, req, left) = run_against_a_socket(tag, Some(&slot), "", false, None);
        assert_eq!(code, 0, "{tag}: the audit still runs clean:\n{out}\n{err}");
        assert_eq!(
            header(&req, "x-boss-machine-token"),
            None,
            "{tag}: this read goes out without the token: {req}"
        );
        assert!(
            !err.is_empty(),
            "{tag}: a token that is held and not sent is said on stderr"
        );
        assert!(
            !out.contains(MACHINE_TOKEN) && !err.contains(MACHINE_TOKEN),
            "{tag}: the token is on the audit's output:\n{out}\n{err}"
        );
        assert!(left.is_empty(), "{tag}: {left:?}");
    }
}

/// Under a `RuntimeDirectory=` the reader's file is made there and
/// nowhere else, and is gone by the time the request is sent. The forge
/// unit that declared one, infra/boss-forge-token-audit.service, was in
/// no role and installed nowhere, and was deleted with its timer
/// (backlog c440ab8d); the audit runs through the broker (9723009a).
#[test]
fn under_a_runtime_directory_the_reader_leaves_nothing_in_tmp() {
    let fixture = format!("{MACHINE_TOKEN}\n");
    let (code, out, err, req, left) =
        run_against_a_socket("runtime", Some(&fixture), "", true, None);
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(
        header(&req, "x-boss-machine-token"),
        Some(MACHINE_TOKEN),
        "{req}"
    );
    assert!(left.is_empty(), "{left:?}");
}

/// A REDIRECT IS NOT FOLLOWED. urllib follows a 3xx by default and sends
/// the same headers to wherever it points — which curl, the sender every
/// other stamped request uses, does not do without `-L`. The reader
/// judged ONE host; an answer from that host must not be able to name
/// another for the token to go to. The run is honestly partial instead.
#[test]
fn a_redirect_is_not_followed_with_the_token() {
    let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let to = format!("http://{}/api/credentials", elsewhere.local_addr().unwrap());
    let fixture = format!("{MACHINE_TOKEN}\n");
    let (code, out, err, req, left) =
        run_against_a_socket("redirect", Some(&fixture), "", false, Some(&to));
    assert_eq!(
        header(&req, "x-boss-machine-token"),
        Some(MACHINE_TOKEN),
        "the first request carried it: {req}"
    );
    assert!(
        elsewhere.accept().is_err(),
        "the audit followed the redirect, and its headers went with it"
    );
    assert_eq!(code, 1, "partial, not clean:\n{out}\n{err}");
    assert!(out.contains("LIMIT") && out.contains("302"), "{out}");
    assert!(
        !out.contains(MACHINE_TOKEN) && !err.contains(MACHINE_TOKEN),
        "{out}\n{err}"
    );
    assert!(left.is_empty(), "{left:?}");
}

/// NOT THROUGH A PROXY, WHATEVER THE ENVIRONMENT NAMES (backlog 50708d76,
/// F-a of review 0a666c59). The reader withholds the token from a request
/// CURL would proxy — but this script sends with urllib, whose default
/// opener takes a proxy from the environment by its own rules: uppercase
/// `HTTP_PROXY` for an http URL, which curl ignores and so the reader
/// admits. The reviewer measured the token delivered to an `HTTP_PROXY`
/// stub; on main before that review both `http_proxy` and `HTTP_PROXY`
/// carried it. The opener now takes no proxy from anywhere, so the one
/// host the reader judged is the one host the request can reach. Each
/// variable names a listening stub; the registry is a loopback port
/// nothing listens on, which the rule admits, so the token is made and a
/// direct read fails fast — honestly partial, and the stub never reached.
#[test]
fn the_registry_read_goes_through_no_proxy_whatever_the_environment_names() {
    let mut proxied = Vec::new();
    for (i, var) in PROXY_VARS[..6].iter().enumerate() {
        let dir = scratch(&format!("proxy-{i}"));
        let db = forge_db(&dir, &[("boss-gcp", "write:repository", NOW - 3600)]);
        let decl = declaration(&dir, &[("boss-gcp", "the conductor", "write:repository")]);
        let (mount, tmp) = (dir.join("mount"), dir.join("tmp"));
        boss_testing::create_dir(&mount);
        boss_testing::create_dir(&tmp);
        boss_testing::write_file(&mount.join("current"), MACHINE_TOKEN);
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let (code, out, err) = run_env(
            &db,
            &decl,
            NOW,
            &["--registry-url".as_ref(), "http://127.0.0.1:1".as_ref()],
            &[
                ("BOSS_MACHINE_TOKEN_DIR", mount.as_os_str()),
                ("BOSS_MACHINE_TOKEN_HOSTS", "".as_ref()),
                ("TMPDIR", tmp.as_os_str()),
                (*var, proxy_url.as_ref()),
            ],
        );
        if proxy.accept().is_ok() {
            // Every row is run before the verdict, so a red names them all.
            proxied.push(*var);
            continue;
        }
        assert_eq!(code, 1, "{var}: partial, not clean:\n{out}\n{err}");
        assert!(out.contains("LIMIT"), "{var}: {out}");
        assert!(
            !out.contains(MACHINE_TOKEN) && !err.contains(MACHINE_TOKEN),
            "{var}: {out}\n{err}"
        );
    }
    assert!(
        proxied.is_empty(),
        "the registry read went to the proxy each of these names: {proxied:?}"
    );
}

/// An off-list host is the reader's own decision, and it is the reader
/// that makes it: nothing is listening at this address, so only what the
/// audit says and leaves can be read.
#[test]
fn a_registry_off_the_host_list_is_asked_without_the_token_and_said_so() {
    let dir = scratch("token-off-host");
    let db = forge_db(&dir, &[("boss-gcp", "write:repository", NOW - 3600)]);
    let decl = declaration(&dir, &[("boss-gcp", "the conductor", "write:repository")]);
    let (mount, tmp) = (dir.join("mount"), dir.join("tmp"));
    boss_testing::create_dir(&mount);
    boss_testing::create_dir(&tmp);
    boss_testing::write_file(&mount.join("current"), MACHINE_TOKEN);
    // `.invalid` never resolves (RFC 6761): the read fails fast.
    let (code, out, err) = run_env(
        &db,
        &decl,
        NOW,
        &["--registry-url".as_ref(), "http://jobs.invalid:9".as_ref()],
        &[
            ("BOSS_MACHINE_TOKEN_DIR", mount.as_os_str()),
            ("BOSS_MACHINE_TOKEN_HOSTS", "elsewhere.test".as_ref()),
            ("TMPDIR", tmp.as_os_str()),
        ],
    );
    assert_eq!(code, 1, "{out}");
    assert!(
        err.contains("machine token withheld from http://jobs.invalid"),
        "the reader says which host it withheld from: {err}"
    );
    assert!(!out.contains(MACHINE_TOKEN) && !err.contains(MACHINE_TOKEN));
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
}
