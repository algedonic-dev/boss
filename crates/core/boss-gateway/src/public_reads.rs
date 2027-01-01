//! The reads this instance answers WITHOUT a session — a per-instance
//! declaration, defaulting to none.
//!
//! WHY (design 11e60367 Q1, decided 2026-09-18; backlog b4afd7b9).
//! Four demo landing-page reads — `/api/workflows[/*]`,
//! `/api/jobs/summary`, `/api/jobs/live`, `/api/events/public-tail` —
//! were pinned to `proxy::handle_public` in the route table, a gateway
//! CONSTANT. Measured on prod 2026-09-17 (audit O3): all four answered
//! without a session, on the company's own instance, whose landing
//! page reads none of them; Cloudflare Access was the only thing in
//! front. The set belongs to the tenant, not the binary: the public
//! demo tenant declares the four its landing page needs in its
//! tenant.toml (`[gateway] public_reads`), the company's manifest says
//! nothing, and nothing is what it gets.
//!
//! THREE NOW, NOT FOUR (backlog 19f08bd6, 2026-09-26). `/api/jobs/summary`
//! left the table: the demo landing never read it (only
//! `/api/jobs/live`), and it is a packet read scoped to the caller —
//! a guest is refused 403 — so a sessionless door onto it opens onto a
//! refusal. Undeclarable, it meets the session gate through
//! `/api/jobs/{*rest}` like every other packet read.
//!
//! WHERE THE DECLARATION LIVES — the tenant contract, not
//! infra/cluster/instances.toml. instances.toml renders the FIVE
//! deployment parameters (namespace, tenant source, sim, hostname,
//! guest) into env on the boss container and is read by the shell at
//! converge; the gateway never sees the file. tenant.toml the gateway
//! ALREADY reads at boot, through `BOSS_TENANT_MANIFEST_TOML` (derived
//! from `BOSS_TENANT_DIR` by the launcher) and one parser,
//! `boss_core::tenant_manifest::TenantToml` — so the declaration rides
//! in the tenant directory the image or the `boss-tenant` ConfigMap
//! already delivers, with no new plumbing and no second reader. And
//! it IS tenant data: which reads a stranger may make is a fact about
//! what the tenant chose to show, the way `[modules]` is.
//!
//! WHAT A DECLARATION CANNOT DO. [`PUBLISHABLE`] is the closed table
//! of reads that CAN be public — the three known handlers, GET only.
//! A declared path outside it is refused at boot with the path named
//! ([`PublicReads::resolve`]): the manifest chooses among the doors
//! the gateway offers; it cannot open a new one, and it cannot make a
//! write public. Undeclared, each of the three is routed through the
//! session-gated proxy exactly like every other `/api` route and
//! answers 401 to a sessionless caller.
//!
//! WHO THE STRANGER IS DOWNSTREAM (design d9dd9123, decided 2026-11-28;
//! backlog 9274e151). A declaration opens the door; it does not answer.
//! The gateway signs a declared read by a caller with no session, or with
//! a basic guest's, as `public:visitor`, role `public-window`
//! (`proxy::handle_public_window`), and the service asks policy what that
//! role reads. Core grants it nothing: a tenant that declares
//! `/api/workflows` grants it Read on `workflow` in its policy_rules.toml,
//! and one that declares `/api/jobs/live` grants it Read on `job`, or the
//! path answers 403. A by-design row below carries no identity at all.
//!
//! AND THE READS THAT ARE PUBLIC ON EVERY INSTANCE, BY DESIGN
//! ([`PUBLIC_BY_DESIGN`], backlog 240e03f3, 2026-09-19). The hardening
//! inventory found two `handle_public` routes left in the route table
//! after the four moved here. Each was decided rather than left:
//! the calendar feed stays public, with its reason as a row here, so
//! the inventory reads ONE module to audit every sessionless door;
//! the observability health alias was not by design — the page that
//! reads it holds a session, as it does for every other
//! `/api/<service>/health` — and met the gate like them until its
//! service retired on 2026-09-23 and the route left with it (main.rs,
//! `the_retired_observability_routes_are_misses`).
//! A by-design row is never a PROXIED `/api` path: an `/api` read that a
//! stranger may make of a service is a tenant's choice, and belongs in
//! [`PUBLISHABLE`] behind a declaration.
//!
//! AND THE THREE THE GATEWAY ANSWERS ITSELF, with
//! [`Served::ByTheGatewayItself`]: `/health`, its own liveness, asked for
//! by readers that have no session to hold (backlog bf1f5ad2,
//! 2026-09-19), the tenant manifest, which the sign-in page is drawn
//! from (backlog 5adaf31f, 2026-11-30), and the apps that may ask for a
//! passkey, which Apple reads (backlog 3d42567d, 2026-12-30).
//!
//! WHAT THIS SAID AND WAS NOT SO (front door row B2, design 8b43be21
//! finding F6; backlog 5adaf31f). From 2026-09-19 this comment claimed
//! that nothing else in the binary answered a caller who had not signed
//! in. Three reads did, each a route in `main.rs` whose handler asked
//! for no session: the manifest, the latency table
//! (`/api/gateway/perf`) and the revenue categories. The last two take a
//! session now, and the manifest is a row. The claim had also never
//! counted what cannot ask for a session at all: the sign-in ceremonies,
//! the page that shows them, the files that page loads, and the site.
//!
//! THE TABLE IS THE SET, AND A WALK HOLDS IT. [`PUBLISHABLE`] (where
//! declared), [`PUBLIC_BY_DESIGN`], [`PAGES`] and `SESSIONLESS` together
//! name every answer this binary gives a caller with no session that is
//! not a 401, a 403 or a 404, on each of its listeners.
//! `every_sessionless_answer_is_a_row.rs` asks every route the built
//! router holds, with every method and no session, and compares both
//! ways: an answer with no row fails it, and so does a row nothing
//! answers. `mount` registers the first two; [`PAGES`] is what
//! static_files.rs asks; `SESSIONLESS` describes routes their own
//! modules mount. Not a row, because it is a refusal: a method a route
//! does not take (405), and what the outer layers refuse before any
//! route is found (cross_site.rs 403, dot_segments.rs 400).

use std::sync::Arc;

use axum::response::{IntoResponse, Response};
use boss_core::tenant_manifest::resolve_public_reads;

use crate::AppState;
use crate::api;
use crate::proxy::{self, ProxyConfig};

/// One read the gateway CAN answer without a session.
pub struct PublicRead {
    /// The path as a declaration spells it.
    pub path: &'static str,
    /// The matchers the route table registers for it: the bare path
    /// and, for a family, its sub-path wildcard.
    pub matchers: &'static [&'static str],
    /// The upstream that serves it.
    pub upstream: &'static ProxyConfig,
}

/// The closed table. `/api/workflows` is a family — the landing page
/// reads the list AND `/api/workflows/{kind}` for the step graph — so
/// one declaration covers both matchers.
pub static PUBLISHABLE: &[PublicRead] = &[
    PublicRead {
        path: "/api/workflows",
        matchers: &["/api/workflows", "/api/workflows/{*rest}"],
        upstream: &proxy::JOBS,
    },
    PublicRead {
        path: "/api/jobs/live",
        matchers: &["/api/jobs/live"],
        upstream: &proxy::JOBS,
    },
    PublicRead {
        path: "/api/events/public-tail",
        matchers: &["/api/events/public-tail"],
        upstream: &proxy::EVENTS,
    },
];

/// One read that is sessionless on EVERY instance, and why. No
/// declaration can close it, so the reason has to be one that holds
/// for every tenant — which is what `why` is for, and what the
/// hardening inventory reads.
pub struct PublicByDesign {
    /// The route-table matcher.
    pub matcher: &'static str,
    /// What answers it.
    pub served: Served,
    /// Why no session can be asked for here. Read by the pin below
    /// and by a person; the binary itself never reads it, so a plain
    /// build would warn (backlog 6764c8b3).
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the reason is data for the pin and the inventory, not the router"
        )
    )]
    pub why: &'static str,
}

/// What answers a by-design public read. A sessionless answer either
/// comes from a service — and then the row says which — or from this
/// process, and then the row carries what answers: there is no third
/// kind, and a route in `main.rs` answering by itself was the fourth
/// (backlog bf1f5ad2).
#[derive(Clone, Copy)]
pub enum Served {
    /// Proxied, without a session, to a service.
    Upstream(&'static ProxyConfig),
    /// Answered by the gateway process itself, by the function the row
    /// holds — no upstream, no state, and nothing of the request in it:
    /// it is handed none.
    ByTheGatewayItself(fn() -> Response),
}

/// The closed table of by-design public reads. GET only, like
/// [`PUBLISHABLE`]; never a proxied `/api` path (pinned below).
pub static PUBLIC_BY_DESIGN: &[PublicByDesign] = &[
    PublicByDesign {
        matcher: "/ics/{*rest}",
        served: Served::Upstream(&proxy::JOBS),
        why: "the calendar feed: a calendar client subscribes by URL and cannot hold a \
              session cookie, so the 256-bit token in the path IS the credential, minted \
              per owner and validated by boss-jobs-api on every read; an undeclared \
              instance answering 401 here would silently empty every subscribed calendar",
    },
    PublicByDesign {
        matcher: "/health",
        served: Served::ByTheGatewayItself(|| "ok".into_response()),
        why: "liveness: a probe with no session must still be able to learn that this \
              process is up, and the answer carries nothing — the constant beside this \
              row, from the gateway itself, with no upstream, no session and no tenant \
              data in it. Its readers hold no session and cannot: `boss doctor` asks the \
              loopback port before there is anyone to be (boss-cli doctor.rs), and the \
              Cloudflare tunnel credential rotation verifies a freshly minted connector \
              by asking for this path THROUGH the edge (credential_rotate_cloudflare_\
              tunnel.rs VERIFY_PATH), where a 401 would fail every rotation. Gating it \
              would buy nothing either: the cluster readiness probe already reads `/` \
              (boss.yaml), so what a session would protect here is the word ok",
    },
    PublicByDesign {
        matcher: "/api/tenant/manifest",
        served: Served::ByTheGatewayItself(api::tenant_manifest),
        why: "the tenant manifest: the sign-in page is drawn from it, and whoever is signing \
              in has no session yet. libs/web-kit fetches it on load, the static server \
              inlines the same value into the index.html every stranger is sent at / and \
              /login (so a session here would hide nothing), and `boss doctor` reads it on \
              loopback. It answers four fields of tenant.toml and no other: display_name, \
              tenant_id, modules (which surfaces are on) and labels (display strings). A \
              tenant that puts something private in [labels] publishes it",
    },
    PublicByDesign {
        // Spelled here, as every matcher is: tests in other crates read them.
        matcher: "/.well-known/apple-app-site-association",
        served: Served::ByTheGatewayItself(api::app_site_association),
        why: "which native apps may ask for a passkey of this name: Apple's servers read it, \
              for every device, and hold no session. It answers the app ids of tenant.toml's \
              [gateway] passkey_apps and nothing else, and 404 where none is declared, which \
              is the default. It lets an app ASK: the passkey itself is still checked by the \
              ceremonies, against the person's own key",
    },
];

/// One page of the SPA served whole to a caller with no session: what
/// static_files.rs asks before it asks for one.
pub struct Page {
    /// The path, exactly. No prefix opens a family of them.
    pub path: &'static str,
    /// Why a stranger gets it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "read by the walk and by a person")
    )]
    pub why: &'static str,
}

/// The closed table of those pages. Anything added here is readable by
/// the entire internet; the bar is "a signed-out visitor cannot proceed
/// without it", not "it's convenient". `/auth`, and everything that began
/// with it, stood here for an SSH-CA endpoint this tree does not serve
/// and answered strangers the SPA shell for no reader (backlog 5adaf31f):
/// design 8b43be21 removes such a read rather than guard it.
pub static PAGES: &[Page] = &[
    Page {
        path: "/",
        why: "the landing page: where a signed-out visitor arrives",
    },
    Page {
        path: "/login",
        why: "the page that hands out a session cannot ask for one",
    },
    Page {
        path: "/login/",
        why: "the same page, as a browser with a trailing slash spells it",
    },
];

/// Is `path` one of [`PAGES`]?
pub fn is_public_page(path: &str) -> bool {
    PAGES.iter().any(|p| p.path == path)
}

/// Which listener or host a [`Sessionless`] row is about. Only the first
/// is the instance's front door.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Door {
    /// The gateway's public listener, on the instance's own name.
    Instance,
    /// The tenant site: the same listener on the site's host (site.rs),
    /// and the site pod (site_mode.rs). Anonymous by construction.
    Site,
    /// The site pod's intake (site_intake.rs), on its own listener.
    Intake,
    /// The loopback credential verifier (session_verifier.rs).
    Verifier,
}

/// How far a stranger gets.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reaches {
    /// The handler does its work for a caller with no session.
    TheHandler,
    /// The body's shape is judged before the caller is, so a stranger
    /// reads 400, 413, 415 or 422 and never more: a body of the right
    /// shape is answered 401 or 403.
    OnlyTheShape,
    /// A browser is sent to the sign-in page, with the page it asked for.
    SignIn,
}

/// One answer to a caller with no session that this module does not
/// mount: the route is its own module's, and the reason is here.
#[cfg(test)]
pub struct Sessionless {
    pub door: Door,
    pub method: &'static str,
    /// The matcher as the router registers it. `{*rest}.{ext}` is the
    /// same wildcard asked for a path whose last segment has a dot.
    pub path: &'static str,
    pub reaches: Reaches,
    pub why: &'static str,
}

/// A row, positionally: the table below is read down its columns.
#[cfg(test)]
const fn row(
    door: Door,
    method: &'static str,
    path: &'static str,
    reaches: Reaches,
    why: &'static str,
) -> Sessionless {
    Sessionless {
        door,
        method,
        path,
        reaches,
        why,
    }
}

/// The closed table of every other sessionless answer. Read by the walk
/// and by a person, never by the router, so it is compiled for tests
/// only: it can open nothing.
#[cfg(test)]
#[rustfmt::skip]
pub static SESSIONLESS: &[Sessionless] = {
    use Door::*;
    use Reaches::*;
    &[
        // The page a stranger is sent, and what it is made of.
        row(Instance, "GET", "/{*rest}.{ext}", TheHandler, "the SPA's own scripts, styles and fonts, which the sign-in page cannot load without: the bytes the build wrote, with nothing of this instance added. The page, which carries the instance, is the row below; what a deployment delivers beside them, under instance-config/, takes a session and has no row"),
        row(Instance, "GET", "/dashboard/{*rest}.{ext}", TheHandler, "the same files under the /dashboard spelling"),
        row(Instance, "GET", "/index.html", TheHandler, "the page / and /login answer, by its file name: the build's bytes with the tenant manifest inlined, exactly the value the /api/tenant/manifest row publishes (display_name, tenant_id, modules, labels), so a session here would hide nothing"),
        row(Instance, "GET", "/dashboard/index.html", TheHandler, "the same page under the /dashboard spelling, with the same value of the /api/tenant/manifest row (display_name, tenant_id, modules, labels)"),
        row(Instance, "GET", "/{*rest}", SignIn, "a browser opening a page signed out goes to /login with the page to return to; anything else gets 401"),
        row(Instance, "GET", "/dashboard", SignIn, "a page, opened signed out"),
        row(Instance, "GET", "/dashboard/", SignIn, "a page, opened signed out"),
        row(Instance, "GET", "/dashboard/{*rest}", SignIn, "a page, opened signed out"),
        row(Instance, "GET", "/simulator", SignIn, "the simulator's page, opened signed out"),
        row(Instance, "GET", "/simulator/", SignIn, "the simulator's page, opened signed out"),
        row(Instance, "GET", "/simulator/{*rest}", SignIn, "the simulator's page, opened signed out"),
        row(Instance, "GET", "/simulator/{*rest}.{ext}", SignIn, "its files are the simulator's own, behind the session its page asks for"),
        row(Instance, "GET", "/break-glass", TheHandler, "the emergency sign-in page: one constant document with its own script, for the day nothing else can sign anyone in"),
        // Signing in and out.
        row(Instance, "POST", "/api/auth/login", TheHandler, "the password door: it mints the session"),
        row(Instance, "POST", "/api/auth/logout", TheHandler, "clears the caller's own cookie; it reads nothing"),
        row(Instance, "GET", "/api/auth/guest", TheHandler, "whether this instance hands out a guest session, which the sign-in page asks before it offers one"),
        row(Instance, "POST", "/api/auth/guest", TheHandler, "mints the read-only guest session where BOSS_GUEST_ACCESS offers one; 404 elsewhere"),
        row(Instance, "POST", "/api/auth/forgot", TheHandler, "asks for a reset by mail: the same 204 whether or not the address is known"),
        row(Instance, "POST", "/api/auth/reset", TheHandler, "spends a mailed reset token: the token is the credential"),
        row(Instance, "POST", "/api/auth/onboard", OnlyTheShape, "an admin's act; its JSON is read before its session"),
        row(Instance, "POST", "/api/auth/issue-reset", OnlyTheShape, "an admin's act; its JSON is read before its session"),
        row(Instance, "GET", "/api/auth/oidc/available", TheHandler, "whether the identity provider is configured, which the sign-in page asks"),
        row(Instance, "GET", "/api/auth/oidc/login", TheHandler, "starts the sign-in at the identity provider"),
        row(Instance, "GET", "/api/auth/oidc/callback", TheHandler, "ends it: the code and the state cookie are the credential"),
        row(Instance, "GET", "/api/auth/native/begin", TheHandler, "starts a native client's sign-in from its declared redirect"),
        row(Instance, "POST", "/api/auth/native/redeem", TheHandler, "ends it: the one-use code and its verifier are the credential"),
        // The passkey ceremonies: a session's acts, every one.
        row(Instance, "POST", "/api/auth/passkey/register/begin", OnlyTheShape, "the signed-in person's act; its content type is read before the session"),
        row(Instance, "POST", "/api/auth/passkey/register/finish", OnlyTheShape, "the signed-in person's act; its JSON is read before the session"),
        row(Instance, "POST", "/api/auth/passkey/assert/begin", OnlyTheShape, "the signed-in person's act; its JSON is read before the session"),
        row(Instance, "POST", "/api/auth/passkey/assert/finish", OnlyTheShape, "the signed-in person's act; its JSON is read before the session"),
        row(Instance, "POST", boss_gateway::elevation::FINISH_PATH, OnlyTheShape, "the signed-in owner's act; its JSON is read before the session"),
        row(Instance, "POST", boss_gateway::promotion::REQUEST_PATH, OnlyTheShape, "the signed-in owner's act; its JSON is read before the session"),
        row(Instance, "POST", boss_gateway::promotion::BEGIN_PATH, OnlyTheShape, "the signed-in owner's act; its JSON is read before the session"),
        row(Instance, "POST", boss_gateway::promotion::FINISH_PATH, TheHandler, "the signed-in owner's act, but its one-use ceremony id is taken before the session is asked for: an unknown id is answered so, and a known one is spent"),
        // The emergency door: the hardware key is the credential.
        row(Instance, "POST", "/api/auth/break-glass/assert/begin", TheHandler, "starts the emergency sign-in: a challenge for the committed keys, or that there is none"),
        row(Instance, "POST", "/api/auth/break-glass/assert/finish", TheHandler, "ends it: the key's signature over that challenge is the credential"),
        row(Instance, "POST", "/api/auth/break-glass/enroll/begin", OnlyTheShape, "an authoriser's or the emergency session's act; its JSON and the key store are read before the session"),
        row(Instance, "POST", "/api/auth/break-glass/enroll/finish", OnlyTheShape, "an authoriser's or the emergency session's act; its JSON is read before the session"),
        // The site, on its own name: anonymous by construction.
        row(Site, "GET", "/", TheHandler, "the index of the tenant's public site directory, as any of its directories answers its own"),
        row(Site, "GET", "/{*rest}.{ext}", TheHandler, "a file of that directory"),
        row(Site, "GET", "/index.html", TheHandler, "the same index, by its file name: the directory's bytes, with nothing inlined"),
        row(Site, "GET", crate::sponsors::PATH, TheHandler, "the sponsor roll: only what sponsors consented to publish"),
        row(Site, "POST", crate::inquiries::PATH, TheHandler, "the site's one write: a visitor's inquiry"),
        // The site pod's way in. Who may connect is the network policy's.
        row(Intake, "POST", crate::site_intake::INQUIRIES, TheHandler, "a visitor's inquiry, judged again and signed by the gateway"),
        row(Intake, "POST", crate::site_intake::VIEWS, TheHandler, "one batch of page views, judged and signed by the gateway"),
        row(Intake, "GET", crate::site_intake::ROLL, TheHandler, "the finished sponsor roll"),
        // Loopback only: the credential in the body is what is judged.
        row(Verifier, "POST", boss_gateway::session_verifier::VERIFY_PATH, OnlyTheShape, "a credential is verified here for a service in the pod; one that does not verify is 401"),
    ]
};

/// The resolved declaration: which of [`PUBLISHABLE`] this instance
/// answers without a session. Built once at boot; the route table
/// asks it per entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicReads {
    declared: Vec<&'static str>,
}

impl PublicReads {
    /// No sessionless read at all — the default, and what a manifest
    /// with no `[gateway] public_reads` line resolves to. Only tests
    /// build one this way; boot resolves the manifest (backlog 6764c8b3).
    #[cfg(test)]
    pub fn none() -> Self {
        Self {
            declared: Vec::new(),
        }
    }

    /// Resolve a manifest's `public_reads` against the table. Every
    /// declared path must be one of [`PUBLISHABLE`]'s; the first that
    /// is not is the error, named, with the paths that would have
    /// been accepted — a boot refusal has to say what to fix. A
    /// duplicate declaration is not an error; it declares the same
    /// door twice.
    pub fn resolve(declared: &[String]) -> Result<Self, String> {
        Ok(Self {
            declared: resolve_public_reads(declared)?,
        })
    }

    /// Is this [`PUBLISHABLE`] entry declared public here?
    pub fn is_public(&self, read: &PublicRead) -> bool {
        self.declared.contains(&read.path)
    }

    /// The declared paths, in table order — for the boot log line.
    pub fn paths(&self) -> Vec<&'static str> {
        PUBLISHABLE
            .iter()
            .filter(|p| self.is_public(p))
            .map(|p| p.path)
            .collect()
    }
}

/// Register every sessionless read in the route table. The by-design
/// rows first, GET only, on every instance — proxied to the row's
/// upstream, or answered here by the row's own function. Then the three, each by
/// what this instance declared: declared → GET through the sessionless
/// proxy, every other method through the gated one (the same
/// MethodRouter, or a POST to `/api/workflows` would answer 405 — the
/// strict matcher shadows `/api/jobs/{*rest}`); undeclared → every
/// method gated, exactly like the routes around it. Both branches
/// register the same matchers, so the route table's SHAPE does not
/// depend on the declaration — only which proxy answers a GET.
pub fn mount(app: axum::Router<Arc<AppState>>, reads: &PublicReads) -> axum::Router<Arc<AppState>> {
    let app = PUBLIC_BY_DESIGN
        .iter()
        .fold(app, |app, read| match read.served {
            Served::Upstream(upstream) => app.route(
                read.matcher,
                axum::routing::get(move |s, r| proxy::handle_public(s, r, upstream)),
            ),
            Served::ByTheGatewayItself(answer) => app.route(
                read.matcher,
                axum::routing::get(move || async move { answer() }),
            ),
        });
    PUBLISHABLE.iter().fold(app, |app, read| {
        mount_publishable(app, read, reads.is_public(read))
    })
}

/// One [`PUBLISHABLE`] row, by whether this instance declared it.
fn mount_publishable(
    app: axum::Router<Arc<AppState>>,
    read: &PublicRead,
    public: bool,
) -> axum::Router<Arc<AppState>> {
    let upstream = read.upstream;
    read.matchers.iter().fold(app, |app, matcher| {
        if public {
            app.route(
                matcher,
                axum::routing::get(move |s, r| proxy::handle_public_window(s, r, upstream))
                    .post(move |s, r| proxy::handle(s, r, upstream))
                    .put(move |s, r| proxy::handle(s, r, upstream))
                    .delete(move |s, r| proxy::handle(s, r, upstream)),
            )
        } else {
            app.route(
                matcher,
                axum::routing::any(move |s, r| proxy::handle(s, r, upstream)),
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::tenant_manifest::DECLARABLE_PUBLIC_READS;

    fn strings(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_manifest_roster_matches_the_gateway_route_table() {
        let gateway_paths: Vec<_> = PUBLISHABLE.iter().map(|read| read.path).collect();
        assert_eq!(gateway_paths, DECLARABLE_PUBLIC_READS);
    }

    #[test]
    fn trimmed_duplicate_paths_resolve_in_first_occurrence_order() {
        let reads = PublicReads::resolve(&strings(&[
            " /api/events/public-tail ",
            "/api/jobs/live",
            "/api/events/public-tail",
        ]))
        .unwrap();
        assert_eq!(
            reads.declared,
            vec!["/api/events/public-tail", "/api/jobs/live"]
        );
    }

    /// The default when the key is absent: NONE. A company's instance
    /// whose manifest never mentions public reads answers every /api
    /// read with 401 to a sessionless caller.
    #[test]
    fn an_empty_declaration_is_no_public_route() {
        let r = PublicReads::resolve(&[]).unwrap();
        assert_eq!(r, PublicReads::none());
        assert!(r.paths().is_empty());
        for p in PUBLISHABLE {
            assert!(!r.is_public(p), "{} must not be public by default", p.path);
        }
    }

    /// The demo tenant's three — exactly those, no more.
    #[test]
    fn the_demo_tenants_three_resolve_to_exactly_those() {
        let r = PublicReads::resolve(&strings(&[
            "/api/workflows",
            "/api/jobs/live",
            "/api/events/public-tail",
        ]))
        .unwrap();
        assert_eq!(
            r.paths(),
            vec![
                "/api/workflows",
                "/api/jobs/live",
                "/api/events/public-tail"
            ]
        );
        for p in PUBLISHABLE {
            assert!(r.is_public(p), "{} was declared", p.path);
        }
    }

    /// THE PACKET SUMMARY IS NOT A DOOR A DECLARATION CAN OPEN (backlog
    /// 19f08bd6, 2026-09-26). It was one of the four, on the reasoning
    /// that the demo landing renders from it — but the landing reads
    /// only `/api/jobs/live`, and the summary now counts the packets
    /// the CALLER may read, refusing a guest 403. A sessionless door
    /// onto a read that refuses everyone without a session is a dead
    /// door, and one that would count every packet for a stranger was
    /// the defect. The public open counts are `/api/jobs/live`.
    #[test]
    fn the_jobs_summary_is_not_declarable() {
        assert!(
            PUBLISHABLE.iter().all(
                |p| p.path != "/api/jobs/summary" && !p.matchers.contains(&"/api/jobs/summary")
            ),
            "/api/jobs/summary is a scoped packet read; it cannot be public"
        );
        let err = PublicReads::resolve(&strings(&["/api/jobs/summary"]))
            .expect_err("declaring the summary public must refuse at boot");
        assert!(err.contains("/api/jobs/summary"), "{err}");
    }

    /// A subset is a subset: declaring one leaves the other two
    /// gated.
    #[test]
    fn a_partial_declaration_leaves_the_rest_gated() {
        let r = PublicReads::resolve(&strings(&["/api/jobs/live"])).unwrap();
        assert_eq!(r.paths(), vec!["/api/jobs/live"]);
        let workflows = PUBLISHABLE
            .iter()
            .find(|p| p.path == "/api/workflows")
            .unwrap();
        assert!(!r.is_public(workflows));
    }

    /// A declaration cannot open a door the table does not offer — a
    /// write, a sub-path spelled on its own, a read that carries
    /// per-actor cost. The refusal names the offending path and the
    /// paths that would have been accepted, because it is what an
    /// operator reads in the boot log.
    #[test]
    fn a_path_outside_the_table_is_refused_by_name() {
        for bad in [
            "/api/jobs",
            "/api/agent-runs",
            "/api/workflows/some-kind",
            "/api/snapshot",
            "/api/auth/login",
        ] {
            let err = PublicReads::resolve(&strings(&["/api/jobs/live", bad]))
                .expect_err("an unknown path must refuse");
            assert!(err.contains(bad), "the refusal must name `{bad}`: {err}");
            assert!(
                err.contains("/api/events/public-tail"),
                "the refusal must list what is declarable: {err}"
            );
        }
    }

    /// A BY-DESIGN ROW SAYS WHY, AND IS NEVER A PROXIED /api PATH. The
    /// reason is what the hardening inventory reads; an `/api` read of a
    /// service a stranger may make is a tenant's choice and belongs in
    /// [`PUBLISHABLE`] behind a declaration, not here where no
    /// declaration can close it. The gateway's own answer is not a
    /// service's, and there is one such path: the manifest the sign-in
    /// page is drawn from. And the two tables cannot overlap: a matcher
    /// registered twice panics axum at boot, which is the wrong place to
    /// learn it.
    #[test]
    fn a_by_design_row_carries_its_reason_and_is_never_a_proxied_api_path() {
        assert!(
            !PUBLIC_BY_DESIGN.is_empty(),
            "the by-design table is empty — if the calendar feed moved, the rule moved with it"
        );
        for row in PUBLIC_BY_DESIGN {
            assert!(
                row.why.len() > 40,
                "{} is public by design without a reason an inventory can read",
                row.matcher
            );
            assert!(
                !(row.matcher.starts_with("/api/") || row.matcher == "/api")
                    || (row.matcher == "/api/tenant/manifest"
                        && matches!(row.served, Served::ByTheGatewayItself(_))),
                "{} is an /api read public on every instance — that is a tenant's \
                 declaration (PUBLISHABLE), not a design",
                row.matcher
            );
            for p in PUBLISHABLE {
                assert!(
                    !p.matchers.contains(&row.matcher),
                    "{} is in both tables — one matcher, one row",
                    row.matcher
                );
            }
        }
    }

    /// THE GATEWAY'S OWN LIVENESS ANSWER IS A ROW LIKE ANY OTHER
    /// (backlog bf1f5ad2, 2026-09-19). `/health` was the one
    /// sessionless answer this module did not hold: a route in
    /// `main.rs` answering a constant, decided by nobody and findable
    /// only by reading the route table. The set of sessionless answers
    /// is this table or it is nothing — so the liveness answer is a
    /// row, and one the gateway serves ITSELF, which is the whole
    /// reason no session can be asked for it.
    #[tokio::test]
    async fn the_gateways_own_liveness_answer_is_a_row_served_by_the_gateway_itself() {
        let row = PUBLIC_BY_DESIGN
            .iter()
            .find(|r| r.matcher == "/health")
            .expect(
                "the gateway answers /health without a session (boss doctor and the tunnel \
                 rotation's verify both read it unidentified) — it belongs in this table with \
                 its reason, or it must stop answering",
            );
        match row.served {
            Served::ByTheGatewayItself(answer) => assert_eq!(
                axum::body::to_bytes(answer().into_body(), 64)
                    .await
                    .expect("the answer has a body"),
                "ok",
                "the row serves the liveness constant, so the table holds the ANSWER too"
            ),
            Served::Upstream(_) => panic!(
                "/health is answered by the gateway process itself; a row that proxied it \
                 would be asserting something about a service, not about this process"
            ),
        }
    }

    /// Declaring the same read twice is one door, not an error and
    /// not two routes (axum panics on a duplicate matcher).
    #[test]
    fn a_duplicate_declaration_is_one_door() {
        let r = PublicReads::resolve(&strings(&["/api/jobs/live", "/api/jobs/live"])).unwrap();
        assert_eq!(r.paths(), vec!["/api/jobs/live"]);
    }

    // --- Who the stranger is, downstream (design d9dd9123; backlog
    // 9274e151). Driven through the edge strip, the row as `mount`
    // registers it and the forward, to a real upstream that answers with
    // the identity headers it received. ---

    const KEY: &[u8] = b"public-window-test-key-0123456789";
    const TOKEN: &str = "estate-token-under-test-window";

    async fn seen_upstream() -> String {
        let app = axum::Router::new().fallback(|headers: axum::http::HeaderMap| async move {
            let seen: std::collections::BTreeMap<String, String> = headers
                .iter()
                .filter(|(n, _)| n.as_str().starts_with("x-boss-"))
                .map(|(n, v)| (n.to_string(), v.to_str().unwrap_or("?").to_string()))
                .collect();
            axum::Json(seen)
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    /// A row of the table's own shape onto `upstream`, and beside it the
    /// by-design proxy, which stamps nobody.
    fn gateway_onto(upstream: &str, declared: bool) -> axum::Router {
        let config: &'static ProxyConfig = Box::leak(Box::new(ProxyConfig::new("window")));
        config.upstream.set(upstream.to_string()).unwrap();
        let read = PublicRead {
            path: "/api/window",
            matchers: &["/api/window", "/api/window/{*rest}"],
            upstream: config,
        };
        let state = Arc::new(AppState {
            session_key: KEY.to_vec(),
            proxy_client: boss_gateway::machine_client::finish(reqwest::Client::builder()).unwrap(),
            perf: Arc::new(crate::perf::PerfCollector::new()),
            machine_token: Arc::new(boss_core::machine_token::Source::fixed(Some(TOKEN.into()))),
            machine: boss_gateway::machine_client::MachineClient::unstamped(
                reqwest::Client::builder(),
            )
            .unwrap(),
        });
        mount_publishable(axum::Router::new(), &read, declared)
            .route(
                "/by-design",
                axum::routing::get(move |s, r| proxy::handle_public(s, r, config)),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                crate::role_headers::inject_role_headers,
            ))
            .with_state(state)
    }

    fn cookie(role: Option<&str>, employee: Option<&str>) -> String {
        let mut s = boss_gateway::session::Session::new("real@example.com", 3600);
        s.role = role.map(str::to_string);
        s.employee_id = employee.map(str::to_string);
        format!("{}={}", boss_gateway::session::COOKIE_NAME, s.encode(KEY))
    }

    /// The request always forges every identity header there is.
    async fn ask(
        app: axum::Router,
        path: &str,
        cookie: Option<String>,
    ) -> (u16, std::collections::BTreeMap<String, String>) {
        use tower::ServiceExt;
        let mut req = axum::http::Request::builder()
            .uri(path)
            .header("x-boss-user", r#"{"id":"emp-x","role":"platform-admin"}"#)
            .header("x-boss-role", "platform-admin")
            .header("x-boss-access-tier", "operator")
            .header("x-boss-employee-id", "emp-x")
            .header("x-boss-presence", "forged")
            .header(boss_core::machine_token::HEADER, "forged");
        if let Some(c) = cookie {
            req = req.header("cookie", c);
        }
        let resp = app
            .oneshot(req.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    fn the_stranger() -> std::collections::BTreeMap<String, String> {
        let user = serde_json::json!({
            "id": "public:visitor",
            "role": "public-window",
            "access_tier": "user",
            "territory_account_ids": [],
            "direct_report_ids": [],
            "department": null,
        });
        [
            ("x-boss-user", user.to_string()),
            ("x-boss-role", "public-window".to_string()),
            ("x-boss-access-tier", "user".to_string()),
            (boss_core::machine_token::HEADER, TOKEN.to_string()),
        ]
        .map(|(n, v)| (n.to_string(), v))
        .into()
    }

    #[tokio::test]
    async fn a_stranger_on_a_declared_read_is_the_public_visitor_whatever_it_forged() {
        let up = seen_upstream().await;
        for path in ["/api/window", "/api/window/one"] {
            let (status, seen) = ask(gateway_onto(&up, true), path, None).await;
            assert_eq!(status, 200, "{path}");
            assert_eq!(seen, the_stranger(), "{path}");
        }
        // A cookie that does not verify is no session.
        let (_, seen) = ask(
            gateway_onto(&up, true),
            "/api/window",
            Some(format!("{}=forged", boss_gateway::session::COOKIE_NAME)),
        )
        .await;
        assert_eq!(seen, the_stranger());
    }

    /// A basic guest is a stranger who pressed a button: it reads the
    /// window as the stranger does, or signing in as nobody would close
    /// what is open to anybody.
    #[tokio::test]
    async fn a_basic_guest_on_a_declared_read_is_the_public_visitor() {
        let up = seen_upstream().await;
        for role in [Some(boss_core::roles::VISITOR_ROLE), None, Some(" ")] {
            let (_, seen) = ask(
                gateway_onto(&up, true),
                "/api/window",
                Some(cookie(role, Some("emp-7"))),
            )
            .await;
            assert_eq!(seen, the_stranger(), "{role:?}");
        }
    }

    /// A signed-in person is themself there, and sees their own scope.
    #[tokio::test]
    async fn a_session_on_a_declared_read_is_itself() {
        let up = seen_upstream().await;
        for role in ["team-lead", boss_core::roles::AUDIT_READONLY_ROLE] {
            let (_, seen) = ask(
                gateway_onto(&up, true),
                "/api/window",
                Some(cookie(Some(role), Some("emp-7"))),
            )
            .await;
            assert_eq!(seen["x-boss-role"], role);
            assert!(seen["x-boss-user"].contains("\"id\":\"emp-7\""), "{seen:?}");
        }
    }

    /// The principal exists on a declared read and nowhere else: an
    /// undeclared row refuses the stranger before anything is forwarded,
    /// a visitor's session there is the visitor, and the by-design proxy
    /// forwards no identity at all.
    #[tokio::test]
    async fn no_other_path_ever_carries_the_public_visitor() {
        let up = seen_upstream().await;
        let (status, seen) = ask(gateway_onto(&up, false), "/api/window", None).await;
        assert_eq!((status, seen.len()), (401, 0), "{seen:?}");
        let visitor = cookie(Some(boss_core::roles::VISITOR_ROLE), None);
        let (_, seen) = ask(gateway_onto(&up, false), "/api/window", Some(visitor)).await;
        assert_eq!(seen["x-boss-role"], boss_core::roles::VISITOR_ROLE);
        let (status, seen) = ask(gateway_onto(&up, true), "/by-design", None).await;
        assert_eq!(status, 200);
        assert_eq!(
            seen.keys().collect::<Vec<_>>(),
            [boss_core::machine_token::HEADER],
            "{seen:?}"
        );
    }
}
