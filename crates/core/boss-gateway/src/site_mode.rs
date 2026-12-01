//! Site mode — `boss-gateway site`: the public website and nothing else
//! (front door row A2, design 8b43be21, decided by David 2026-11-29;
//! backlog 53486ae9).
//!
//! WHY. The site is a layer over the application today: a request whose
//! `Host` is not the site's falls through to it, in the process that
//! holds the session key, the machine token and the database URL
//! (findings F1 and F2). Run this way the same binary answers the site
//! with no application behind it, so opening `www` opens nothing else.
//!
//! WHAT IS HERE. The site layer, the inquiry door, the cross-origin
//! refusal and the dot-segment refusal, in the order `main` puts them in
//! and from the same code — over a router with no route, whose every
//! answer is the site's 404. No session key is read, no database is
//! named, no machine token is watched, no API is signed for: what the
//! site needs of the company it hands to the gateway's intake
//! (site_intake.rs).
//!
//! IT REFUSES TO START HOLDING ANYTHING. [`held`] names every variable
//! and file that looks like a credential, by name and never by value,
//! and one is enough to stop the process: the pod's emptiness is what
//! row A2 promises, and a manifest that loses it must not serve. It
//! refuses a missing setting too. Neither refusal can stop the
//! instance, which never runs this.
//!
//! THE INSTANCE IS UNCHANGED. Nothing starts this yet: the launcher runs
//! `boss-gateway` with no argument, which is the gateway exactly as
//! before.

use std::path::Path;
use std::sync::Arc;

use axum::Router;

use crate::inquiries::{self, Door};
use crate::site::{self, Site};
use crate::site_intake::{self, Client};
use crate::sponsors::SponsorRoll;
use crate::visits::{self, Recorder};
use crate::{cross_site, dot_segments};

/// What this process is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Gateway,
    Site,
}

/// Pure: the role the arguments name. An argument that names none is
/// refused: a misspelt `site` in the public pod would otherwise start
/// the whole application there.
pub fn role(args: impl IntoIterator<Item = String>) -> Result<Role, String> {
    let args: Vec<String> = args.into_iter().collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => Ok(Role::Gateway),
        ["site"] => Ok(Role::Site),
        _ => Err(format!(
            "boss-gateway takes no argument, or `site`; it was given {args:?}"
        )),
    }
}

/// The address the site listens on.
pub const LISTEN_ENV: &str = "BOSS_SITE_LISTEN";

/// The site's four settings, each required: a pod that guessed one would
/// answer instead of refusing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub listen: String,
    pub host: String,
    pub dir: String,
    pub intake: String,
}

impl Config {
    /// Pure over the reader, so every case is a table row.
    pub fn from(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let need = |name: &str| {
            get(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("site mode needs {name}"))
        };
        let intake = need(site_intake::URL_ENV)?;
        if !intake.starts_with("http://") && !intake.starts_with("https://") {
            return Err(format!(
                "{} is not an http or https origin",
                site_intake::URL_ENV
            ));
        }
        Ok(Self {
            listen: need(LISTEN_ENV)?,
            host: need("BOSS_SITE_HOST")?,
            dir: need("BOSS_SITE_DIR")?,
            intake,
        })
    }
}

/// Words that make a variable's name a credential's.
const NAMES: [&str; 9] = [
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "SESSION_KEY",
    "API_KEY",
    "PRIVATE_KEY",
    "DATABASE_URL",
];

/// The files a pod of ours could be given without a variable saying so:
/// the paths their own readers default to, and the cluster's account.
const FILES: [&str; 4] = [
    boss_core::presence::DEFAULT_SESSION_KEY_PATH,
    boss_core::machine_token::DEFAULT_TOKEN_DIR,
    "/var/lib/boss/auth/credentials.toml",
    "/var/run/secrets/kubernetes.io/serviceaccount/token",
];

/// Pure: what this process holds that the site may not, by NAME. A
/// variable is one by its name, by a URL that carries a user, by a
/// database scheme, or by holding a private key.
pub fn held(
    vars: impl IntoIterator<Item = (String, String)>,
    exists: impl Fn(&Path) -> bool,
) -> Vec<String> {
    let mut found: Vec<String> = vars
        .into_iter()
        .filter(|(name, value)| {
            let name = name.to_ascii_uppercase();
            let authority = value
                .split_once("://")
                .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""));
            !value.trim().is_empty()
                && (NAMES.iter().any(|n| name.contains(n))
                    || authority.is_some_and(|a| a.contains('@'))
                    || value.starts_with("postgres:")
                    || value.starts_with("postgresql:")
                    || value.contains("PRIVATE KEY-----"))
        })
        .map(|(name, _)| name)
        .chain(
            FILES
                .iter()
                .filter(|f| exists(Path::new(f)))
                .map(|f| f.to_string()),
        )
        .collect();
    found.sort();
    found
}

/// The finished site: the layers `main` mounts, over nothing.
pub fn router(site: Site, door: Door) -> Router {
    let app = Router::new().fallback(|| async { site::not_found() });
    let app = site::mount(app, Some(site));
    let app = inquiries::mount(app, Some(door));
    let app = cross_site::mount(app);
    dot_segments::mount(app)
}

/// The site a configuration describes, wired to the intake. Spawns the
/// view drain, so it is called inside the runtime.
pub fn build(config: &Config) -> Result<Router, String> {
    let intake = Arc::new(Client::new(&config.intake)?);
    let site = Site::from_values(&config.host, &config.dir)
        .ok_or("site mode needs a host and a directory")?
        .with_sponsors(SponsorRoll::of(intake.clone()))
        .with_visits(Recorder::spawn(
            intake.clone(),
            // The gateway names the sensor; this is the log's label.
            visits::DEFAULT_SENSOR.to_string(),
        ));
    let door = Door::filing_through(site.host(), intake);
    Ok(router(site, door))
}

/// This process's address and app, or why it may not serve.
pub fn from_process() -> Result<(String, Router), String> {
    let held = held(
        std::env::vars_os().map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        }),
        Path::exists,
    );
    if !held.is_empty() {
        return Err(format!(
            "the site holds no credential, and this process was given: {}",
            held.join(", ")
        ));
    }
    let config = Config::from(|k| std::env::var(k).ok())?;
    Ok((config.listen.clone(), build(&config)?))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::AppState;
    use crate::perf::PerfCollector;
    use crate::site_intake::tests::{Behind, HOST, intake};
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{HeaderMap, StatusCode, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use std::path::PathBuf;
    use tower::ServiceExt;

    pub(crate) const METHODS: [&str; 7] =
        ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

    /// Every path the gateway routes, read out of its own source — each
    /// `.route("…"` in the crate and each declarable public read — with
    /// its parameters filled in, plus the paths the finish line names
    /// and the few the fallback answers. A route added tomorrow is
    /// walked tomorrow.
    pub(crate) fn every_application_path() -> Vec<String> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        walk(
            &boss_testing::repo_root().join("crates/core/boss-gateway/src"),
            &mut files,
        );
        let mut paths: Vec<String> = files
            .iter()
            .flat_map(|f| {
                let text = std::fs::read_to_string(f).unwrap();
                text.split(".route(")
                    .skip(1)
                    .filter_map(|rest| {
                        rest.trim_start()
                            .strip_prefix('"')?
                            .split('"')
                            .next()
                            .map(str::to_string)
                    })
                    .collect::<Vec<_>>()
            })
            .chain(
                crate::public_reads::PUBLISHABLE
                    .iter()
                    .flat_map(|r| r.matchers.iter().map(|m| m.to_string())),
            )
            .chain(
                crate::public_reads::PUBLIC_BY_DESIGN
                    .iter()
                    .map(|r| r.matcher.to_string()),
            )
            .chain(
                [
                    "/login",
                    "/api/jobs",
                    "/api/auth/me",
                    "/break-glass",
                    "/api/gateway/perf",
                    "/health",
                    "/ux/jobs",
                    "/plugins/review-design.js",
                    site_intake::INQUIRIES,
                    site_intake::VIEWS,
                    site_intake::ROLL,
                ]
                .map(str::to_string),
            )
            // `/` is the one path both own: the site's index.
            .filter(|p| p.starts_with('/') && p != "/")
            .map(|p| {
                p.split('/')
                    .map(|s| if s.contains('{') { "probe" } else { s })
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .collect();
        paths.sort();
        paths.dedup();
        // A scan that found little proves little.
        assert!(paths.len() > 100, "only {} paths: {paths:?}", paths.len());
        for known in [
            "/api/session",
            "/api/jobs/probe",
            "/api/auth/oidc/callback",
            "/dashboard",
        ] {
            assert!(paths.iter().any(|p| p == known), "the scan missed {known}");
        }
        paths
    }

    fn site_dir(case: &str) -> PathBuf {
        let root = boss_testing::scratch_dir(&format!("gateway-site-mode-{case}"));
        let dir = root.join("site");
        boss_testing::create_dir(&dir.join("css"));
        boss_testing::write_file(&dir.join("index.html"), "<!doctype html><title>s</title>");
        boss_testing::write_file(&dir.join("css/site.css"), "body{}");
        boss_testing::write_file(&root.join("outside.txt"), "not yours");
        dir
    }

    /// The site pod, its intake on a socket of its own, and what stood
    /// behind that intake.
    async fn pod(case: &str) -> (Router, Behind) {
        let (app, behind) = intake();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let site = build(&Config {
            listen: "127.0.0.1:0".into(),
            host: HOST.into(),
            dir: site_dir(case).to_str().unwrap().into(),
            intake: format!("http://{at}"),
        })
        .unwrap();
        (site, behind)
    }

    /// The gateway with the same site in front of it, as `main` mounts
    /// it today: the control every parity below is judged by.
    fn gateway(case: &str, behind: &Behind) -> Router {
        let state = Arc::new(AppState {
            session_key: vec![0u8; 32],
            proxy_client: reqwest::Client::new(),
            perf: Arc::new(PerfCollector::new()),
            machine_token: Default::default(),
            machine: boss_gateway::machine_client::MachineClient::unstamped(
                reqwest::Client::builder(),
            )
            .unwrap(),
        });
        let app =
            crate::build_router(None, &crate::public_reads::PublicReads::none()).with_state(state);
        let site = Site::from_values(HOST, site_dir(case).to_str().unwrap())
            .map(|s| s.with_sponsors(SponsorRoll::new(behind.packets.clone())));
        let app = site::mount(app, site);
        let app = inquiries::mount(app, Some(Door::new(HOST, behind.inquiries.clone())));
        dot_segments::mount(cross_site::mount(app))
    }

    /// [`send`], without the `Allow` the application's route table adds
    /// to an answer the site layer gave: axum writes it for the route a
    /// write's path matched, behind the layer (`/` is the application's
    /// too). It is the one difference, and it is the application showing
    /// through; with no route behind the site there is none to write.
    async fn seen(
        app: &Router,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let (status, mut headers, body) = send(app, method, path, headers, body).await;
        headers.remove(header::ALLOW);
        (status, headers, body)
    }

    async fn send(
        app: &Router,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let mut req = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let (status, headers) = (resp.status(), resp.headers().clone());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    const WWW: [(&str, &str); 2] = [("host", HOST), ("cookie", "boss_session=forged")];

    /// Nothing of the application is in the site process. Every path it
    /// routes, under every method, is the site's plain 404 or 405, for
    /// the site's host and for any other, and never a 401: a 401 means
    /// that the application answered.
    #[tokio::test]
    async fn no_application_route_answers_in_site_mode() {
        let (site, behind) = pod("walk").await;
        for path in every_application_path() {
            for method in METHODS {
                for host in [HOST, "boss.site.test", "10.0.0.7:4443"] {
                    let headers = [("host", host), WWW[1]];
                    let (status, h, body) = send(&site, method, &path, &headers, "").await;
                    let read = method == "GET" || method == "HEAD";
                    let want = if read || host != HOST {
                        StatusCode::NOT_FOUND
                    } else {
                        StatusCode::METHOD_NOT_ALLOWED
                    };
                    assert_eq!(status, want, "{method} {host}{path}: {body}");
                    assert!(h.get(header::SET_COOKIE).is_none(), "{method} {path}");
                    assert!(
                        body == "not found\n"
                            || body == "site: GET or HEAD only\n"
                            || (method == "HEAD" && body.is_empty()),
                        "{method} {host}{path} said: {body}"
                    );
                }
            }
        }
        assert!(behind.inquiries.packets().is_empty());
        assert!(behind.inquiries.accounts().is_empty());

        // The control: the same walk meets the application when it is
        // there, so a 404 above is its absence and not a scan of nothing.
        let app = gateway("walk", &behind);
        let (status, _, _) = send(&app, "GET", "/api/jobs", &[("host", "boss.test")], "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    /// `www` answers as it does today: the same status, headers and body
    /// from the pod as from the gateway's own site layer, byte for byte.
    #[tokio::test]
    async fn the_site_answers_as_the_gateways_site_layer_does() {
        let (site, behind) = pod("parity").await;
        let app = gateway("parity", &behind);
        for (method, path) in [
            ("GET", "/"),
            ("HEAD", "/"),
            ("GET", "/css/site.css"),
            ("GET", "/nope.html"),
            ("GET", "/css"),
            ("POST", "/"),
            ("GET", "/site/inquiries"),
            ("GET", "/site/sponsors.json"),
            ("HEAD", "/site/sponsors.json"),
            ("GET", "/../outside.txt"),
            ("GET", "/%2e%2e/outside.txt"),
            ("GET", "/login"),
            ("GET", "/api/auth/me"),
        ] {
            for host in [HOST, "WWW.Site.Test:443"] {
                let headers = [("host", host), WWW[1]];
                let got = seen(&site, method, path, &headers, "").await;
                let want = seen(&app, method, path, &headers, "").await;
                assert_eq!(got, want, "{method} {host}{path}");
            }
        }
        let cross = [
            WWW[0],
            ("content-type", "application/json"),
            ("sec-fetch-site", "same-site"),
        ];
        let got = seen(&site, "POST", inquiries::PATH, &cross, "{}").await;
        assert_eq!(got.0, StatusCode::FORBIDDEN);
        assert_eq!(got, seen(&app, "POST", inquiries::PATH, &cross, "{}").await);
    }

    /// The form: every answer the visitor gets, and everything written,
    /// is what the gateway's own door gives and writes.
    #[tokio::test]
    async fn the_form_files_through_the_intake_exactly_what_the_door_files() {
        const FORM: &str = "application/x-www-form-urlencoded";
        const JSON: &str = "application/json";
        let good = json!({"name": " Ada ", "email": "Ada@Example.org", "need": "support",
                          "message": "We need help.", "company": "Engines"})
        .to_string();
        let no_company = json!({"name": "Ada", "email": "a@b.io", "need": "other",
                                "message": "hi"})
        .to_string();
        let bot = json!({"website": "http://spam.example"}).to_string();
        let cases = [
            (
                FORM,
                "name=Ada&email=a%40b.io&need=hosting&message=Host+us%3F",
            ),
            (JSON, good.as_str()),
            (JSON, no_company.as_str()),
            (JSON, bot.as_str()),
            (FORM, "name=&email=a%40b.io&need=other&message=hi"),
            ("text/plain", "hello"),
        ];
        let (site, through) = pod("form").await;
        let (_, beside) = intake();
        let app = gateway("form", &beside);
        for (i, (content_type, body)) in cases.iter().enumerate() {
            let ip = format!("203.0.113.{i}");
            let headers = [
                WWW[0],
                WWW[1],
                ("content-type", *content_type),
                ("cf-connecting-ip", ip.as_str()),
                ("referer", "https://www.site.test/pricing?ref=x"),
            ];
            let got = seen(&site, "POST", inquiries::PATH, &headers, body).await;
            let want = seen(&app, "POST", inquiries::PATH, &headers, body).await;
            assert_eq!(got, want, "{content_type} {body}");
        }
        assert_eq!(through.inquiries.packets().len(), 3);
        assert_eq!(through.inquiries.packets(), beside.inquiries.packets());
        assert_eq!(through.inquiries.accounts(), beside.inquiries.accounts());
    }

    /// One address past the hourly limit is told to wait, before the
    /// intake hears of it.
    #[tokio::test]
    async fn the_forms_limit_holds_in_the_pod() {
        let (site, behind) = pod("limit").await;
        let headers = [WWW[0], ("content-type", "application/json")];
        for n in 1..=inquiries::LIMIT + 1 {
            let (status, _, _) = send(&site, "POST", inquiries::PATH, &headers, "{}").await;
            let want = if n > inquiries::LIMIT {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::BAD_REQUEST
            };
            assert_eq!(status, want, "post {n}");
        }
        assert!(behind.inquiries.packets().is_empty());
    }

    /// With the intake dark, pages are still served, and the form and the
    /// roll say so instead of pretending.
    #[tokio::test]
    async fn a_dark_intake_costs_the_form_and_the_roll_and_no_page() {
        let dark = boss_testing::dark_port();
        let site = build(&Config {
            listen: "127.0.0.1:0".into(),
            host: HOST.into(),
            dir: site_dir("dark").to_str().unwrap().into(),
            intake: dark.base.clone(),
        })
        .unwrap();
        assert_eq!(send(&site, "GET", "/", &WWW, "").await.0, StatusCode::OK);
        let roll = send(&site, "GET", "/site/sponsors.json", &WWW, "").await;
        assert_eq!(roll.0, StatusCode::SERVICE_UNAVAILABLE, "{}", roll.2);
        let headers = [WWW[0], ("content-type", "application/json")];
        let body = json!({"name": "A", "email": "a@b.io", "need": "other", "message": "m"});
        let form = send(&site, "POST", inquiries::PATH, &headers, &body.to_string()).await;
        assert_eq!(form.0, StatusCode::SERVICE_UNAVAILABLE, "{}", form.2);
    }

    /// A roll the gateway could not refresh is not served as a fresh one.
    #[tokio::test]
    async fn a_dark_roll_is_not_passed_off_as_current() {
        let (site, behind) = pod("roll").await;
        *behind.packets.fail.lock().unwrap() = true;
        let (status, _, _) = send(&site, "GET", "/site/sponsors.json", &WWW, "").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    /// A page served is a view handed over, with the one odd view left
    /// out and the rest of its batch recorded.
    #[tokio::test]
    async fn views_reach_the_sensor_and_one_odd_view_does_not_cost_the_batch() {
        use crate::visits::Upstream;
        let (app, behind) = intake();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = Client::new(&format!("http://{at}/")).unwrap();

        let (recorder, mut rx) = Recorder::channel(8);
        let site = Site::from_values(HOST, site_dir("views").to_str().unwrap())
            .unwrap()
            .with_visits(recorder);
        let app = router(site, Door::filing_through(HOST, Arc::new(client.clone())));
        let long = format!("/{}", "/".repeat(2000));
        for path in ["/", long.as_str(), "/index.html"] {
            let (status, _, _) = send(&app, "GET", path, &WWW, "").await;
            assert_eq!(status, StatusCode::OK, "{path}");
        }
        assert_eq!(visits::drain(&mut rx, &client, "ignored").await, 3);
        let seen = behind.views.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].0, "www-visits", "the gateway names the sensor");
        let paths: Vec<&Value> = seen[0].1.iter().map(|r| &r["payload"]["path"]).collect();
        assert_eq!(paths, [&json!("/"), &json!("/index.html")]);

        // A batch of nothing but odd views is not sent at all.
        client
            .record("ignored", &[json!({"no": "view"})])
            .await
            .unwrap();
        assert_eq!(behind.views.0.lock().unwrap().len(), 1);
    }

    /// The instance as it runs today names no intake address, and gets
    /// nothing of it: the listener's future is over before it is polled
    /// twice. An address that cannot be bound is the same to the gateway.
    #[tokio::test]
    async fn the_gateway_has_no_intake_unless_one_is_named_and_never_stops_for_it() {
        use futures::FutureExt;
        let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = taken.local_addr().unwrap().to_string();
        for (host, listen) in [
            (Some(HOST), None),
            (None, Some(address.clone())),
            (None, None),
        ] {
            let ended =
                crate::serve_intake(host.map(str::to_string), listen, std::future::pending())
                    .now_or_never();
            assert!(ended.is_some_and(|r| r.is_ok()), "{host:?}");
        }
        let refused =
            crate::serve_intake(Some(HOST.into()), Some(address), std::future::pending()).await;
        assert!(refused.is_ok(), "a taken address must not end the gateway");
    }

    #[test]
    fn only_the_word_site_is_site_mode_and_no_argument_is_the_gateway() {
        let of = |args: &[&str]| role(args.iter().map(|a| a.to_string()));
        assert_eq!(of(&[]), Ok(Role::Gateway));
        assert_eq!(of(&["site"]), Ok(Role::Site));
        for bad in [
            &["Site"][..],
            &["sit"],
            &["--site"],
            &[""],
            &["site", "site"],
        ] {
            assert!(of(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn every_setting_is_required() {
        let full = |k: &str| {
            Some(
                match k {
                    "BOSS_SITE_LISTEN" => "0.0.0.0:8080",
                    "BOSS_SITE_HOST" => "www.site.test",
                    "BOSS_SITE_DIR" => "/site",
                    "BOSS_SITE_INTAKE_URL" => "http://intake:1",
                    _ => return None,
                }
                .to_string(),
            )
        };
        assert!(Config::from(full).is_ok());
        for name in [
            "BOSS_SITE_LISTEN",
            "BOSS_SITE_HOST",
            "BOSS_SITE_DIR",
            "BOSS_SITE_INTAKE_URL",
        ] {
            for absent in [None, Some("  ".to_string())] {
                let got = Config::from(|k| if k == name { absent.clone() } else { full(k) });
                assert!(got.is_err_and(|e| e.contains(name)), "{name}");
            }
        }
        let file = |k: &str| match k {
            "BOSS_SITE_INTAKE_URL" => Some("file:///etc".to_string()),
            k => full(k),
        };
        assert!(Config::from(file).is_err());
    }

    /// One credential is enough to refuse, named and never printed.
    #[test]
    fn a_process_that_holds_a_credential_is_named_and_refused() {
        let vars = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        for (name, value) in [
            ("BOSS_SESSION_KEY", "/var/lib/boss-gateway/session.key"),
            ("BOSS_POSTGRES_URL", "postgres://hunter2@db/boss"),
            ("ANY_NAME_AT_ALL", "postgresql://db/boss"),
            ("BOSS_MACHINE_TOKEN_DIR", "/etc/boss/machine-token"),
            ("BOSS_OIDC_CLIENT_SECRET", "hunter2"),
            ("SMTP_PASSWORD", "hunter2"),
            ("UPSTREAM", "https://hunter2@host/x"),
            ("TLS", "-----BEGIN PRIVATE KEY-----"),
        ] {
            let found = held(vars(&[(name, value)]), |_| false);
            assert_eq!(found, [name.to_string()]);
            assert!(!found.join(",").contains("hunter2"));
        }
        for file in FILES {
            assert_eq!(held(vec![], |p| p == Path::new(file)), [file.to_string()]);
        }
        // What the pod does carry: its settings, the cluster's service
        // variables, and a name with no value.
        let clean = vars(&[
            ("BOSS_SITE_LISTEN", "0.0.0.0:8080"),
            ("BOSS_SITE_HOST", "www.site.test"),
            ("BOSS_SITE_DIR", "/opt/boss/site"),
            ("BOSS_SITE_INTAKE_URL", "http://boss-site-intake:4444"),
            ("KUBERNETES_PORT", "tcp://10.96.0.1:443"),
            ("BOSS_POSTGRES_SERVICE_HOST", "10.96.0.2"),
            ("BOSS_POSTGRES_URL", ""),
            ("PATH", "/usr/bin"),
            ("RUST_LOG", "info"),
        ]);
        assert!(held(clean, |_| false).is_empty());
    }
}
