//! One table is the set of sessionless answers, and it is true (front
//! door row B2, design 8b43be21 finding F6; backlog 5adaf31f).
//!
//! public_reads.rs names what this binary answers a caller who has not
//! signed in. From 2026-09-19 it claimed to name ALL of it, and three
//! routes in main.rs answered anyone beside it: a comment is not a
//! mechanism. So the claim is walked. Every route of every router this
//! binary serves is asked with every method and no session, and whatever
//! is not a 401, a 403 or a 404 must be a row; and every row must have
//! answered, so a row cannot outlive its route.
//!
//! THE ROUTES ARE READ OFF THE BUILT ROUTER, not off its source: axum's
//! `Debug` prints the paths it holds, whoever registered them and
//! however they were spelled. [`paths`] refuses to find few, and
//! [`a_route_nobody_listed_fails_the_walk`] plants one and reads it
//! back, so a change of that format is a red and not a silence.
//!
//! NOTHING HERE REACHES A SERVICE. Proxied requests land on a recording
//! stub (a forward proxy, as in a_read_only_session_cannot_write.rs),
//! and what reached it is compared with the table too. The walk runs in
//! a process of its own, because the directories it serves from and the
//! two upstreams the ceremonies call are read from the environment once:
//! there, both upstreams are a port nothing listens on.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::*;
use crate::a_read_only_session_cannot_write::{Hits, recording_upstream};
use crate::public_reads::{
    Door, PAGES, PUBLIC_BY_DESIGN, PUBLISHABLE, PublicReads, Reaches, SESSIONLESS, Served,
};

const KEY: [u8; 32] = [0x2b; 32];
const SITE: &str = "www.site.test";
const INSTANCE: &str = "boss.test";
const METHODS: [&str; 8] = [
    "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE",
];

/// A tenant.toml with a section of everything, so that what the manifest
/// leaves out is there to be left out.
const TENANT: &str = r#"
[meta]
display_name = "Fixture Tenant"
tenant_id = "fixture"
edit_level = "core"
[modules]
finance = true
sim = false
[labels]
"assets.entity_singular" = "vessel"
[gateway]
public_reads = ["/api/jobs/live"]
passkey_apps = ["ABCDE12345.test.fixture.app"]
[messages]
events_retention_days = 90
[job_rates.a-kind]
rate = 2.0
"#;

/// The fixture's page, its built file, and what a deployment delivers
/// beside them (boss.yaml mounts ConfigMap boss-instance-config over
/// `instance-config/`).
const INDEX: &str = "<!doctype html><html><head></head><body></body></html>";
const BUILT: &str = "1";
const DEV_DOOR: &str = r#"{"host":"dev.fixture.test","steps":[]}"#;

/// The one static file a stranger is answered that carries the instance,
/// and not only what the image was built with: it has a row of its own,
/// under both spellings, because the `.{ext}` row's reason is false of it
/// (backlog 22aeb1c8).
const PAGE: &str = "index.html";

/// The files the fixture's deployment delivered, each holding
/// [`DEV_DOOR`]: the declaration there is today, and three no row ever
/// named, the last asked for as a page is. None is answered to a stranger
/// and none has a row, so a file added to `instance-config/` later cannot
/// become public in silence (backlog 1e5b7fad).
const DELIVERED: [&str; 4] = [
    "instance-config/dev-door.json",
    "instance-config/added-later.json",
    "instance-config/a/deeper.js",
    "instance-config/no-extension",
];

/// Where Apple asks a site which apps it knows.
const APPLE_ASKS: &str = "/.well-known/apple-app-site-association";

/// What the manifest carries, whichever of its two doors answers it.
const MANIFEST: [&str; 4] = ["display_name", "labels", "modules", "tenant_id"];

/// Set in the process that does the walking.
const WALKING: &str = "BOSS_SESSIONLESS_WALK";

/// What was answered, by the row it belongs to: (method, matcher) to
/// each status and where a redirect pointed.
type Answers = BTreeMap<(String, String), BTreeSet<(u16, String)>>;

/// Every path `app` holds, as its routes were registered. `app` is the
/// route table before the layers: the two refusals make the router one
/// opaque service, so nothing can be read off the outside of it, and
/// `main` is held to add no route there ([`main_wraps_the_routes_as_the_walk_does`]).
fn paths<S>(app: &axum::Router<S>) -> BTreeSet<String> {
    format!("{app:?}")
        .split("fallback_router")
        .next()
        .unwrap_or_default()
        .split("RouteId(")
        .skip(1)
        .filter_map(|rest| {
            let (id, rest) = rest.split_once("): \"")?;
            id.parse::<u32>().ok()?;
            Some(rest.split('"').next()?.to_string())
        })
        .collect()
}

/// The requests one matcher is asked as, each with the row it would be
/// recorded under. A parameter is filled with one segment; a wildcard is
/// also asked for a file. The catch-all is asked for the public pages,
/// and for names that begin as they do.
fn asked_as(matcher: &str) -> Vec<(String, String)> {
    let fill = |tail: &str| {
        matcher
            .split('/')
            .map(|s| match s {
                s if s.starts_with("{*") => tail,
                s if s.starts_with('{') => "probe",
                s => s,
            })
            .collect::<Vec<_>>()
            .join("/")
    };
    let mut out = vec![(fill("probe"), matcher.to_string())];
    if let Some(stem) = matcher.strip_suffix("{*rest}") {
        out.push((fill("a/probe"), matcher.to_string()));
        // A file that is there and one that is not.
        out.push((fill("app.js"), format!("{stem}{{*rest}}.{{ext}}")));
        out.push((fill("a/absent.js"), format!("{stem}{{*rest}}.{{ext}}")));
    }
    if matcher == "/{*rest}" || matcher == "/dashboard/{*rest}" {
        for file in [PAGE].into_iter().chain(DELIVERED) {
            // A name with no extension is a page's, and a stranger is
            // sent to sign in for it. Anything else is a row by its name.
            let row = match file.rsplit('/').next() {
                Some(name) if name.contains('.') => fill(file),
                _ => matcher.to_string(),
            };
            out.push((fill(file), row.clone()));
            // The same file: static_files.rs drops the slashes a path
            // begins with, and a path's empty segments.
            let doubled = file.replace('/', "//");
            out.push((fill(&format!("/{doubled}")), row));
        }
    }
    if matcher == "/{*rest}" {
        out.extend(PAGES.iter().map(|p| {
            let row = if p.path == "/" { "/" } else { matcher };
            (p.path.to_string(), row.to_string())
        }));
        out.extend(
            [
                "/auth",
                "/auth/ssh-ca",
                "/authority",
                "/login/probe",
                "/logins",
                "/healthz",
                "/break-glass/",
                "/apix",
            ]
            .map(|p| (p.to_string(), matcher.to_string())),
        );
    }
    out
}

/// The shapes every request is sent in: a bare one, a browser's, three
/// bodies, and one that says it is the owner in every header the
/// services read. None carries a cookie but the forged one.
const PLAUSIBLE: &str = r#"{
    "email": "stranger@example.invalid", "password": "correct horse battery",
    "token": "t", "code": "c", "verifier": "v", "employee_id": "emp-probe",
    "name": "A", "company": "", "need": "hosting", "message": "m", "referrer": "",
    "challenge_id": "00000000-0000-4000-8000-000000000001",
    "ceremony_id": "00000000-0000-4000-8000-000000000002",
    "packet_id": "00000000-0000-4000-8000-000000000003",
    "job_id": "00000000-0000-4000-8000-000000000004",
    "step_id": "00000000-0000-4000-8000-000000000005",
    "credential_id": "AAAA", "label": "primary",
    "credential": {"id": "AAAA", "rawId": "AAAA", "type": "public-key", "extensions": {},
        "response": {"attestationObject": "AAAA", "clientDataJSON": "AAAA",
            "authenticatorData": "AAAA", "signature": "AAAA"}},
    "key": {"id": "AAAA", "rawId": "AAAA", "type": "public-key", "extensions": {},
        "response": {"clientDataJSON": "AAAA", "authenticatorData": "AAAA", "signature": "AAAA"}},
    "vouch": {"id": "AAAA", "rawId": "AAAA", "type": "public-key", "extensions": {},
        "response": {"clientDataJSON": "AAAA", "authenticatorData": "AAAA", "signature": "AAAA"}}
}"#;

/// The verifier takes no field it does not name.
const FORGED_CREDENTIAL: &str = r#"{"kind":"session","value":"forged"}"#;

const SHAPES: [(&[(&str, &str)], &str); 6] = [
    (&[], ""),
    (&[("accept", "text/html,*/*;q=0.8")], ""),
    (&[("content-type", "application/json")], "{}"),
    (&[("content-type", "application/json")], PLAUSIBLE),
    (
        &[("content-type", "application/x-www-form-urlencoded")],
        "name=A&email=a%40example.invalid&need=hosting&message=m",
    ),
    (
        &[
            (
                "x-boss-user",
                r#"{"id":"emp-owner","role":"platform-admin","access_tier":"operator"}"#,
            ),
            ("x-boss-role", "platform-admin"),
            ("x-boss-access-tier", "operator"),
            ("x-sim-origin", "1"),
            ("authorization", "Bearer forged"),
            ("cookie", "boss_session=forged.session"),
            ("accept", "text/html"),
        ],
        "",
    ),
];

/// A query every door that reads one can parse something out of.
const QUERIES: [&str; 2] = [
    "",
    "?next=%2Fme&state=s&code=c&client=cockpit&challenge=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&limit=1",
];

async fn send(
    app: &axum::Router,
    host: &str,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, HeaderMap) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", host);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let _ = resp.into_body().collect().await;
    (status, headers)
}

/// Ask `app` everything, on `host`, and keep what was not refused.
async fn walk(app: &axum::Router, host: &str, matchers: &BTreeSet<String>) -> Answers {
    let mut answers = Answers::new();
    for (path, row) in matchers.iter().flat_map(|m| asked_as(m)) {
        for method in METHODS {
            for query in QUERIES {
                for (headers, body) in SHAPES {
                    let uri = format!("{path}{query}");
                    let (status, h) = send(app, host, method, &uri, headers, body).await;
                    let said = |name| {
                        h.get(name)
                            .and_then(|v: &axum::http::HeaderValue| v.to_str().ok())
                            .unwrap_or("")
                            .to_string()
                    };
                    match status.as_u16() {
                        401 | 403 | 404 => continue,
                        // The method is one this route does not take:
                        // axum says which it does, and no handler ran. A
                        // 405 from a handler names no method or names
                        // this one, and is an answer. The site layer's
                        // own 405 is its refusal of every write.
                        405 if host == SITE && method != "GET" && method != "HEAD" => continue,
                        405 if !said(header::ALLOW).is_empty()
                            && !said(header::ALLOW).split(',').any(|m| m.trim() == method) =>
                        {
                            continue;
                        }
                        _ => {}
                    }
                    // A HEAD is answered by the GET's handler.
                    let method = if method == "HEAD" { "GET" } else { method };
                    let row = if status.is_success() && PAGES.iter().any(|p| p.path == path) {
                        path.clone()
                    } else {
                        row.clone()
                    };
                    answers
                        .entry((method.to_string(), row))
                        .or_default()
                        .insert((status.as_u16(), said(header::LOCATION)));
                }
            }
        }
    }
    answers
}

type Rows = BTreeSet<(String, String)>;

fn rows_of(door: Door) -> Rows {
    SESSIONLESS
        .iter()
        .filter(|r| r.door == door)
        .map(|r| (r.method.to_string(), r.path.to_string()))
        .collect()
}

fn by_design() -> Rows {
    PUBLIC_BY_DESIGN
        .iter()
        .flat_map(|r| asked_as(r.matcher))
        .map(|(_, row)| ("GET".to_string(), row))
        .collect()
}

fn declarable() -> Rows {
    PUBLISHABLE
        .iter()
        .flat_map(|r| r.matchers.iter())
        .flat_map(|m| asked_as(m))
        .map(|(_, row)| ("GET".to_string(), row))
        .collect()
}

/// The instance's rows with nothing declared.
fn instance_rows() -> Rows {
    let pages = PAGES
        .iter()
        .map(|p| ("GET".to_string(), p.path.to_string()));
    rows_of(Door::Instance)
        .into_iter()
        .chain(by_design())
        .chain(pages)
        .collect()
}

fn keys(answers: &Answers) -> Rows {
    answers.keys().cloned().collect()
}

/// Answers with no row, each with what it answered: what a failure has
/// to show.
fn unlisted(answers: &Answers, rows: &Rows) -> Vec<String> {
    answers
        .iter()
        .filter(|(k, _)| !rows.contains(*k))
        .map(|((method, path), said)| format!("{method} {path} answered {said:?}"))
        .collect()
}

fn silent(answers: &Answers, rows: &Rows) -> Vec<String> {
    rows.iter()
        .filter(|k| !answers.contains_key(*k))
        .map(|(method, path)| format!("{method} {path}"))
        .collect()
}

fn declared() -> PublicReads {
    PublicReads::resolve(
        &PUBLISHABLE
            .iter()
            .map(|p| p.path.to_string())
            .collect::<Vec<_>>(),
    )
    .expect("every row of the table is declarable")
}

/// The gateway as `main` serves it: the route table with local auth,
/// passkeys, elevation, promotion, break-glass and the native client
/// mounted, the role inventory, and every layer — the site among them.
/// `open` is the widest a deployment can be: guests, an identity
/// provider, every declarable read declared. Otherwise all three are off.
async fn gateway(open: bool, planted: Option<&str>) -> (axum::Router, BTreeSet<String>, Hits) {
    let (upstream, hits) = recording_upstream().await;
    let machine = || {
        boss_gateway::machine_client::MachineClient::unstamped(reqwest::Client::builder()).unwrap()
    };
    let state = Arc::new(AppState {
        session_key: KEY.to_vec(),
        proxy_client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .proxy(reqwest::Proxy::all(&upstream).unwrap())
            .build()
            .unwrap(),
        perf: Arc::new(PerfCollector::new()),
        machine_token: Default::default(),
        machine: machine(),
    });
    let closed = std::env::var("BOSS_JOBS_UPSTREAM").expect("the walk's process names it");
    let local_auth = Arc::new(LocalAuthState {
        store: CredentialStore::load("/nonexistent/boss-test-credentials.toml").unwrap(),
        session_key: KEY.to_vec(),
        http: reqwest::Client::new(),
        machine: machine(),
        classes_timeout: boss_core::http_client::CLIENT_TIMEOUT,
        audit: boss_gateway::audit::AuthAudit::disabled(),
        guest_access: if open {
            GuestAccess::Audit
        } else {
            GuestAccess::Off
        },
        oidc: open.then(|| {
            boss_gateway::oidc::OidcRuntime::new(boss_gateway::oidc::OidcConfig {
                issuer: closed,
                client_id: "boss".into(),
                client_secret: "not-a-secret".into(),
            })
        }),
        mail: boss_gateway::mail::from_env(),
        public_url: format!("https://{INSTANCE}"),
        forgot_seen: Default::default(),
    });
    let reads = if open {
        declared()
    } else {
        PublicReads::none()
    };
    let mut routes = build_router_with_pool(Some(local_auth), &reads, None);
    if let Some(path) = planted {
        routes = routes.route(path, axum::routing::put(|| async { "nobody listed me" }));
    }
    let wiring = boss_policy_client::role_service::assemble(
        "gateway",
        "/api/gateway/actor-role-reports",
        Arc::new(boss_policy_client::FakePolicyClient::builder().build()),
        Arc::new(boss_policy_client::role_reader::SnapshotRoleReader::new(
            boss_policy_client::role_service::SNAPSHOT_MAX_AGE,
            Arc::new(boss_policy_client::role_reader::MonotonicRoleSnapshotClock),
        )),
        Arc::new(boss_policy_client::role_reporting::ReportMode::Report),
        Arc::new(boss_policy_client::role_reporting::ReportTally::new(8)),
    );
    let (_, behind) = site_intake::tests::intake();
    let site = site::Site::from_values(SITE, &std::env::var("BOSS_SITE_DIR").unwrap())
        .map(|s| s.with_sponsors(sponsors::SponsorRoll::new(behind.packets.clone())));
    let door = inquiries::Door::new(SITE, behind.inquiries.clone());
    let routes = gateway_http_router(routes, wiring.inventory);
    let found = paths(&routes);
    // The layers, in `main`'s order.
    let app = routes
        .layer(axum::middleware::from_fn_with_state(
            state.perf.clone(),
            timing::request_timer,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            role_headers::inject_role_headers,
        ))
        .with_state(state);
    let app = site::mount(app, site);
    let app = inquiries::mount(app, Some(door));
    let app = cross_site::mount(app);
    (dot_segments::mount(app), found, hits)
}

/// What `OnlyTheShape` promises, both halves: the walk read nothing but a
/// refusal of the body's shape, and a body of the RIGHT shape is told who
/// may call, 401 or 403. Without the second half a row could sit here
/// because no request in this file was ever well formed.
async fn assert_only_the_shape(app: &axum::Router, door: Door, answers: &Answers) {
    for r in SESSIONLESS
        .iter()
        .filter(|r| r.door == door && r.reaches == Reaches::OnlyTheShape)
    {
        let body = match door {
            Door::Verifier => FORGED_CREDENTIAL,
            _ => PLAUSIBLE,
        };
        let json = [("content-type", "application/json")];
        let (status, _) = send(app, INSTANCE, r.method, r.path, &json, body).await;
        assert!(
            matches!(status.as_u16(), 401 | 403),
            "{} {} answered a well-formed body {status}",
            r.method,
            r.path
        );
        let said = &answers[&(r.method.to_string(), r.path.to_string())];
        assert!(
            said.iter().all(|(s, _)| matches!(s, 400 | 413 | 415 | 422)),
            "{} {}: {said:?}",
            r.method,
            r.path
        );
    }
}

/// Run `test` again in a process of its own, whose environment is only
/// what is named here, and say whether this IS that process.
fn in_its_own_process(test: &str) -> bool {
    // Port 1: nothing listens there, so a ceremony that reaches for
    // a service is refused at once and reaches none.
    in_its_own_process_with(test, "http://127.0.0.1:1")
}

/// The same, with a jobs service at `jobs`.
fn in_its_own_process_with(test: &str, jobs: &str) -> bool {
    if std::env::var_os(WALKING).is_some() {
        boss_testing::reexec::ready();
        return true;
    }
    let root = boss_testing::scratch_dir(&format!("sessionless-{test}"));
    for dir in [
        "dist/a",
        "dist/dashboard",
        "dist/instance-config/a",
        "plugins",
        "site",
        "break-glass",
    ] {
        boss_testing::create_dir(&root.join(dir));
    }
    boss_testing::write_file(&root.join("dist/index.html"), INDEX);
    boss_testing::write_file(&root.join("dist/app.js"), BUILT);
    for file in DELIVERED {
        boss_testing::write_file(&root.join("dist").join(file), DEV_DOOR);
    }
    boss_testing::write_file(&root.join("plugins/app.js"), "1");
    boss_testing::write_file(&root.join("site/index.html"), INDEX);
    boss_testing::write_file(&root.join("site/app.js"), "1");
    boss_testing::write_file(&root.join("tenant.toml"), TENANT);
    let named = |dir: &str| root.join(dir).into_os_string();
    let mut child =
        boss_testing::reexec::ReExec::new(&format!("every_sessionless_answer_is_a_row::{test}"));
    child
        .command()
        .env_clear()
        .env(WALKING, "1")
        .env("BOSS_JOBS_UPSTREAM", jobs)
        .env("BOSS_PEOPLE_UPSTREAM", "http://127.0.0.1:1")
        .env("BOSS_JOBS_URL", "http://127.0.0.1:1")
        .env("BOSS_PEOPLE_URL", "http://127.0.0.1:1")
        .env("BOSS_PUBLIC_URL", format!("https://{INSTANCE}"))
        .env("BOSS_STATIC_DIR", named("dist"))
        .env("BOSS_PLUGINS_DIR", named("plugins"))
        .env("BOSS_SITE_DIR", named("site"))
        .env("BOSS_BREAK_GLASS_DIR", named("break-glass"))
        .env(
            "BOSS_NATIVE_CLIENTS_FILE",
            boss_testing::repo_root().join(boss_gateway::native_auth::registry::DECLARATION_PATH),
        )
        .env("BOSS_TENANT_MANIFEST_TOML", named("tenant.toml"));
    // Not a speed claim: a bound on a walk that hangs.
    let done = child.spawn().finish(std::time::Duration::from_secs(600));
    assert!(
        done.succeeded(),
        "overran: {}\n{}\n{}",
        done.overran(),
        done.stdout,
        done.stderr
    );
    false
}

/// The scan found the whole table, or this says which part it missed.
fn assert_whole(found: &BTreeSet<String>) {
    assert!(found.len() > 100, "only {} paths: {found:?}", found.len());
    for known in [
        "/",
        "/{*rest}",
        "/health",
        "/api/{*rest}",
        "/api/session",
        "/api/jobs/{*rest}",
        "/api/workflows",
        "/api/tenant/manifest",
        APPLE_ASKS,
        "/api/gateway/perf",
        "/api/gateway/actor-role-reports",
        "/api/finance/revenue-categories",
        "/plugins/{*rest}",
        "/break-glass",
        "/api/auth/login",
        "/api/auth/break-glass/assert/begin",
        "/api/auth/oidc/callback",
        "/api/auth/native/redeem",
        "/api/auth/passkey/register/begin",
        boss_gateway::elevation::BEGIN_PATH,
        boss_gateway::promotion::BEGIN_PATH,
    ] {
        assert!(found.contains(known), "the router does not hold {known}");
    }
}

/// THE INSTANCE, at its widest and at its narrowest. Widest: what
/// answers is the table exactly, both ways. Narrowest (nothing declared,
/// no guest, no identity provider): nothing that is not a row, and none
/// of the declarable rows.
#[tokio::test]
async fn the_instances_sessionless_answers_are_the_table() {
    if !in_its_own_process("the_instances_sessionless_answers_are_the_table") {
        return;
    }
    let (open, matchers, hits) = gateway(true, None).await;
    assert_whole(&matchers);
    let answers = walk(&open, INSTANCE, &matchers).await;
    let rows: Rows = instance_rows().into_iter().chain(declarable()).collect();
    assert_eq!(
        unlisted(&answers, &rows),
        Vec::<String>::new(),
        "answered a caller with no session and is no row of public_reads.rs. Give it the \
         session gate (proxy::writer_gate), or a row with its reason"
    );
    assert_eq!(
        silent(&answers, &rows),
        Vec::<String>::new(),
        "rows of public_reads.rs nothing answers: the route took a session or left, and the \
         row stays behind"
    );
    assert_only_the_shape(&open, Door::Instance, &answers).await;
    for r in SESSIONLESS.iter().filter(|r| r.reaches == Reaches::SignIn) {
        for (status, to) in &answers[&(r.method.to_string(), r.path.to_string())] {
            assert!(
                *status == 303 && to.starts_with("/login?next="),
                "{} {}: {status} {to}",
                r.method,
                r.path
            );
        }
    }

    // And nothing crossed to a service for a stranger but the rows that
    // are proxied. The stub saw the whole upstream URL.
    let proxied: Rows = PUBLIC_BY_DESIGN
        .iter()
        .filter(|r| matches!(r.served, Served::Upstream(_)))
        .flat_map(|r| asked_as(r.matcher))
        .chain(
            PUBLISHABLE
                .iter()
                .flat_map(|r| r.matchers.iter())
                .flat_map(|m| asked_as(m)),
        )
        .collect();
    let crossed: BTreeSet<String> = hits
        .lock()
        .unwrap()
        .iter()
        .map(|hit| {
            let (method, url) = hit.split_once(' ').unwrap();
            let path = reqwest::Url::parse(url).unwrap().path().to_string();
            format!("{} {path}", if method == "HEAD" { "GET" } else { method })
        })
        .collect();
    let expected: BTreeSet<String> = proxied.iter().map(|(p, _)| format!("GET {p}")).collect();
    assert_eq!(crossed, expected, "what reached a service with no session");

    let (shut, same, hits) = gateway(false, None).await;
    assert_eq!(same, matchers, "the table's shape does not depend on it");
    let answers = walk(&shut, INSTANCE, &matchers).await;
    assert_eq!(
        unlisted(&answers, &instance_rows()),
        Vec::<String>::new(),
        "nothing is declared here, and this answered"
    );
    assert!(
        hits.lock()
            .unwrap()
            .iter()
            .all(|h| h.contains("/ics/") && (h.starts_with("GET ") || h.starts_with("HEAD "))),
        "nothing is declared here, and this reached a service: {:?}",
        hits.lock().unwrap()
    );
}

/// The three of finding F6, by name: the two answer 401 and never their
/// content, for every read of them, and the manifest answers a stranger.
#[tokio::test]
async fn perf_and_the_revenue_categories_take_a_session() {
    if !in_its_own_process("perf_and_the_revenue_categories_take_a_session") {
        return;
    }
    let cookie = boss_gateway::session::Session::new("reader", 60).encode(&KEY);
    for open in [true, false] {
        let (app, _, _) = gateway(open, None).await;
        for path in ["/api/gateway/perf", "/api/finance/revenue-categories"] {
            for method in ["GET", "HEAD"] {
                for (headers, body) in SHAPES {
                    let (status, _) = send(&app, INSTANCE, method, path, headers, body).await;
                    assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
                }
            }
            // The control, and its two pages' case: any session reads it.
            let signed_in = [("cookie", format!("boss_session={cookie}"))];
            let signed_in = [(signed_in[0].0, signed_in[0].1.as_str())];
            let (status, _) = send(&app, INSTANCE, "GET", path, &signed_in, "").await;
            assert_eq!(status, StatusCode::OK, "{path} refused a session");
        }
        let (status, _) = send(&app, INSTANCE, "GET", "/api/tenant/manifest", &[], "").await;
        assert_eq!(status, StatusCode::OK, "the sign-in page reads this");
    }
}

/// THE MANIFEST ANSWERS ONLY WHAT ITS ROW NAMES. [`TENANT`] has a section
/// of everything; the four fields the row's reason lists come out, and a
/// fifth cannot arrive without the row saying so.
#[tokio::test]
async fn the_manifest_answers_only_the_fields_its_row_names() {
    if !in_its_own_process("the_manifest_answers_only_the_fields_its_row_names") {
        return;
    }
    let row = PUBLIC_BY_DESIGN
        .iter()
        .find(|r| r.matcher == "/api/tenant/manifest")
        .expect("the manifest is a row");
    let Served::ByTheGatewayItself(answer) = row.served else {
        panic!("the manifest is the gateway's own answer");
    };
    let body = answer().into_body().collect().await.unwrap().to_bytes();
    let said: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let fields: BTreeSet<&str> = said
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(fields, BTreeSet::from(MANIFEST));
    for field in fields {
        assert!(row.why.contains(field), "the row does not name {field}");
    }
    let text = String::from_utf8_lossy(&body);
    for other in [
        "public_reads",
        "passkey_apps",
        "ABCDE12345",
        "edit_level",
        "job_rates",
        "retention",
    ] {
        assert!(TENANT.contains(other), "the fixture lost {other}");
        assert!(!text.contains(other), "the manifest carries {other}");
    }
    assert!(
        said["modules"]
            .as_object()
            .unwrap()
            .values()
            .all(|v| v.is_boolean())
            && said["labels"]
                .as_object()
                .unwrap()
                .values()
                .all(|v| v.is_string()),
        "modules are switches and labels are strings"
    );
}

/// ONE PATH, NOT A FAMILY (backlog 3d42567d). The association file is
/// answered with no session and with no redirect, as Apple requires, and
/// every other name under `/.well-known` is answered as before: a browser
/// is sent to sign in, and a file that is not there is not there.
#[tokio::test]
async fn the_association_file_is_the_one_well_known_path_a_stranger_reads() {
    if !in_its_own_process("the_association_file_is_the_one_well_known_path_a_stranger_reads") {
        return;
    }
    let (app, _, _) = gateway(false, None).await;
    assert_eq!(
        body_of(&app, APPLE_ASKS, &[]).await,
        r#"{"webcredentials":{"apps":["ABCDE12345.test.fixture.app"]}}"#
    );
    let browser = [("accept", "text/html")];
    // A last segment with a dot is asked for as a file.
    let (status, _) = send(&app, INSTANCE, "GET", "/.well-known", &browser, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for beside in [
        "/.well-known/apple-app-site-association/",
        "/.well-known/apple-app-site-association/x",
        "/.well-known/openid-configuration",
        "/apple-app-site-association",
    ] {
        let (status, _) = send(&app, INSTANCE, "GET", beside, &[], "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{beside}");
        let (status, h) = send(&app, INSTANCE, "GET", beside, &browser, "").await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{beside}");
        let to = h[header::LOCATION].to_str().unwrap();
        assert!(to.starts_with("/login?next="), "{beside}: {to}");
    }
    let (status, _) = send(&app, INSTANCE, "POST", APPLE_ASKS, &[], "").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

/// What GET `path` answers `headers`, whole.
async fn body_of(app: &axum::Router, path: &str, headers: &[(&str, &str)]) -> String {
    let mut req = Request::builder().uri(path).header("host", INSTANCE);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = app.clone().oneshot(req.body(Body::empty()).unwrap());
    let resp = resp.await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{path}");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(body.to_vec()).unwrap()
}

/// WHAT EACH STATIC ROW SAYS ITS FILES CARRY, READ OFF THE ANSWER (backlog
/// 22aeb1c8). A built file is the bytes the build wrote, and the page is
/// the build's bytes with the manifest inlined, the value the
/// /api/tenant/manifest row answers, in that row's four fields, and
/// nothing beside it: the flights
/// are read for a session and for no one else. The jobs service here
/// listens, outside the process, and every flights read that reaches it
/// is the control's, one for each gateway: without those, none for a
/// stranger would say nothing. (The emergency door's own alarm reads it
/// too, at boot and for nobody.)
#[tokio::test(flavor = "multi_thread")]
async fn a_static_row_says_what_its_files_carry() {
    let (jobs, reads) = recording_upstream().await;
    if !in_its_own_process_with("a_static_row_says_what_its_files_carry", &jobs) {
        let reads = reads.lock().unwrap();
        let flights = reads.iter().filter(|r| r.contains("flights")).count();
        assert_eq!(flights, 4, "read for a stranger: {reads:?}");
        return;
    }
    let manifest = PUBLIC_BY_DESIGN
        .iter()
        .find(|r| r.matcher == "/api/tenant/manifest")
        .expect("the manifest is a row");
    let Served::ByTheGatewayItself(answer) = manifest.served else {
        panic!("the manifest is the gateway's own answer");
    };
    let published = answer().into_body().collect().await.unwrap().to_bytes();
    let published: serde_json::Value = serde_json::from_slice(&published).unwrap();
    let (head, tail) = INDEX.split_at(INDEX.find("</head>").unwrap());
    let head = format!("{head}<script>window.__BOSS_TENANT_MANIFEST__ = ");
    let tail = format!(";</script>\n{tail}");
    let cookie = boss_gateway::session::Session::new("reader", 60).encode(&KEY);
    let cookie = format!("boss_session={cookie}");
    for stem in ["/", "/dashboard/"] {
        let index = format!("{stem}index.html");
        let row = SESSIONLESS
            .iter()
            .find(|r| r.door == Door::Instance && r.path == index)
            .expect("the page is a row");
        for open in [true, false] {
            let (app, _, _) = gateway(open, None).await;
            for (headers, _) in SHAPES {
                let built = body_of(&app, &format!("{stem}app.js"), headers).await;
                assert_eq!(built, BUILT);
                let page = body_of(&app, &index, headers).await;
                let inlined = page
                    .strip_prefix(&head)
                    .and_then(|rest| rest.strip_suffix(&tail))
                    .unwrap_or_else(|| panic!("{index} carries more than the manifest: {page}"));
                let inlined: serde_json::Value = serde_json::from_str(inlined).unwrap();
                assert_eq!(inlined, published, "{index}");
                let fields = inlined.as_object().unwrap().keys().map(String::as_str);
                assert_eq!(fields.collect::<BTreeSet<_>>(), BTreeSet::from(MANIFEST));
            }
            for field in MANIFEST {
                assert!(row.why.contains(field), "{index} does not name {field}");
            }
            assert!(row.why.contains(manifest.matcher), "{index}: {}", row.why);
            // The control: for a session that read is made.
            body_of(&app, &index, &[("cookie", &cookie)]).await;
        }
    }
}

/// WHAT A DEPLOYMENT DELIVERED IS ANSWERED TO A SESSION AND TO NOTHING
/// ELSE (backlog 1e5b7fad). Every caller asks both gateways for every
/// file of [`DELIVERED`], in every spelling that reaches it, as a browser
/// opening it does; what each was answered is held whole, so the failure
/// shows who reads what. Until this, every stranger here read the files
/// with an extension. A guest holds a session, where the instance hands
/// one out, and reads them as it reads any page behind the sign-in.
#[tokio::test]
async fn a_deployments_files_are_answered_only_to_a_session() {
    if !in_its_own_process("a_deployments_files_are_answered_only_to_a_session") {
        return;
    }
    let minted = |role: Option<&str>, expiry: Option<u64>, key: &[u8]| {
        let mut session = boss_gateway::session::Session::new("someone", 60);
        session.role = role.map(str::to_string);
        session.expiry = expiry.unwrap_or(session.expiry);
        format!("boss_session={}", session.encode(key))
    };
    let admin = Some("platform-admin");
    let named = |name: &str| minted(admin, None, &KEY).replace("boss_session", name);
    let strangers = [
        ("no cookie", String::new()),
        ("an empty cookie", "boss_session=".to_string()),
        ("a forged cookie", "boss_session=forged.session".to_string()),
        ("another key's cookie", minted(admin, None, &[0x2c; 32])),
        ("a lapsed session", minted(admin, Some(1), &KEY)),
        ("a session by another name", named("session")),
        ("a session in the wrong case", named("BOSS_SESSION")),
    ];
    let holders = [
        ("a basic guest", minted(Some("visitor"), None, &KEY)),
        ("a reader", minted(Some("audit-readonly"), None, &KEY)),
        ("a session with no role", minted(None, None, &KEY)),
        ("an admin", minted(admin, None, &KEY)),
    ];
    // A signed-out browser is refused a file and sent to sign in for a
    // page: the two kinds of name in DELIVERED.
    let refused = BTreeSet::from([(303, false), (401, false)]);
    let answered = BTreeSet::from([(200, true)]);
    type Read = BTreeMap<String, BTreeSet<(u16, bool)>>;
    let (mut read, mut expected) = (Read::new(), Read::new());
    for open in [true, false] {
        let (app, _, _) = gateway(open, None).await;
        let door = if open { "open" } else { "shut" };
        let mut callers: Vec<_> = strangers.iter().map(|c| (c.clone(), &refused)).collect();
        callers.extend(holders.iter().map(|c| (c.clone(), &answered)));
        // The guest the open gateway's own door hands a stranger, and the
        // shut one's does not.
        let asked = Request::builder().method("POST").uri("/api/auth/guest");
        let asked = asked.header("host", INSTANCE).body(Body::empty()).unwrap();
        let guest = app.clone().oneshot(asked).await.unwrap();
        assert_eq!(guest.status().is_success(), open);
        if open {
            let set = guest.headers()[header::SET_COOKIE].to_str().unwrap();
            let pair = set.split(';').next().unwrap().to_string();
            callers.push((("a minted guest", pair), &answered));
        }
        for ((who, cookie), answers) in callers {
            let who = format!("{door}: {who}");
            expected.insert(who.clone(), answers.clone());
            for file in DELIVERED {
                let doubled = file.replace('/', "//");
                for stem in ["/", "//", "/dashboard/", "/dashboard//", "/dashboard///"] {
                    for name in [file, &doubled, &format!("{file}?x=.js")] {
                        let req = Request::builder()
                            .uri(format!("{stem}{name}"))
                            .header("host", INSTANCE)
                            .header("accept", "text/html,*/*;q=0.8")
                            .header("cookie", &cookie);
                        let resp = app.clone().oneshot(req.body(Body::empty()).unwrap());
                        let resp = resp.await.unwrap();
                        let status = resp.status().as_u16();
                        let body = resp.into_body().collect().await.unwrap().to_bytes();
                        let carried = String::from_utf8_lossy(&body).contains(DEV_DOOR);
                        let seen = read.entry(who.clone()).or_default();
                        seen.insert((status, carried));
                    }
                }
            }
        }
    }
    assert_eq!(read, expected, "(status, carried the file)");
}

/// THE CONTROL. A route nobody listed, in the middle of the table, is
/// found by the scan, answers, and is the one thing the walk names. A
/// walk that cannot fail proves nothing.
#[tokio::test]
async fn a_route_nobody_listed_fails_the_walk() {
    if !in_its_own_process("a_route_nobody_listed_fails_the_walk") {
        return;
    }
    let (app, matchers, _) = gateway(false, Some("/api/jobs/planted")).await;
    assert!(matchers.contains("/api/jobs/planted"), "{matchers:?}");
    let answers = walk(
        &app,
        INSTANCE,
        &BTreeSet::from(["/api/jobs/planted".to_string(), "/health".to_string()]),
    )
    .await;
    assert_eq!(
        unlisted(&answers, &instance_rows()),
        vec![r#"PUT /api/jobs/planted answered {(200, "")}"#]
    );
    assert!(silent(&answers, &instance_rows()).contains(&"GET /login".to_string()));
}

/// THE SITE, behind the gateway and in its own pod. On the site's host
/// nothing but the site answers, whatever the application routes: the
/// files of its directory, the roll, the form.
#[tokio::test]
async fn the_sites_sessionless_answers_are_the_table() {
    if !in_its_own_process("the_sites_sessionless_answers_are_the_table") {
        return;
    }
    let (_, behind) = site_intake::tests::intake();
    let pod = site_mode::router(
        site::Site::from_values(SITE, &std::env::var("BOSS_SITE_DIR").unwrap())
            .unwrap()
            .with_sponsors(sponsors::SponsorRoll::new(behind.packets.clone())),
        inquiries::Door::new(SITE, behind.inquiries.clone()),
    );
    let (gateway, mut matchers, hits) = gateway(true, None).await;
    assert_whole(&matchers);
    matchers.extend([sponsors::PATH, inquiries::PATH].map(String::from));
    for (name, app) in [("gateway", gateway), ("pod", pod)] {
        let answers = walk(&app, SITE, &matchers).await;
        assert_eq!(
            unlisted(&answers, &rows_of(Door::Site)),
            Vec::<String>::new(),
            "{name}: answered on the site's host and is not the site's"
        );
        assert_eq!(keys(&answers), rows_of(Door::Site), "{name}");
    }
    assert!(
        hits.lock().unwrap().is_empty(),
        "a site request reached a service"
    );
    // The pod's every other host is nothing at all.
    let (_, behind) = site_intake::tests::intake();
    let pod = site_mode::router(
        site::Site::from_values(SITE, &std::env::var("BOSS_SITE_DIR").unwrap()).unwrap(),
        inquiries::Door::new(SITE, behind.inquiries.clone()),
    );
    assert_eq!(
        unlisted(&walk(&pod, INSTANCE, &matchers).await, &Rows::new()),
        Vec::<String>::new()
    );
}

/// THE TWO PRIVATE LISTENERS: the site pod's intake and the loopback
/// verifier, asked for their own routes and for everything the public
/// listener holds.
#[tokio::test]
async fn the_private_listeners_answer_their_own_rows() {
    if !in_its_own_process("the_private_listeners_answer_their_own_rows") {
        return;
    }
    let (_, everything, _) = gateway(true, None).await;
    assert_whole(&everything);
    for (door, app) in [
        (Door::Intake, site_intake::tests::intake().0),
        (
            Door::Verifier,
            session_verifier::router(Arc::from(KEY.as_slice())),
        ),
    ] {
        let own = paths(&app);
        assert_eq!(own.len(), rows_of(door).len(), "{door:?}: {own:?}");
        let answers = walk(&app, INSTANCE, &everything.union(&own).cloned().collect()).await;
        assert_eq!(keys(&answers), rows_of(door), "{door:?}");
        assert_only_the_shape(&app, door, &answers).await;
    }
}

/// What [`paths`] rests on: `main` wraps the route table in these layers
/// and no other, so no route, merge or nest is served past the walk. From
/// the inquiry door outward the order is already pinned (cross_site.rs,
/// a_path_cannot_climb_out_of_its_route.rs); this is the part before it.
#[test]
fn main_wraps_the_routes_as_the_walk_does() {
    let main = include_str!("main.rs");
    let body = main
        .split_once("    let app = gateway_http_router(\n")
        .and_then(|(_, rest)| rest.split_once("    let app = inquiries::mount(app, door);\n"))
        .expect("main builds the public listener's app")
        .0;
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(str::split_whitespace)
        .collect();
    assert!(
        code.starts_with(
            "build_router_with_pool(local_auth_state.clone(),&public_reads,auth_pool),\
             wiring.inventory,);\
             letapp=app.layer(axum::middleware::from_fn_with_state(state.perf.clone(),\
             timing::request_timer,)).layer(axum::middleware::from_fn_with_state(\
             state.clone(),role_headers::inject_role_headers,)).with_state(state);"
        ),
        "the walk wraps the routes in the perf timer and the role headers, and main: {code}"
    );
    let rebinds: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("let app"))
        .collect();
    assert_eq!(
        rebinds,
        ["let app = app", "let app = site::mount(app, site);"]
    );
    // And the one router that is not the route table adds its own path
    // where the walk's does.
    assert!(main.contains("domain.merge(inventory.with_state(()))"));
}

/// Every row says why, whichever table it is in, and no answer is in two.
#[test]
fn every_row_carries_a_reason_and_is_in_one_table() {
    for (path, why) in SESSIONLESS
        .iter()
        .map(|r| (r.path, r.why))
        .chain(PAGES.iter().map(|r| (r.path, r.why)))
        .chain(PUBLIC_BY_DESIGN.iter().map(|r| (r.matcher, r.why)))
    {
        assert!(why.len() >= 20, "{path}: {why}");
    }
    let count =
        rows_of(Door::Instance).len() + by_design().len() + declarable().len() + PAGES.len();
    let all: Rows = instance_rows().into_iter().chain(declarable()).collect();
    assert_eq!(all.len(), count, "an answer is in two tables");
    assert_eq!(
        SESSIONLESS.len(),
        [Door::Instance, Door::Site, Door::Intake, Door::Verifier]
            .map(|d| rows_of(d).len())
            .iter()
            .sum::<usize>(),
        "a row is written twice"
    );
}
