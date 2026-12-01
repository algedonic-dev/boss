//! Generic cookie-gated reverse proxy.
//!
//! Replaces 13 near-identical per-service proxy modules. Every
//! `/api/<service>/*` route behaves the same way:
//!   1. Require a valid `boss_session` cookie; return 401 on miss.
//!      Login + cookie minting runs through local-auth (the v1 OSS
//!      auth path).
//!   1a. Refuse any method but GET/HEAD/OPTIONS from a read-only
//!      session (a guest's `visitor` or `audit-readonly`) with a named 403, before
//!      any upstream is contacted — [`read_only_write_refusal`].
//!   2. Forward the request to the owning service's HTTP port,
//!      stripping hop-by-hop headers both ways, streaming the body.
//!   3. Surface upstream errors as 502 with a short reason string.
//!
//! Each route gets a `ProxyConfig` (name, env-var-overridable default
//! upstream URL). There is no per-route fallback: the only one answered
//! the policy service's `my-scope` with an empty scope when the upstream
//! was down, for a fetch the web no longer makes, and went with that
//! endpoint (backlog 5a914364 S2).

use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use tracing::warn;

use crate::AppState;
use boss_core::machine_token;
use boss_gateway::session::{self, Session, find_cookie};

/// The named refusal a read-only session's write gets at the edge —
/// see [`read_only_write_refusal`].
pub(crate) const READ_ONLY_REFUSAL: &str = "a read-only session cannot write";

/// Static configuration for a single reverse-proxy mount point.
pub struct ProxyConfig {
    /// Service slug, e.g. `"commerce"`. Used in log messages and to
    /// derive the environment variable name (`BOSS_<NAME>_UPSTREAM`).
    pub name: &'static str,
    /// OnceLock storing the resolved upstream URL (env var or
    /// `boss_ports::url(name)`).
    pub upstream: OnceLock<String>,
}

impl ProxyConfig {
    /// Build a config that always proxies. The default upstream URL is
    /// pulled from `boss_ports::url(name)` at first-use; the
    /// `BOSS_<NAME>_UPSTREAM` env var still wins when set.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            upstream: OnceLock::new(),
        }
    }

    pub(crate) fn upstream_url(&self) -> &str {
        self.upstream.get_or_init(|| {
            let env_key = format!("BOSS_{}_UPSTREAM", self.name.to_uppercase());
            if let Ok(v) = std::env::var(&env_key) {
                return v;
            }
            // boss_ports uses kebab-case slugs; this proxy table has a
            // few snake_case ones (subject_kinds). Normalize.
            //
            // A `port_alias` field used to sit beside `name` for a
            // proxy slug that looks up a DIFFERENT service's port. It
            // had one user in its life — `aliased("design", "docs")`,
            // the design corpus on boss-docs-api — and went with that
            // service on 2026-09-10 (backlog f5da586c) rather than
            // staying as a mechanism with nothing to mech. The next
            // proxy that needs one is ten lines; a constructor no
            // caller reaches is a dead_code warning and a reader's
            // wrong turn.
            boss_ports::url(&self.name.replace('_', "-"))
        })
    }
}

/// Per-route proxy entry point. Wire like:
///
/// ```ignore
/// .route(
///     "/api/commerce/{*rest}",
///     axum::routing::any(|s, r| proxy::handle(s, r, &COMMERCE)),
/// )
/// ```
pub async fn handle(
    State(state): State<Arc<AppState>>,
    req: Request,
    config: &'static ProxyConfig,
) -> Response {
    if let Some(refusal) = writer_gate(req.headers(), req.method(), req.uri().path(), &state) {
        return refusal;
    }
    forward_to_upstream(state, req, config).await
}

/// The edge's two questions, in order: is there a session (401 if
/// not), and may it send this method (the named 403 if not). `Some` is
/// the refusal to answer with; `None` lets the request through. Shared
/// by every session-gated proxy and by the gateway's own writes that
/// are not auth ceremonies (`/api/gateway/perf/reset`).
pub(crate) fn writer_gate(
    headers: &HeaderMap,
    method: &Method,
    path: &str,
    state: &AppState,
) -> Option<Response> {
    match valid_session(headers, &state.session_key) {
        None => Some(unauthorized()),
        Some(session) => read_only_write_refusal(&session, method, path),
    }
}

/// A read-only session may read and must never write, and the gateway
/// says so HERE, before any upstream sees the request (backlog
/// 07e797b4, 2026-09-25). The blast-radius sweep of car e2209174 found
/// about 110 upstream write routes — dispatcher rule publish/retire,
/// `POST /api/jobs`, the scheduling calendar token, ~27 ledger writes,
/// messages with no ownership check — that authorize no caller, so any
/// valid session reached them, including the anonymous one
/// `POST /api/auth/guest` mints on a guest-enabled instance. Each
/// service's own authorization follows as its own item; this is the
/// floor under all of them, and it holds for a route added tomorrow.
///
/// "Write" is every method but GET, HEAD and OPTIONS — the methods the
/// SPA and every service here use for reads. A read spelled as a POST
/// would be refused too, and deliberately: none is reached from a
/// read-only session's browsing (the policy `my-scope` POST that was
/// the one exception is deleted, backlog 5a914364), and an
/// allowlist of "POSTs that are really reads" is a list of holes.
///
/// Read-only is `boss_core::roles::is_read_only_floor` of the session's
/// effective role — `audit-readonly` and design 2830b6b7's `visitor`,
/// the two roles a guest can carry — and a roleless session acts as a
/// `visitor`, as the role-header layer tells every service. A role that
/// joins that ONE list is refused here with no edit.
pub(crate) fn read_only_write_refusal(
    session: &Session,
    method: &Method,
    path: &str,
) -> Option<Response> {
    let role = session.effective_role();
    let safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if safe || !boss_core::roles::is_read_only_floor(role) {
        return None;
    }
    warn!(
        user = %session.username,
        role,
        method = %method,
        path,
        "refused a write from a read-only session at the edge"
    );
    Some(
        (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({
                "error": READ_ONLY_REFUSAL,
                "role": role,
                "method": method.as_str(),
                "path": path,
            })),
        )
            .into_response(),
    )
}

/// App-shaped proxy variant — for sub-apps the browser NAVIGATES to
/// (the /simulator SPA). A document navigation without a session gets
/// the login page with a return path instead of a bare
/// "authentication required" (572b100b: an expired session made the
/// simulator read as broken). Everything that is not a text/html GET
/// — the sub-app's own fetch/XHR traffic — keeps the plain 401 so
/// API callers see a status, not a login page.
pub async fn handle_app(
    State(state): State<Arc<AppState>>,
    req: Request,
    config: &'static ProxyConfig,
) -> Response {
    let Some(session) = valid_session(req.headers(), &state.session_key) else {
        if is_document_navigation(req.method(), req.headers()) {
            return login_redirect(req.uri());
        }
        return unauthorized();
    };
    // The simulator's control writes were refused to the read-only
    // floor by the service's own operator gate; the edge now refuses them first,
    // the same as every other upstream's (backlog 07e797b4).
    if let Some(refusal) = read_only_write_refusal(&session, req.method(), req.uri().path()) {
        return refusal;
    }
    forward_to_upstream(state, req, config).await
}

/// The sign-in page, as the SPA's router spells it and as web-kit's
/// `LOGIN_PATH` (libs/web-kit/src/session/deadSession.ts) spells it.
/// A Rust constant cannot be imported into the SPA, so the two are one
/// fact living twice (CLAUDE.md §9a), held equal by
/// `app_gate_tests::the_gateway_and_the_web_name_one_sign_in_page`.
pub(crate) const LOGIN_PATH: &str = "/login";

/// Send a signed-out browser to sign in, with the page it asked for —
/// path AND query — as `?next=`, so signing in returns it there. One
/// definition for every handler a browser navigates to: the simulator
/// proxy above and the root SPA (static_files.rs; backlog 7d70cad6,
/// where a deep link answered a bare 401 and the only way on was `/`).
/// Everything but unreserved bytes and `/` is percent-encoded, so the
/// page cannot add a parameter to /login or leave the query; LoginPage
/// then admits it only if it is an in-app path (`safeSitePath`).
pub(crate) fn login_redirect(uri: &axum::http::Uri) -> Response {
    let page = match uri.query() {
        Some(q) => format!("{}?{q}", uri.path()),
        None => uri.path().to_string(),
    };
    let next: String = page
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    let mut headers = HeaderMap::new();
    if let Ok(v) = header::HeaderValue::from_str(&format!("{LOGIN_PATH}?next={next}")) {
        headers.insert(header::LOCATION, v);
    }
    (StatusCode::SEE_OTHER, headers).into_response()
}

/// A browser typing/clicking a URL: GET with an Accept that asks for
/// HTML. Fetch/XHR sends application/json or */* without text/html
/// unless explicitly configured — good enough to route people to
/// login and machines to a status code.
pub(crate) fn is_document_navigation(method: &axum::http::Method, headers: &HeaderMap) -> bool {
    method == axum::http::Method::GET
        && headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .map(|a| a.contains("text/html"))
            .unwrap_or(false)
}

/// Public proxy variant — skips the session check. Used for endpoints
/// where the URL itself carries sufficient authentication (e.g. the
/// `/ics/{token}.ics` calendar feed, where `token` is a 256-bit random
/// string that only its owning tech has).
pub async fn handle_public(
    State(state): State<Arc<AppState>>,
    req: Request,
    config: &'static ProxyConfig,
) -> Response {
    forward_to_upstream(state, req, config).await
}

/// The proxy for a read the TENANT declared public ([`PUBLISHABLE`]
/// rows, and nothing else — public_reads.rs `mount_publishable`). A
/// stranger is forwarded as the one named principal policy can grant a
/// read to, `public:visitor` (design d9dd9123; backlog 9274e151): until
/// then it went downstream as nobody, and a service could answer it only
/// by answering anybody who reached its port.
///
/// A signed-in person is forwarded as themself and reads their own scope.
/// A basic guest is not one: `visitor` is the session a stranger gets by
/// pressing a button, so it reads here what it would have read without
/// it, rather than being refused what is open to anybody.
///
/// [`PUBLISHABLE`]: crate::public_reads::PUBLISHABLE
pub async fn handle_public_window(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    config: &'static ProxyConfig,
) -> Response {
    let stranger = valid_session(req.headers(), &state.session_key)
        .is_none_or(|s| s.effective_role() == boss_core::roles::VISITOR_ROLE);
    if stranger {
        crate::role_headers::stamp_public_visitor(req.headers_mut());
    }
    forward_to_upstream(state, req, config).await
}

async fn forward_to_upstream(
    state: Arc<AppState>,
    req: Request,
    config: &'static ProxyConfig,
) -> Response {
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_owned);
    let upstream = config.upstream_url();
    let upstream_url = match query.as_deref() {
        Some(q) => format!("{upstream}{path}?{q}"),
        None => format!("{upstream}{path}"),
    };
    // The estate token is decided against THIS upstream, which the
    // inbound stamp could not know (backlog 6162aff2).
    let mut req = req;
    crate::role_headers::restamp_for_upstream(
        req.headers_mut(),
        &state.machine_token,
        &machine_token::hosts(),
        &upstream_url,
    );

    match forward(req, &upstream_url, &state.proxy_client).await {
        Ok(resp) => resp,
        Err(()) => {
            warn!(service = config.name, url = %upstream_url, "upstream request failed");
            (
                StatusCode::BAD_GATEWAY,
                format!("{} upstream unavailable", config.name),
            )
                .into_response()
        }
    }
}

// --- shared plumbing ------------------------------------------------------

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// Request headers the gateway must NOT forward upstream: hop-by-hop
/// headers (HTTP spec) plus the sim-origin trust marker. That marker
/// flips the policy bypass (SimBypassPolicyClient) for trusted internal
/// traffic; the simulator reaches backends directly, never through this
/// public gateway, so any inbound `x-sim-origin` is a forgery attempt.
fn is_blocked_request_header(name_lower: &str) -> bool {
    HOP_BY_HOP.contains(&name_lower) || name_lower == boss_core::sim_origin::SIM_ORIGIN_HEADER
}

fn valid_session(headers: &HeaderMap, key: &[u8]) -> Option<Session> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    let raw = find_cookie(cookie_header, session::COOKIE_NAME)?;
    Session::decode(raw, key).ok()
}

fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, "authentication required").into_response()
}

async fn forward(
    req: Request,
    upstream_url: &str,
    client: &reqwest::Client,
) -> Result<Response, ()> {
    let (parts, body) = req.into_parts();

    let stream = body_to_stream(body);
    let reqwest_body = reqwest::Body::wrap_stream(stream);

    let mut builder = client
        .request(parts.method.clone(), upstream_url)
        .body(reqwest_body);
    for (name, value) in parts.headers.iter() {
        if is_blocked_request_header(&name.as_str().to_ascii_lowercase()) {
            continue;
        }
        builder = builder.header(name, value);
    }

    let resp = builder.send().await.map_err(|_| ())?;

    let status = resp.status();
    let mut out_headers = HeaderMap::new();
    for (name, value) in resp.headers().iter() {
        if HOP_BY_HOP.contains(&name.as_str().to_ascii_lowercase().as_str()) {
            continue;
        }
        if let (Ok(n), Ok(v)) = (
            HeaderName::from_bytes(name.as_ref()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            out_headers.append(n, v);
        }
    }

    let body_stream = resp
        .bytes_stream()
        .map(|item| item.map_err(|e| std::io::Error::other(e.to_string())));
    let body = Body::from_stream(body_stream);
    Ok((status, out_headers, body).into_response())
}

fn body_to_stream(
    body: Body,
) -> impl futures::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send + 'static {
    use http_body_util::BodyExt;
    let mut body = body;
    async_stream::stream! {
        loop {
            match body.frame().await {
                None => break,
                Some(Ok(frame)) => {
                    if let Ok(chunk) = frame.into_data() {
                        yield Ok::<_, std::io::Error>(chunk);
                    }
                }
                Some(Err(e)) => {
                    yield Err(std::io::Error::other(e.to_string()));
                    break;
                }
            }
        }
    }
}

// --- service mounts -------------------------------------------------------
//
// One static per proxy route. Each replaces ~140 lines of a
// per-service module with a single one-liner.

pub static COMMERCE: ProxyConfig = ProxyConfig::new("commerce");
/// Audit-log tail / stream / export endpoints. Hosted by the
/// dedicated boss-events-api service on port 7150 (2026-06 split
/// out of boss-people-api — see crates/core/boss-events/src/bin/
/// boss_events_api.rs). `ProxyConfig::new("events")` resolves
/// through boss_ports::prod("events") = 7150.
pub static EVENTS: ProxyConfig = ProxyConfig::new("events");
pub static CONTENT: ProxyConfig = ProxyConfig::new("content");
pub static ASSETS: ProxyConfig = ProxyConfig::new("assets");
pub static INVENTORY: ProxyConfig = ProxyConfig::new("inventory");
pub static JOBS: ProxyConfig = ProxyConfig::new("jobs");
pub static DISPATCHER: ProxyConfig = ProxyConfig::new("dispatcher");
pub static SEARCH: ProxyConfig = ProxyConfig::new("search");
pub static VIEWS: ProxyConfig = ProxyConfig::new("views");
pub static CATALOG: ProxyConfig = ProxyConfig::new("catalog");
pub static LEDGER: ProxyConfig = ProxyConfig::new("ledger");
pub static MESSAGES: ProxyConfig = ProxyConfig::new("messages");
pub static ML: ProxyConfig = ProxyConfig::new("ml");
pub static PEOPLE: ProxyConfig = ProxyConfig::new("people");
/// Accounts service (port 7550). Hosts /api/people/accounts/*,
/// /api/people/account-team*, /api/people/accounts/{id}/notes,
/// /api/people/account-account-team/batch, /api/people/{id}/next-actions,
/// /api/people/{id}/risk, /api/cases/*, /api/account-cases/*. Routes
/// all 7 path families to the dedicated accounts service.
pub static ACCOUNTS: ProxyConfig = ProxyConfig::new("accounts");
pub static SHIPPING: ProxyConfig = ProxyConfig::new("shipping");
pub static CLASSES: ProxyConfig = ProxyConfig::new("classes");
pub static LOCATIONS: ProxyConfig = ProxyConfig::new("locations");
pub static SUBJECT_KINDS: ProxyConfig = ProxyConfig::new("subject_kinds");
pub static CALENDAR: ProxyConfig = ProxyConfig::new("calendar");
pub static PRODUCTS: ProxyConfig = ProxyConfig::new("products");
pub static CAMPAIGNS: ProxyConfig = ProxyConfig::new("campaigns");
pub static CUSTOMERS: ProxyConfig = ProxyConfig::new("customers");
/// Simulator UX service — hosts the /simulator SPA bundle + the
/// /simulator/api/* control+status surface. Port 7010, declared in
/// boss_ports.
pub static SIMULATOR: ProxyConfig = ProxyConfig::new("simulator");

pub static POLICY: ProxyConfig = ProxyConfig::new("policy");

#[cfg(test)]
mod tests {
    use super::*;

    /// Proxy `name` → boss_ports lookup uses underscore→hyphen
    /// normalization. The `subject_kinds` proxy slug routes to the
    /// `subject-kinds` port-table entry.
    #[test]
    fn underscore_slug_normalizes_to_kebab() {
        let cfg = ProxyConfig::new("subject_kinds");
        assert_eq!(cfg.upstream_url(), "http://127.0.0.1:7830");
    }

    /// Vanilla case: name maps directly to the port table.
    #[test]
    fn name_resolves_via_boss_ports() {
        let cfg = ProxyConfig::new("policy");
        assert_eq!(cfg.upstream_url(), "http://127.0.0.1:7250");
    }

    /// Exhaustive: every static below resolves without panicking
    /// (boss_ports::url panics on unknown names — this regression-pins
    /// the proxy's name list against the boss_ports table).
    #[test]
    fn all_proxy_statics_resolve() {
        let _ = COMMERCE.upstream_url();
        let _ = EVENTS.upstream_url();
        let _ = CONTENT.upstream_url();
        let _ = ASSETS.upstream_url();
        let _ = INVENTORY.upstream_url();
        let _ = JOBS.upstream_url();
        let _ = CATALOG.upstream_url();
        let _ = LEDGER.upstream_url();
        let _ = MESSAGES.upstream_url();
        let _ = ML.upstream_url();
        let _ = PEOPLE.upstream_url();
        let _ = SHIPPING.upstream_url();
        let _ = CLASSES.upstream_url();
        let _ = LOCATIONS.upstream_url();
        let _ = SUBJECT_KINDS.upstream_url();
        let _ = CALENDAR.upstream_url();
        let _ = POLICY.upstream_url();
        let _ = SIMULATOR.upstream_url();
    }

    /// Security: the gateway never forwards a client-supplied
    /// `x-sim-origin` (forwarding it would let external ingress forge
    /// the sim policy bypass) nor hop-by-hop headers — but it does
    /// forward the trusted `x-boss-*` identity headers + ordinary ones.
    #[test]
    fn blocks_sim_origin_and_hop_by_hop_but_forwards_identity() {
        assert!(is_blocked_request_header("x-sim-origin"));
        assert!(is_blocked_request_header("connection"));
        assert!(is_blocked_request_header("transfer-encoding"));
        assert!(!is_blocked_request_header("x-boss-user"));
        assert!(!is_blocked_request_header("x-boss-role"));
        assert!(!is_blocked_request_header("cookie"));
        assert!(!is_blocked_request_header("content-type"));
    }

    /// The upstream the forward below reaches: a real listener on
    /// loopback that answers with the estate-token header it received,
    /// or `(none)`.
    async fn recording_upstream() -> String {
        let app = axum::Router::new().fallback(|headers: HeaderMap| async move {
            headers
                .get(machine_token::HEADER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("(none)")
                .to_string()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    /// One session-gated `GET /api/things/1` through the gateway as main()
    /// assembles it — the edge stamp in front, `handle` behind, the
    /// reverse-proxy client finished as main() finishes it — forwarded
    /// over a real socket to `upstream`. The inbound request carries a
    /// FORGED token, which the edge must not let through.
    async fn forward_through_handle(upstream: &str, token: Option<&str>) -> String {
        use tower::ServiceExt;
        const KEY: &[u8] = b"proxy-forward-test-key-0123456789";
        let config: &'static ProxyConfig = Box::leak(Box::new(ProxyConfig::new("things")));
        config.upstream.set(upstream.to_string()).unwrap();
        let state = Arc::new(AppState {
            session_key: KEY.to_vec(),
            proxy_client: boss_gateway::machine_client::finish(reqwest::Client::builder()).unwrap(),
            perf: Arc::new(crate::perf::PerfCollector::new()),
            machine_token: Arc::new(machine_token::Source::fixed(token.map(String::from))),
            machine: boss_gateway::machine_client::MachineClient::unstamped(
                reqwest::Client::builder(),
            )
            .unwrap(),
        });
        let app = axum::Router::new()
            .route(
                "/api/things/{*rest}",
                axum::routing::any(move |s, r| handle(s, r, config)),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                crate::role_headers::inject_role_headers,
            ))
            .with_state(state);
        let mut session = Session::new("real@example.com", 3600);
        session.employee_id = Some("emp-001".to_string());
        let req = axum::http::Request::builder()
            .uri("/api/things/1")
            .header(
                header::COOKIE,
                format!("{}={}", session::COOKIE_NAME, session.encode(KEY)),
            )
            .header(machine_token::HEADER, "forged-by-the-client")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "the forward did not arrive");
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 16)
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Backlog 3107bfb1 (review a2172ed3 of car 01872c8e): the forward
    /// stamp was pinned only against a test double that re-implements
    /// [`forward_to_upstream`] (role_headers.rs `gateway_forwarding_to`),
    /// so a forward that dropped or never set the header — `forward`'s
    /// header filter, the restamp's place in the order — would pass every
    /// test while each service's enforcing gate refused the gateway. This
    /// drives `handle` itself to a real upstream.
    #[tokio::test]
    async fn a_real_forward_carries_the_estate_token_to_its_upstream() {
        const TOKEN: &str = "estate-token-under-test-forward";
        let upstream = recording_upstream().await;
        assert_eq!(forward_through_handle(&upstream, Some(TOKEN)).await, TOKEN);
        // Control: a gateway holding no token forwards none — so the value
        // above is the gateway's stamp, and the client's forged header
        // reached the upstream on neither leg.
        assert_eq!(forward_through_handle(&upstream, None).await, "(none)");
    }
}

#[cfg(test)]
mod app_gate_tests {
    use super::*;

    fn headers_accepting(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT, header::HeaderValue::from_str(v).unwrap());
        h
    }

    /// The discrimination the whole fix rides on: people go to login,
    /// machines get a status code.
    #[test]
    fn browser_navigations_and_only_those_redirect() {
        let get = axum::http::Method::GET;
        let post = axum::http::Method::POST;
        // A browser address-bar / link navigation.
        assert!(is_document_navigation(
            &get,
            &headers_accepting("text/html,application/xhtml+xml,*/*;q=0.8")
        ));
        // fetch() default and JSON callers: status code, not a login page.
        assert!(!is_document_navigation(&get, &headers_accepting("*/*")));
        assert!(!is_document_navigation(
            &get,
            &headers_accepting("application/json")
        ));
        // Non-GET never redirects, whatever it accepts.
        assert!(!is_document_navigation(
            &post,
            &headers_accepting("text/html")
        ));
        // No Accept header at all: a machine.
        assert!(!is_document_navigation(&get, &HeaderMap::new()));
    }

    /// The page rides as `?next=`, query included, and cannot add a
    /// parameter to /login or end the query (backlog 7d70cad6).
    #[test]
    fn the_login_redirect_keeps_the_page_and_its_query() {
        let at = |uri: &str| {
            let resp = login_redirect(&uri.parse().unwrap());
            assert_eq!(resp.status(), StatusCode::SEE_OTHER);
            resp.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(at("/simulator/config"), "/login?next=/simulator/config");
        assert_eq!(
            at("/ux/jobs/abc?tab=steps&x=1"),
            "/login?next=/ux/jobs/abc%3Ftab%3Dsteps%26x%3D1"
        );
    }

    /// The gateway and the SPA send a dead session to ONE sign-in page
    /// with ONE parameter name: LoginPage reads `next` off `LOGIN_PATH`,
    /// and both senders must agree with it (§9a).
    #[test]
    fn the_gateway_and_the_web_name_one_sign_in_page() {
        const DEAD_SESSION_TS: &str = "libs/web-kit/src/session/deadSession.ts";
        let path = boss_testing::repo_root().join(DEAD_SESSION_TS);
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        let declared = format!("export const LOGIN_PATH = '{LOGIN_PATH}';");
        assert!(
            src.lines().any(|l| l.trim() == declared),
            "{DEAD_SESSION_TS} must declare `{declared}` — the gateway's \
             proxy::LOGIN_PATH has drifted from the web's"
        );
        assert!(
            src.contains("`${LOGIN_PATH}?next="),
            "{DEAD_SESSION_TS} no longer builds `${{LOGIN_PATH}}?next=` — the \
             gateway's login_redirect names the page with `?next=`"
        );
    }
}
