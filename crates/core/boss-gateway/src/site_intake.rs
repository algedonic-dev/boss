//! The site's intake — the one narrow way from the site pod to the
//! company (front door row A2, design 8b43be21, decided by David
//! 2026-11-29; backlog 53486ae9).
//!
//! WHY. The public site and the application are one process today, and
//! that process holds the session key, the machine token and the
//! database URL (findings F1 and F2). The site moves into a pod that
//! holds none of them (site_mode.rs), so what it still needs from the
//! company — file an inquiry, count a view, read the sponsor roll — it
//! asks here, and the gateway signs.
//!
//! THREE SHAPES AND NOTHING ELSE. `POST` [`INQUIRIES`] takes the fields
//! a visitor typed and the referring page; `POST` [`VIEWS`] takes one
//! batch of page views; `GET` [`ROLL`] answers the finished roll.
//! Every other path is a 404 from a router that holds these three
//! routes: no proxy, no session, no file is behind it. A body with a
//! field the shape does not name is refused, and a refusal repeats
//! nothing that was sent. The pod never names a kind, a subject, an
//! account, an actor, a sensor or an upstream path: the bodies written
//! are built here, from the typed value, by the same code the
//! gateway's own door uses (`inquiries::Direct`).
//!
//! A CALLER IS NOT BELIEVED. Who may connect is the network policy's
//! decision. What a connection may do is decided here, as if the pod
//! were someone else's: the inquiry is validated again by
//! `inquiries::validate`, and each reading by [`Reading::refusal`],
//! which holds its length, its vocabulary and its instant. No header
//! but the content type is read, so nothing a caller asserts about
//! itself has an effect. The total bound on accepted inquiries and
//! stored views is front door row A3's, and lands before `www` opens.
//!
//! OFF UNTIL IT IS NAMED. [`listen_from`] is `None` unless
//! [`LISTEN_ENV`] names an address; no manifest names one yet, and
//! without it `main` builds and binds nothing of this module.
//!
//! WIRE CHANGES: the pod and the gateway roll separately and this side
//! refuses unknown fields, so a new field ships here before the pod
//! sends it.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::inquiries::{self, Fields, Filing, Inquiry, Unfiled};
use crate::sponsors::{self, Roll, RollSource, SponsorRoll};
use crate::visits;

/// The three paths, named once for both ends.
pub const INQUIRIES: &str = "/site-intake/inquiries";
pub const VIEWS: &str = "/site-intake/views";
pub const ROLL: &str = "/site-intake/sponsors.json";

/// The address the gateway's intake listens on. Unset: no intake.
pub const LISTEN_ENV: &str = "BOSS_SITE_INTAKE_LISTEN";

/// Where the site pod finds it.
pub const URL_ENV: &str = "BOSS_SITE_INTAKE_URL";

/// The longest body read: a full batch of readings at their longest is
/// under 100 KiB, and an inquiry is under its own door's 64.
const BODY_LIMIT: usize = 128 * 1024;

/// The longest referring page an inquiry carries, in characters. The
/// site cuts to it, so a long `Referer` never costs a visitor the form.
const REFERRER_MAX: usize = 2048;

/// The longest path and referring host a reading carries, in bytes.
const PATH_MAX: usize = 1024;
const HOST_MAX: usize = 253;
const COUNTRY_MAX: usize = 8;

/// How far from now a reading's instant may be. The pod drains every ten
/// seconds and never retries, so a reading outside this is not a page
/// view that just happened.
const INSTANT_WITHIN: chrono::TimeDelta = chrono::TimeDelta::minutes(10);

/// Longer than the two ten-second upstream calls an inquiry makes, so
/// the pod does not tell a visitor to try again while the packet opens.
const HANDED_WITHIN: Duration = Duration::from_secs(25);

/// An inquiry as it is handed over.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Handed {
    name: String,
    email: String,
    company: String,
    need: String,
    message: String,
    referrer: String,
}

impl Handed {
    fn of(inq: &Inquiry, referrer: &str) -> Self {
        Self {
            name: inq.name.clone(),
            email: inq.email.clone(),
            company: inq.company.clone().unwrap_or_default(),
            need: inq.need.clone(),
            message: inq.message.clone(),
            referrer: referrer.chars().take(REFERRER_MAX).collect(),
        }
    }

    /// The inquiry this is, judged again, and the page it came from.
    fn judged(self) -> Result<(Inquiry, String), Vec<String>> {
        let inq = inquiries::validate(&Fields {
            name: self.name,
            email: self.email,
            company: self.company,
            need: self.need,
            message: self.message,
            website: String::new(),
        })?;
        if self.referrer.chars().count() > REFERRER_MAX {
            return Err(vec![format!(
                "referrer is longer than {REFERRER_MAX} characters"
            )]);
        }
        Ok((inq, self.referrer))
    }
}

/// One page view as it is handed over: what `visits::View::reading`
/// writes, read back by name.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reading {
    external_id: String,
    observed_at: DateTime<Utc>,
    payload: Payload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    path: String,
    referrer_host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    country: Option<String>,
    ua_class: String,
    observed_at: DateTime<Utc>,
}

impl Reading {
    /// Why this is not a page view that just happened, or `None`. Both
    /// ends ask it: the pod to leave one out, the intake to refuse.
    fn refusal(&self, now: DateTime<Utc>) -> Option<&'static str> {
        let p = &self.payload;
        if uuid::Uuid::parse_str(&self.external_id).is_err() {
            return Some("external_id is not a uuid");
        }
        if p.observed_at != self.observed_at {
            return Some("the two instants differ");
        }
        if (now - self.observed_at).abs() > INSTANT_WITHIN {
            return Some("observed_at is not now");
        }
        if !p.path.starts_with('/') || p.path.len() > PATH_MAX {
            return Some("path is not a path, or is too long");
        }
        if p.referrer_host.len() > HOST_MAX {
            return Some("referrer_host is too long");
        }
        if p.country.as_ref().is_some_and(|c| {
            c.is_empty() || c.len() > COUNTRY_MAX || !c.bytes().all(|b| b.is_ascii_alphanumeric())
        }) {
            return Some("country is not a country code");
        }
        if !["phone", "desktop", "bot"].contains(&p.ua_class.as_str()) {
            return Some("ua_class is not one of the three");
        }
        None
    }
}

/// What the three routes act through.
pub struct Intake {
    pub filing: Arc<dyn Filing>,
    pub views: Arc<dyn visits::Upstream>,
    pub sensor: String,
    pub roll: SponsorRoll,
}

impl Intake {
    /// The gateway's own: the doors the site uses in-process today,
    /// signed as the gateway, for the site `host`.
    pub fn from_env(host: &str) -> Self {
        Self {
            filing: Arc::new(inquiries::Direct::new(
                host,
                Arc::new(inquiries::Services::from_env()),
            )),
            views: Arc::new(visits::JobsApi::from_env()),
            sensor: visits::Recorder::sensor_from_env(),
            roll: SponsorRoll::new(Arc::new(sponsors::JobsApi::from_env())),
        }
    }
}

/// The address to listen on, or `None` when none is named — the inert
/// spelling, as an empty `BOSS_SITE_HOST` is the site's.
pub fn listen_from(named: Option<&str>) -> Option<String> {
    named
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string)
}

/// This router belongs only to the intake's dedicated listener.
pub fn router(intake: Intake) -> Router {
    Router::new()
        .route(INQUIRIES, post(inquiry))
        .route(VIEWS, post(views))
        .route(ROLL, get(roll))
        .fallback(|| async { crate::site::not_found() })
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(Arc::new(intake))
}

async fn inquiry(
    State(intake): State<Arc<Intake>>,
    handed: Result<Json<Handed>, JsonRejection>,
) -> Response {
    let Json(handed) = match handed {
        Ok(h) => h,
        // The parser's text would repeat what was sent.
        Err(why) => return answer(why.status(), json!({"refused": "shape"})),
    };
    let (inq, referrer) = match handed.judged() {
        Ok(judged) => judged,
        Err(problems) => return answer(StatusCode::BAD_REQUEST, json!({"refused": problems})),
    };
    match intake.filing.file(&inq, &referrer).await {
        Ok(packet) => answer(StatusCode::CREATED, json!({"packet": packet})),
        // The upstream's answer is the gateway's log's, not the pod's.
        Err(Unfiled { said, why }) => {
            tracing::warn!(email = %inq.email, why, "{said}");
            answer(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"refused": "upstream"}),
            )
        }
    }
}

async fn views(
    State(intake): State<Arc<Intake>>,
    handed: Result<Json<Vec<Reading>>, JsonRejection>,
) -> Response {
    let Json(readings) = match handed {
        Ok(r) => r,
        Err(why) => return answer(why.status(), json!({"refused": "shape"})),
    };
    if readings.is_empty() || readings.len() > visits::BATCH {
        return answer(
            StatusCode::BAD_REQUEST,
            json!({"refused": format!("a batch is 1 to {} readings", visits::BATCH)}),
        );
    }
    let now = boss_clock_client::wall_now();
    if let Some(why) = readings.iter().find_map(|r| r.refusal(now)) {
        return answer(StatusCode::BAD_REQUEST, json!({"refused": why}));
    }
    // Written from the typed value, so a reading holds what the shape
    // names and nothing a caller added.
    let typed: Vec<Value> = readings.iter().map(|r| json!(r)).collect();
    match intake.views.record(&intake.sensor, &typed).await {
        Ok(()) => answer(StatusCode::OK, json!({"recorded": typed.len()})),
        Err(why) => {
            tracing::warn!(
                readings = typed.len(),
                why,
                "site intake: a batch of page views was not recorded"
            );
            answer(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"refused": "upstream"}),
            )
        }
    }
}

/// The roll as the site itself would answer it, cache and stale mark
/// included: a pod asking in a loop costs one jobs read a minute.
async fn roll(State(intake): State<Arc<Intake>>) -> Response {
    intake.roll.respond().await
}

fn answer(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// The site pod's end: the three ports the site is built on, answered by
/// the intake. It signs nothing and holds nothing to sign with.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
}

impl Client {
    /// `base` is the intake's origin, `http://host:port`.
    pub fn new(base: &str) -> Result<Self, String> {
        Ok(Self {
            // The plain client, with no redirect followed and no proxy
            // used: what a visitor typed goes to the intake or nowhere.
            http: boss_gateway::machine_client::finish(
                reqwest::Client::builder().timeout(HANDED_WITHIN),
            )
            .map_err(|e| format!("the intake client: {e}"))?,
            base: base.trim_end_matches('/').to_string(),
        })
    }

    async fn post(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<(reqwest::StatusCode, String), String> {
        let resp = self
            .http
            .post(format!("{}{path}", self.base))
            .json(body)
            .send()
            .await
            .map_err(|e| format!("{path}: unreachable: {e}"))?;
        let status = resp.status();
        Ok((status, resp.text().await.unwrap_or_default()))
    }
}

#[async_trait::async_trait]
impl Filing for Client {
    async fn file(&self, inq: &Inquiry, referrer: &str) -> Result<String, Unfiled> {
        let unfiled = |why: String| Unfiled {
            said: "site inquiry: the intake did not file it",
            why,
        };
        let (status, text) = self
            .post(INQUIRIES, &Handed::of(inq, referrer))
            .await
            .map_err(unfiled)?;
        if status != reqwest::StatusCode::CREATED {
            return Err(unfiled(format!("{INQUIRIES}: answered {status}: {text}")));
        }
        serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["packet"].as_str().map(str::to_string))
            .ok_or_else(|| unfiled(format!("{INQUIRIES}: answered without a packet: {text}")))
    }
}

#[async_trait::async_trait]
impl visits::Upstream for Client {
    /// The sensor is the gateway's to name. A view the intake would
    /// refuse is left out here and said, so one visitor's odd header
    /// does not cost the batch it is in.
    async fn record(&self, _sensor: &str, readings: &[Value]) -> Result<(), String> {
        let now = boss_clock_client::wall_now();
        let mut left_out = BTreeSet::new();
        let kept: Vec<Reading> = readings
            .iter()
            .filter_map(|r| {
                let refused = match serde_json::from_value::<Reading>(r.clone()) {
                    Ok(reading) => match reading.refusal(now) {
                        None => return Some(reading),
                        Some(why) => why,
                    },
                    Err(_) => "not a reading",
                };
                left_out.insert(refused);
                None
            })
            .collect();
        if kept.len() < readings.len() {
            tracing::warn!(
                left_out = readings.len() - kept.len(),
                reasons = ?left_out,
                "site visits: page views the intake would refuse were left out of the batch"
            );
        }
        if kept.is_empty() {
            return Ok(());
        }
        let (status, text) = self.post(VIEWS, &kept).await?;
        if status.is_success() {
            return Ok(());
        }
        Err(format!("{VIEWS}: answered {status}: {text}"))
    }
}

#[async_trait::async_trait]
impl RollSource for Client {
    /// A stale copy is refused: the site would serve it as a fresh one.
    async fn roll(&self) -> Result<Roll, String> {
        let resp = self
            .http
            .get(format!("{}{ROLL}", self.base))
            .send()
            .await
            .map_err(|e| format!("{ROLL}: unreachable: {e}"))?;
        if resp.status() != reqwest::StatusCode::OK {
            return Err(format!("{ROLL}: answered {}", resp.status()));
        }
        if let Some(age) = resp.headers().get(sponsors::STALE) {
            return Err(format!("{ROLL}: answered a stale roll, {age:?} seconds"));
        }
        resp.json()
            .await
            .map_err(|e| format!("{ROLL}: not a roll: {e}"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::Request;
    use http_body_util::BodyExt;
    use std::sync::Mutex;
    use tower::ServiceExt;

    pub(crate) const HOST: &str = "www.site.test";

    #[derive(Default)]
    pub(crate) struct Views(pub(crate) Mutex<Vec<(String, Vec<Value>)>>);

    #[async_trait::async_trait]
    impl visits::Upstream for Views {
        async fn record(&self, sensor: &str, readings: &[Value]) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .push((sensor.to_string(), readings.to_vec()));
            Ok(())
        }
    }

    /// The jobs listing the roll is projected from; `fail` darkens it.
    #[derive(Default)]
    pub(crate) struct Packets {
        pub(crate) fail: Mutex<bool>,
    }

    #[async_trait::async_trait]
    impl sponsors::ClosedSponsorships for Packets {
        async fn page(&self, _: usize, _: usize) -> Result<sponsors::Page, String> {
            if *self.fail.lock().unwrap() {
                return Err("connection refused".into());
            }
            Ok(sponsors::Page {
                data: vec![json!({
                    "id": "job-1", "opened_on": "2026-11-02",
                    "metadata": {"sponsor_roll_name": "Ada", "customer_email": "ada@example.org"},
                    "steps": [{"spec_slug": "decide", "status": "completed",
                               "metadata": {"public_thanks": "yes"}}],
                })],
                total: 1,
            })
        }
    }

    pub(crate) struct Behind {
        pub(crate) inquiries: Arc<inquiries::tests::Stub>,
        pub(crate) views: Arc<Views>,
        pub(crate) packets: Arc<Packets>,
    }

    /// The intake over in-memory services, and what they recorded.
    pub(crate) fn intake() -> (Router, Behind) {
        let behind = Behind {
            inquiries: inquiries::tests::Stub::new(),
            views: Arc::default(),
            packets: Arc::default(),
        };
        let app = router(Intake {
            filing: Arc::new(inquiries::Direct::new(HOST, behind.inquiries.clone())),
            views: behind.views.clone(),
            sensor: "www-visits".into(),
            roll: SponsorRoll::new(behind.packets.clone()),
        });
        (app, behind)
    }

    async fn send(app: &Router, method: &str, path: &str, body: &str) -> (StatusCode, String) {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn good() -> Value {
        json!({"name": "Ada", "email": "ada@example.org", "company": "", "need": "hosting",
               "message": "Can you host us?", "referrer": "https://www.site.test/pricing"})
    }

    fn view() -> Value {
        visits::View::of("/", &Default::default(), boss_clock_client::wall_now()).reading()
    }

    #[test]
    fn the_listener_is_off_until_an_address_is_named() {
        assert_eq!(listen_from(None), None);
        assert_eq!(listen_from(Some("")), None);
        assert_eq!(listen_from(Some("  ")), None);
        assert_eq!(
            listen_from(Some("0.0.0.0:9")),
            Some("0.0.0.0:9".to_string())
        );
    }

    /// The whole allowlist, from the outside: the application's own paths
    /// and methods, read out of the source, meet a 404 or a 405.
    #[tokio::test]
    async fn the_intake_answers_three_routes_and_no_other() {
        let (app, behind) = intake();
        let mine = [(INQUIRIES, "POST"), (VIEWS, "POST"), (ROLL, "GET")];
        for path in crate::site_mode::tests::every_application_path() {
            for method in crate::site_mode::tests::METHODS {
                let own = mine.iter().find(|(p, _)| *p == path);
                if own.is_some_and(|(_, m)| *m == method || (*m == "GET" && method == "HEAD")) {
                    continue;
                }
                let (status, body) = send(&app, method, &path, "{}").await;
                let want = match own {
                    Some(_) => StatusCode::METHOD_NOT_ALLOWED,
                    None => StatusCode::NOT_FOUND,
                };
                assert_eq!(status, want, "{method} {path}: {body}");
            }
        }
        assert!(behind.inquiries.packets().is_empty());
        assert!(behind.views.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_inquiry_is_filed_with_the_gateways_own_bodies() {
        let (app, behind) = intake();
        let (status, body) = send(&app, "POST", INQUIRIES, &good().to_string()).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body, r#"{"packet":"packet-1"}"#);
        let packet = &behind.inquiries.packets()[0];
        assert_eq!(packet["kind"], inquiries::KIND);
        assert_eq!(packet["owner_id"], boss_gateway::passkey::GATEWAY_ACTOR);
        assert_eq!(packet["metadata"]["source"], format!("site:{HOST}"));
        assert_eq!(packet["metadata"]["path"], "/pricing");
    }

    /// What a pod that is someone else's could try: name the envelope,
    /// skip the form's checks, send another shape.
    #[tokio::test]
    async fn an_inquiry_out_of_shape_is_refused_and_nothing_is_written() {
        let (app, behind) = intake();
        let with = |key: &str, value: Value| {
            let mut v = good();
            v[key] = value;
            v
        };
        let mut missing = good();
        missing.as_object_mut().unwrap().remove("referrer");
        for (case, body) in [
            ("a kind", with("kind", json!("ops-request"))),
            ("an owner", with("owner_id", json!("emp-david"))),
            ("metadata", with("metadata", json!({}))),
            ("the honeypot", with("website", json!(""))),
            ("an address out of shape", with("email", json!("nobody"))),
            ("a need no one declared", with("need", json!("sales"))),
            ("a long message", with("message", json!("x".repeat(4001)))),
            ("a long referrer", with("referrer", json!("x".repeat(2049)))),
            ("a missing field", missing),
            ("a list", json!([good()])),
        ] {
            let (status, text) = send(&app, "POST", INQUIRIES, &body.to_string()).await;
            assert!(
                status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
                "{case}: {status} {text}"
            );
        }
        let huge = with("message", json!("x".repeat(BODY_LIMIT))).to_string();
        let (status, _) = send(&app, "POST", INQUIRIES, &huge).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(behind.inquiries.accounts().is_empty());
        assert!(behind.inquiries.packets().is_empty());
    }

    /// A refusal repeats nothing that was sent.
    #[tokio::test]
    async fn a_refusal_does_not_reflect_its_input() {
        let (app, _) = intake();
        for path in [INQUIRIES, VIEWS] {
            let (_, text) = send(&app, "POST", path, r#"{"marker-sent-in":"x"}"#).await;
            assert!(!text.contains("marker-sent-in"), "{path}: {text}");
        }
    }

    #[tokio::test]
    async fn a_batch_of_views_is_recorded_on_the_gateways_sensor_unchanged() {
        let (app, behind) = intake();
        let batch = json!([view(), view()]);
        let (status, body) = send(&app, "POST", VIEWS, &batch.to_string()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let seen = behind.views.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "www-visits");
        assert_eq!(json!(seen[0].1), batch, "a reading is what the site wrote");
    }

    #[tokio::test]
    async fn a_view_out_of_shape_refuses_the_batch_and_nothing_is_written() {
        let (app, behind) = intake();
        let now = boss_clock_client::wall_now();
        let edit = |at: &str, value: Value| {
            let mut v = view();
            *v.pointer_mut(at).unwrap() = value;
            v
        };
        let extra = |at: &str| {
            let mut v = view();
            v.pointer_mut(at)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("ip".into(), json!("203.0.113.9"));
            v
        };
        let moved = |at: DateTime<Utc>| {
            let mut v = view();
            v["observed_at"] = json!(at);
            v["payload"]["observed_at"] = json!(at);
            v
        };
        let country = |c: &str| {
            let mut v = view();
            v["payload"]["country"] = json!(c);
            v
        };
        for (case, bad) in [
            ("an id that is no uuid", edit("/external_id", json!("1"))),
            ("another field", extra("")),
            ("another payload field", extra("/payload")),
            ("a path that is none", edit("/payload/path", json!("x"))),
            (
                "a long path",
                edit("/payload/path", json!(format!("/{}", "x".repeat(PATH_MAX)))),
            ),
            (
                "a long host",
                edit("/payload/referrer_host", json!("x".repeat(HOST_MAX + 1))),
            ),
            (
                "a class no one counts",
                edit("/payload/ua_class", json!("tv")),
            ),
            ("a long country", country("ABCDEFGHI")),
            ("a country that is none", country("<b>")),
            ("instants that differ", edit("/observed_at", json!(now))),
            ("last week", moved(now - chrono::TimeDelta::days(7))),
            ("next week", moved(now + chrono::TimeDelta::days(7))),
        ] {
            let body = json!([view(), bad]).to_string();
            let (status, text) = send(&app, "POST", VIEWS, &body).await;
            assert!(
                status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
                "{case}: {status} {text}"
            );
        }
        let over: Vec<Value> = (0..=visits::BATCH).map(|_| view()).collect();
        for body in [json!([]), json!(over)] {
            let (status, _) = send(&app, "POST", VIEWS, &body.to_string()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        assert!(behind.views.0.lock().unwrap().is_empty());
    }

    /// The bounds leave room for a full batch of the longest readings.
    #[tokio::test]
    async fn a_full_batch_of_the_longest_views_is_taken() {
        let (app, _) = intake();
        let mut long = view();
        long["payload"]["path"] = json!(format!("/{}", "x".repeat(PATH_MAX - 1)));
        long["payload"]["referrer_host"] = json!("x".repeat(HOST_MAX));
        long["payload"]["country"] = json!("X".repeat(COUNTRY_MAX));
        let batch: Vec<Value> = (0..visits::BATCH).map(|_| long.clone()).collect();
        let (status, text) = send(&app, "POST", VIEWS, &json!(batch).to_string()).await;
        assert_eq!(status, StatusCode::OK, "{text}");
    }

    /// The site caches what it is given as current, so a copy the gateway
    /// marks stale is refused here; the same copy unmarked is the control.
    #[tokio::test]
    async fn a_roll_marked_stale_is_refused_by_the_site() {
        for (stale, taken) in [(true, false), (false, true)] {
            let app = Router::new().route(
                ROLL,
                get(move || async move {
                    let mut resp = r#"{"sponsors":[],"anonymous_count":2}"#.into_response();
                    if stale {
                        resp.headers_mut()
                            .insert(sponsors::STALE, HeaderValue::from_static("61"));
                    }
                    resp
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await });
            let client = Client::new(&format!("http://{at}")).unwrap();
            assert_eq!(client.roll().await.is_ok(), taken, "stale {stale}");
        }
    }

    #[tokio::test]
    async fn the_roll_is_the_finished_document_and_no_packet() {
        let (app, _) = intake();
        let (status, text) = send(&app, "GET", ROLL, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            text,
            r#"{"sponsors":[{"month":"2026-11","name":"Ada"}],"anonymous_count":0}"#
        );
    }
}
