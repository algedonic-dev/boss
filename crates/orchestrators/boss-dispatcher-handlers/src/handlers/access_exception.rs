//! OPENING ONE EXACT ADDRESS TO PEOPLE WHO ARE NOT SIGNED IN (design
//! a85730d5 Q1, David 2026-12-30; backlog 4b42e9ec): which address may
//! be opened, the plan David signs with a passkey, and what an outside
//! check must read afterwards.
//!
//! NOTHING HERE READS OR WRITES ANYTHING. The rules stand by themselves,
//! so a review can judge them apart from the code that acts on them,
//! [`super::access_exception_act`].
//!
//! THE PLAN IS ITS BYTES. The signed-plan rules this will ride (design
//! 17835005) render the plan again before the write and refuse one that
//! differs, so everything the decision rests on is IN the text: the live
//! application in front, each write in full, and what the gateway serves
//! at the address, by digest. A fact left out of the text is a fact that
//! can change under the signature.
//!
//! WHAT LIES BENEATH. Cloudflare's page on application paths says a path
//! with no rule of its own "will inherit any rules set for" its parent
//! path (read 2026-12-30), so opening `/a` may open `/a/b` at the edge
//! too. The gateway must therefore refuse beneath the address by itself,
//! before the plan is offered and again in the outside check.

use serde_json::json;

use super::credential_issuer::{AccessApp, AccessAppSpec, AccessPolicySpec, is_bypass};
use super::dns_observe::{AccessDeclaration, DeclaredApp, DeclaredPolicy, Posture};

/// The first path segments no exception may sit under, whatever it names
/// below them.
pub const NEVER_OPENED: [&str; 4] = ["api", "auth", "login", "break-glass"];

/// The last segment of the two paths the outside check makes up: nobody
/// serves it, so an answer there is the edge's or the gateway's refusal.
pub const CHECK_SEGMENT: &str = "boss-access-check";

/// Which way the signed act goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Open,
    Close,
}

/// A plan: the text David signs, and the writes that text names, as
/// values. They are made together so that what is sent is what was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub text: String,
    pub writes: Writes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Writes {
    Open {
        app: AccessAppSpec,
        policy: AccessPolicySpec,
        /// The page everyone will read, for the outside check.
        body_sha256: String,
    },
    Close {
        app_id: String,
    },
}

/// One host and one path on it, both exact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    host: String,
    path: String,
}

impl Address {
    /// Read `domain`, an Access application's `<host>/<path>`, or say why
    /// it is not one exact address. The characters are a closed list, so
    /// a wildcard, an escape, a query, a port or a backslash is refused
    /// without being named: each is a second spelling of some address.
    pub fn parse(domain: &str) -> Result<Self, String> {
        let refuse = |why: &str| Err(format!("{domain:?} cannot be opened: {why}"));
        let Some((host, path)) = domain.split_once('/') else {
            return refuse("it is a whole site, which David opens in the Cloudflare dashboard");
        };
        let host_ok = host.split('.').count() > 1
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            });
        if !host_ok {
            return refuse("its host is not a plain lowercase hostname");
        }
        if path.is_empty() || path.ends_with('/') {
            return refuse("it names the root or a folder, not one address");
        }
        let segments: Vec<&str> = path.split('/').collect();
        let plain = |s: &str| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-._~".contains(c))
        };
        if !segments.iter().all(|s| plain(s)) {
            return refuse(
                "its path holds something other than letters, digits, '-', '.', '_' and '~' \
                 between single slashes",
            );
        }
        // Beneath and beside such an address the outside check would ask
        // the address itself, or a page somebody serves.
        if segments.contains(&CHECK_SEGMENT) {
            return refuse("its path holds the segment the outside check makes up");
        }
        if NEVER_OPENED
            .iter()
            .any(|n| segments[0].eq_ignore_ascii_case(n))
        {
            return refuse("nothing under /api, /auth, /login or /break-glass is ever opened");
        }
        Ok(Self {
            host: host.to_string(),
            path: format!("/{path}"),
        })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// The spelling an Access application carries as its `domain`.
    pub fn domain(&self) -> String {
        format!("{}{}", self.host, self.path)
    }

    /// A path directly beneath the address.
    pub fn beneath(&self) -> String {
        format!("{}/{CHECK_SEGMENT}", self.path)
    }

    /// A path beside the address, under the same parent.
    pub fn sibling(&self) -> String {
        let parent = self.path.rsplit_once('/').map_or("", |(parent, _)| parent);
        format!("{parent}/{CHECK_SEGMENT}")
    }
}

/// What the gateway answers at one path to a caller with no session,
/// asked behind the edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Served {
    pub status: u16,
    /// The SHA-256 of the body, in lowercase hex.
    pub body_sha256: String,
}

/// What the gateway answers at the address and beneath it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gateway {
    pub at: Served,
    pub beneath: Served,
}

/// A status that hands a caller with no session nothing.
fn refuses(status: u16) -> bool {
    matches!(status, 401 | 403 | 404)
}

/// The one policy an exception has: a bypass for everyone, alone.
fn is_the_exception(app: &AccessApp) -> bool {
    let [policy] = app.policies.as_slice() else {
        return false;
    };
    app.app_type == "self_hosted"
        && is_bypass(&policy.decision)
        && policy.include == [json!({"everyone": {}})]
}

/// The declared row for `address` and its one policy, when the row says
/// exactly what an exception is.
fn declared<'a>(
    declaration: &'a AccessDeclaration,
    address: &Address,
) -> Result<(&'a DeclaredApp, &'a DeclaredPolicy), String> {
    let domain = address.domain();
    let app = declaration
        .application
        .iter()
        .find(|a| a.domain == domain)
        .ok_or_else(|| {
            format!("{domain} is not declared in access.toml on main, so it cannot be opened")
        })?;
    if app.app_type != "self_hosted" || app.short_lived_ca {
        return Err(format!(
            "{domain} is declared as an application of type {:?}, not a plain self_hosted one",
            app.app_type
        ));
    }
    if app.posture != Posture::Closed {
        return Err(format!(
            "{domain} is declared with posture open, which is for a whole site"
        ));
    }
    match app.policy.as_slice() {
        [p] if p.decision == "bypass"
            && p.include.everyone
            && p.include.emails.is_empty()
            && !p.include.unmanaged =>
        {
            Ok((app, p))
        }
        _ => Err(format!(
            "{domain} must declare one policy, a bypass for everyone, and nothing else"
        )),
    }
}

/// The live application that asks for a sign-in at `address` today: the
/// deepest one whose domain is the host or a parent path. It must ask
/// everyone, or there is no single door to make an exception in.
fn in_front<'a>(live: &'a [AccessApp], address: &Address) -> Result<&'a AccessApp, String> {
    let domain = address.domain();
    if let Some(wild) = live.iter().find(|a| {
        let host = a.domain.split('/').next().unwrap_or_default();
        a.domain.contains('*') && (host == address.host || host.contains('*'))
    }) {
        return Err(format!(
            "the account holds an application for {:?}; whether it covers {domain} is not read here",
            wild.domain
        ));
    }
    // With its slash it is a parent of nothing below, and a shallower
    // application would be named as the one in front.
    if let Some(folder) = live
        .iter()
        .find(|a| a.domain.ends_with('/') && domain.starts_with(a.domain.trim_end_matches('/')))
    {
        return Err(format!(
            "the account holds an application for {:?}, and what a trailing slash covers is not \
             read here",
            folder.domain
        ));
    }
    let front = live
        .iter()
        .filter(|a| {
            domain
                .strip_prefix(a.domain.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|a| a.domain.len())
        .ok_or_else(|| format!("no Access application stands in front of {domain}"))?;
    let asks = front.app_type == "self_hosted"
        && front.policies.iter().any(|p| p.decision == "allow")
        && !front.policies.iter().any(|p| is_bypass(&p.decision));
    if !asks {
        return Err(format!(
            "the application {:?} in front of {domain} is not a self_hosted one that asks \
             everyone to sign in",
            front.domain
        ));
    }
    Ok(front)
}

/// The live application at exactly `address`, if there is one. Two are
/// refused: a plan about "it" would be about either.
fn at_address<'a>(
    live: &'a [AccessApp],
    address: &Address,
) -> Result<Option<&'a AccessApp>, String> {
    let domain = address.domain();
    let mut found = live.iter().filter(|a| a.domain == domain);
    let first = found.next();
    if found.next().is_some() {
        return Err(format!("the account holds two applications for {domain}"));
    }
    Ok(first)
}

/// Quoted, because a name is whatever the dashboard holds: a newline in
/// one must not write a line of the plan.
fn front_line(front: &AccessApp) -> String {
    let policies: Vec<String> = front
        .policies
        .iter()
        .map(|p| format!("{:?} ({:?})", p.name, p.decision))
        .collect();
    format!(
        "in front of it: application {:?} {:?}, {:?}, policies: {}",
        front.id,
        front.domain,
        front.app_type,
        policies.join(", ")
    )
}

/// The plan that opens `address`, or why there is none. Everything it
/// rests on is in the text, so the same inputs give the same bytes and a
/// changed one gives others.
pub fn plan_open(
    declaration: &AccessDeclaration,
    live: &[AccessApp],
    address: &Address,
    gateway: &Gateway,
) -> Result<Plan, String> {
    let domain = address.domain();
    let (app, policy) = declared(declaration, address)?;
    let front = in_front(live, address)?;
    if let Some(there) = at_address(live, address)? {
        return Err(format!(
            "the account already holds application {} for {domain}{}",
            there.id,
            if is_the_exception(there) {
                ": it is open"
            } else {
                ", and it is not this exception; look at it in the Cloudflare dashboard"
            }
        ));
    }
    if gateway.at.status != 200 {
        return Err(format!(
            "the gateway answers {} at {} to a caller with no session, not 200: opening the \
             edge must not be what decides that a page is public",
            gateway.at.status, address.path
        ));
    }
    if !refuses(gateway.beneath.status) {
        return Err(format!(
            "the gateway answers {} at {} to a caller with no session, and the edge may open \
             what lies beneath the address too",
            gateway.beneath.status,
            address.beneath()
        ));
    }
    // One above every precedence the ACCOUNT holds, as `dns.observe`
    // creates its own: Cloudflare enforces uniqueness across applications
    // (AccessPolicySpec).
    let precedence = live
        .iter()
        .flat_map(|a| a.policies.iter().map(|p| p.precedence))
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let create_app = AccessAppSpec {
        name: app.name.clone(),
        domain: app.domain.clone(),
        app_type: app.app_type.clone(),
        session_duration: app.session_duration.clone(),
    };
    let create_policy = AccessPolicySpec {
        name: policy.name.clone(),
        decision: policy.decision.clone(),
        include: policy.include.rules(),
        precedence,
    };
    let text = format!(
        "OPEN ONE ADDRESS TO EVERYONE, WITHOUT A SIGN-IN\n\
         address: https://{domain}\n\
         why: {why:?}\n\
         {front}\n\
         what everyone will read there: 200, body sha256 {body}\n\
         beneath it the gateway itself answers {beneath} to a caller with no session\n\
         write 1: create an Access application {app}\n\
         write 2: create a policy on that application {policy}\n\
         nothing else is written, and a failed outside check removes write 1's application\n",
        // One line, whatever the declaration's prose holds.
        why = app.why.split_whitespace().collect::<Vec<_>>().join(" "),
        front = front_line(front),
        body = gateway.at.body_sha256,
        beneath = gateway.beneath.status,
        app = create_app.body(),
        policy = create_policy.body(),
    );
    Ok(Plan {
        text,
        writes: Writes::Open {
            app: create_app,
            policy: create_policy,
            body_sha256: gateway.at.body_sha256.clone(),
        },
    })
}

/// The plan that closes `address`, or why there is none. The row leaves
/// `access.toml` first: a declared exception that is absent is an alarm.
/// Only an application that is exactly an exception is deleted.
pub fn plan_close(
    declaration: &AccessDeclaration,
    live: &[AccessApp],
    address: &Address,
) -> Result<Plan, String> {
    let domain = address.domain();
    if declaration.application.iter().any(|a| a.domain == domain) {
        return Err(format!(
            "{domain} is still declared in access.toml on main; remove its row first"
        ));
    }
    let there = at_address(live, address)?
        .ok_or_else(|| format!("the account holds no application for {domain}: it is closed"))?;
    if !is_the_exception(there) {
        return Err(format!(
            "application {} for {domain} is not one bypass for everyone; look at it in the \
             Cloudflare dashboard",
            there.id
        ));
    }
    let front = in_front(live, address)?;
    let text = format!(
        "CLOSE ONE ADDRESS: EVERYONE IS ASKED TO SIGN IN AGAIN\n\
         address: https://{domain}\n\
         {front}\n\
         write 1: delete the Access application {id:?} {name:?}\n\
         nothing else is written\n",
        front = front_line(front),
        id = there.id,
        name = there.name,
    );
    Ok(Plan {
        text,
        writes: Writes::Close {
            app_id: there.id.clone(),
        },
    })
}

/// What one path answered from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub path: String,
    pub status: u16,
    /// The answer is Access's own login for this host.
    pub access_login: bool,
    pub body_sha256: String,
}

/// The paths the outside check asks, on the address's host.
pub fn outside_paths(address: &Address) -> Vec<String> {
    vec![
        address.path.clone(),
        "/".to_string(),
        "/login".to_string(),
        "/api/jobs".to_string(),
        address.sibling(),
        address.beneath(),
    ]
}

/// What is wrong with the answers after `act`, one line each; empty is a
/// pass. `body_sha256` is the body the signed plan named. A path that was
/// not answered is a failure: no evidence is not a pass.
pub fn outside_failures(
    act: Act,
    address: &Address,
    body_sha256: &str,
    answers: &[Answer],
) -> Vec<String> {
    outside_paths(address)
        .into_iter()
        .filter_map(|path| {
            let Some(a) = answers.iter().find(|a| a.path == path) else {
                return Some(format!("{path}: no answer was read"));
            };
            let (ok, want) = if act == Act::Open && path == address.path {
                (
                    a.status == 200 && !a.access_login && a.body_sha256 == body_sha256,
                    "200 with the body the plan named",
                )
            } else if act == Act::Open && path == address.beneath() {
                (
                    a.access_login || refuses(a.status),
                    "the sign-in or a refusal",
                )
            } else {
                (a.access_login, "the sign-in")
            };
            (!ok).then(|| {
                format!(
                    "{path}: wanted {want}, read {}{}",
                    a.status,
                    if a.access_login { " (the sign-in)" } else { "" }
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::credential_issuer::AccessPolicy;
    use super::super::dns_observe::parse_access_declaration;
    use super::*;

    const DOMAIN: &str = "boss.example.dev/.well-known/app-names";

    fn address() -> Address {
        Address::parse(DOMAIN).unwrap()
    }

    /// The tree's file shape, with `row` as the exception's own fields.
    fn declaration(row: &str) -> AccessDeclaration {
        parse_access_declaration(
            &format!("account_zone = \"example.dev\"\n{row}"),
            "example.dev",
        )
        .unwrap()
    }

    fn row(domain: &str, kind: &str, extra: &str, policy: &str) -> String {
        format!(
            "[[application]]\nname = \"app names\"\ndomain = \"{domain}\"\ntype = \"{kind}\"\n\
             session_duration = \"24h\"\nwhy = \"Apple reads it\"\n{extra}\n\
             [[application.policy]]\nname = \"everyone\"\n{policy}\n"
        )
    }

    const BYPASS: &str = "decision = \"bypass\"\ninclude.everyone = true";

    fn good() -> AccessDeclaration {
        declaration(&row(DOMAIN, "self_hosted", "", BYPASS))
    }

    fn policy(decision: &str, include: serde_json::Value, precedence: u32) -> AccessPolicy {
        AccessPolicy {
            id: format!("p{precedence}"),
            name: decision.to_string(),
            decision: decision.to_string(),
            include: vec![include],
            precedence,
        }
    }

    fn app(id: &str, domain: &str, policies: Vec<AccessPolicy>) -> AccessApp {
        AccessApp {
            id: id.to_string(),
            name: id.to_string(),
            domain: domain.to_string(),
            app_type: "self_hosted".to_string(),
            session_duration: "24h".to_string(),
            policies,
        }
    }

    fn allow(precedence: u32) -> AccessPolicy {
        policy(
            "allow",
            json!({"email": {"email": "a@example.dev"}}),
            precedence,
        )
    }

    fn everyone(precedence: u32) -> AccessPolicy {
        policy("bypass", json!({"everyone": {}}), precedence)
    }

    fn site() -> AccessApp {
        app("site", "boss.example.dev", vec![allow(3)])
    }

    fn served(status: u16, body: &str) -> Served {
        Served {
            status,
            body_sha256: body.to_string(),
        }
    }

    fn gateway(at: u16, beneath: u16) -> Gateway {
        Gateway {
            at: served(at, "aa11"),
            beneath: served(beneath, "bb22"),
        }
    }

    #[test]
    fn only_one_exact_address_is_an_address() {
        let a = address();
        assert_eq!(
            (a.host(), a.path()),
            ("boss.example.dev", "/.well-known/app-names")
        );
        assert_eq!(a.domain(), DOMAIN);
        for (domain, why) in [
            ("boss.example.dev", "whole site"),
            ("", "whole site"),
            ("boss.example.dev/", "root or a folder"),
            ("boss.example.dev/a/", "root or a folder"),
            ("*.example.dev/a", "plain lowercase hostname"),
            ("Boss.example.dev/a", "plain lowercase hostname"),
            ("boss.example.dev:443/a", "plain lowercase hostname"),
            ("x@boss.example.dev/a", "plain lowercase hostname"),
            ("localhost/a", "plain lowercase hostname"),
            ("https://boss.example.dev/a", "plain lowercase hostname"),
            ("/a", "plain lowercase hostname"),
            ("boss.example.dev/*", "something other than"),
            ("boss.example.dev/a/*", "something other than"),
            ("boss.example.dev//api/jobs", "something other than"),
            ("boss.example.dev/x/../api/jobs", "something other than"),
            ("boss.example.dev/./api", "something other than"),
            ("boss.example.dev/%61pi/jobs", "something other than"),
            ("boss.example.dev/a?b=c", "something other than"),
            ("boss.example.dev/a#b", "something other than"),
            ("boss.example.dev/a\\b", "something other than"),
            ("boss.example.dev/a b", "something other than"),
            ("boss.example.dev/a\nb", "something other than"),
            ("boss.example.dev/caf\u{e9}", "something other than"),
            ("boss.example.dev/api", "is ever opened"),
            ("boss.example.dev/api/tenant/manifest", "is ever opened"),
            ("boss.example.dev/API/jobs", "is ever opened"),
            ("boss.example.dev/auth/x", "is ever opened"),
            ("boss.example.dev/login", "is ever opened"),
            ("boss.example.dev/break-glass", "is ever opened"),
            ("boss.example.dev/boss-access-check", "makes up"),
            ("boss.example.dev/a/boss-access-check", "makes up"),
            ("boss.example.dev/boss-access-check/a", "makes up"),
        ] {
            let said = Address::parse(domain).expect_err(domain);
            assert!(said.contains(why), "{domain}: {said}");
        }
        assert!(Address::parse("boss.example.dev/apiary").is_ok());
    }

    /// The whole text, because the text is what is signed.
    #[test]
    fn the_opening_plan_says_everything_it_rests_on() {
        let live = [site(), app("other", "www.example.dev", vec![allow(7)])];
        let plan = plan_open(&good(), &live, &address(), &gateway(200, 401)).unwrap();
        assert_eq!(
            plan.text,
            "OPEN ONE ADDRESS TO EVERYONE, WITHOUT A SIGN-IN\n\
             address: https://boss.example.dev/.well-known/app-names\n\
             why: \"Apple reads it\"\n\
             in front of it: application \"site\" \"boss.example.dev\", \"self_hosted\", policies: \"allow\" (\"allow\")\n\
             what everyone will read there: 200, body sha256 aa11\n\
             beneath it the gateway itself answers 401 to a caller with no session\n\
             write 1: create an Access application {\"domain\":\"boss.example.dev/.well-known/app-names\",\"name\":\"app names\",\"session_duration\":\"24h\",\"type\":\"self_hosted\"}\n\
             write 2: create a policy on that application {\"decision\":\"bypass\",\"include\":[{\"everyone\":{}}],\"name\":\"everyone\",\"precedence\":8}\n\
             nothing else is written, and a failed outside check removes write 1's application\n"
        );
        let Writes::Open {
            app,
            policy,
            body_sha256,
        } = plan.writes
        else {
            panic!("an opening plan opens");
        };
        assert!(plan.text.contains(&app.body().to_string()));
        assert!(plan.text.contains(&policy.body().to_string()));
        assert_eq!(body_sha256, "aa11");
    }

    /// A signature is over the bytes, so each fact that changes must
    /// change them.
    #[test]
    fn a_changed_fact_changes_the_plan() {
        let live = [site()];
        let plan = |d: &AccessDeclaration, live: &[AccessApp], g: &Gateway| {
            plan_open(d, live, &address(), g).unwrap().text
        };
        let signed = plan(&good(), &live, &gateway(200, 401));
        assert_eq!(signed, plan(&good(), &live, &gateway(200, 401)));
        let mut body = gateway(200, 401);
        body.at.body_sha256 = "cc33".to_string();
        let renamed =
            declaration(&row(DOMAIN, "self_hosted", "", BYPASS).replace("app names", "other name"));
        let mut replaced = site();
        replaced.id = "site-2".to_string();
        let more = app("site", "boss.example.dev", vec![allow(3), allow(4)]);
        for (what, other) in [
            ("the page", plan(&good(), &live, &body)),
            ("beneath", plan(&good(), &live, &gateway(200, 404))),
            ("the row", plan(&renamed, &live, &gateway(200, 401))),
            ("the door", plan(&good(), &[replaced], &gateway(200, 401))),
            ("its policies", plan(&good(), &[more], &gateway(200, 401))),
        ] {
            assert_ne!(signed, other, "{what}");
        }
    }

    #[test]
    fn nothing_is_opened_that_the_declaration_does_not_say_exactly() {
        let to_a = "decision = \"bypass\"\ninclude.emails = [\"a@example.dev\"]";
        let both =
            "decision = \"bypass\"\ninclude.everyone = true\ninclude.emails = [\"a@example.dev\"]";
        let allowed = "decision = \"allow\"\ninclude.everyone = true";
        let two = format!("{BYPASS}\n[[application.policy]]\nname = \"more\"\n{allowed}");
        for (rows, why) in [
            (String::new(), "not declared"),
            (
                row("boss.example.dev/other", "self_hosted", "", BYPASS),
                "not declared",
            ),
            (row(DOMAIN, "ssh", "", BYPASS), "not a plain self_hosted"),
            (
                row(DOMAIN, "self_hosted", "short_lived_ca = true", BYPASS),
                "not a plain self_hosted",
            ),
            (
                row(DOMAIN, "self_hosted", "posture = \"open\"", allowed),
                "whole site",
            ),
            (row(DOMAIN, "self_hosted", "", to_a), "one policy"),
            (row(DOMAIN, "self_hosted", "", both), "one policy"),
            (row(DOMAIN, "self_hosted", "", allowed), "one policy"),
            (row(DOMAIN, "self_hosted", "", &two), "one policy"),
        ] {
            let said = plan_open(
                &declaration(&rows),
                &[site()],
                &address(),
                &gateway(200, 401),
            )
            .expect_err(why);
            assert!(said.contains(why), "{why}: {said}");
        }
    }

    #[test]
    fn nothing_is_opened_where_the_door_or_the_gateway_differs() {
        let mut ssh = site();
        ssh.app_type = "ssh".to_string();
        let open_site = app("site", "boss.example.dev", vec![allow(3), everyone(4)]);
        let open_parent = app("p", "boss.example.dev/.well-known", vec![everyone(4)]);
        let there = app("x", DOMAIN, vec![everyone(5)]);
        let odd = app("x", DOMAIN, vec![allow(5)]);
        let ok = gateway(200, 401);
        for (live, g, why) in [
            (vec![], &ok, "no Access application"),
            (
                vec![app("n", "ss.example.dev", vec![allow(1)])],
                &ok,
                "no Access application",
            ),
            (vec![ssh], &ok, "asks everyone"),
            (vec![open_site], &ok, "asks everyone"),
            (vec![site(), open_parent], &ok, "asks everyone"),
            (
                vec![app("site", "boss.example.dev", vec![])],
                &ok,
                "asks everyone",
            ),
            (
                vec![site(), app("w", "*.example.dev", vec![allow(1)])],
                &ok,
                "is not read here",
            ),
            (
                vec![site(), app("w", "boss.example.dev/a/*", vec![allow(1)])],
                &ok,
                "is not read here",
            ),
            (
                vec![
                    site(),
                    app("f", "boss.example.dev/.well-known/", vec![allow(1)]),
                ],
                &ok,
                "trailing slash",
            ),
            (
                vec![site(), app("f", &format!("{DOMAIN}/"), vec![everyone(5)])],
                &ok,
                "trailing slash",
            ),
            (vec![site(), there.clone()], &ok, "it is open"),
            (vec![site(), odd], &ok, "not this exception"),
            (vec![site(), there.clone(), there], &ok, "two applications"),
            (vec![site()], &gateway(401, 401), "not 200"),
            (vec![site()], &gateway(404, 404), "not 200"),
            (vec![site()], &gateway(200, 200), "beneath"),
            (vec![site()], &gateway(200, 302), "beneath"),
        ] {
            let said = plan_open(&good(), &live, &address(), g).expect_err(why);
            assert!(said.contains(why), "{why}: {said}");
        }
    }

    #[test]
    fn closing_deletes_one_exception_whose_row_is_gone() {
        let gone = declaration("");
        let there = app("x", DOMAIN, vec![everyone(5)]);
        assert_eq!(
            plan_close(&gone, &[site(), there.clone()], &address())
                .unwrap()
                .text,
            "CLOSE ONE ADDRESS: EVERYONE IS ASKED TO SIGN IN AGAIN\n\
             address: https://boss.example.dev/.well-known/app-names\n\
             in front of it: application \"site\" \"boss.example.dev\", \"self_hosted\", policies: \"allow\" (\"allow\")\n\
             write 1: delete the Access application \"x\" \"x\"\n\
             nothing else is written\n"
        );
        let mut forged = site();
        forged.policies[0].name = "a\nwrite 2: nothing".to_string();
        let plan = plan_close(&gone, &[forged, there.clone()], &address()).unwrap();
        assert_eq!(plan.text.lines().count(), 5, "{}", plan.text);
        assert_eq!(plan.writes, Writes::Close { app_id: "x".into() });
        let two_policies = app("x", DOMAIN, vec![everyone(5), allow(6)]);
        let to_one = app(
            "x",
            DOMAIN,
            vec![policy(
                "bypass",
                json!({"email": {"email": "a@example.dev"}}),
                5,
            )],
        );
        for (d, live, why) in [
            (&good(), vec![site(), there.clone()], "still declared"),
            (&gone, vec![site()], "it is closed"),
            (&gone, vec![site(), two_policies], "not one bypass"),
            (&gone, vec![site(), to_one], "not one bypass"),
            (&gone, vec![there], "no Access application"),
        ] {
            let said = plan_close(d, &live, &address()).expect_err(why);
            assert!(said.contains(why), "{why}: {said}");
        }
    }

    #[test]
    fn the_outside_check_passes_only_on_every_answer_it_wants() {
        let a = address();
        let paths = [
            "/.well-known/app-names",
            "/",
            "/login",
            "/api/jobs",
            "/.well-known/boss-access-check",
            "/.well-known/app-names/boss-access-check",
        ];
        assert_eq!(outside_paths(&a), paths);
        assert_eq!(
            Address::parse("boss.example.dev/robots").unwrap().sibling(),
            "/boss-access-check"
        );
        let answer = |path: &str, status, access_login, body: &str| Answer {
            path: path.to_string(),
            status,
            access_login,
            body_sha256: body.to_string(),
        };
        let login = |path: &str| answer(path, 302, true, "");
        let closed: Vec<Answer> = paths.iter().map(|p| login(p)).collect();
        let mut open = closed.clone();
        open[0] = answer(paths[0], 200, false, "aa11");
        let failed = |act, answers: &[Answer]| outside_failures(act, &a, "aa11", answers);
        assert!(failed(Act::Open, &open).is_empty());
        assert!(failed(Act::Close, &closed).is_empty());
        // Beneath, the gateway's own refusal hands out nothing; once the
        // address is closed the edge asks there again.
        let mut refused = open.clone();
        refused[5] = answer(paths[5], 401, false, "");
        assert!(failed(Act::Open, &refused).is_empty());
        let mut still = closed.clone();
        still[5] = answer(paths[5], 401, false, "");
        assert_eq!(failed(Act::Close, &still).len(), 1);
        assert_eq!(failed(Act::Close, &open).len(), 1);
        for (at, bad) in [
            (0, login(paths[0])),
            (0, answer(paths[0], 200, false, "other")),
            (0, answer(paths[0], 404, false, "aa11")),
            (1, answer(paths[1], 200, false, "")),
            (2, answer(paths[2], 200, false, "")),
            // The application answering for itself is not the edge.
            (3, answer(paths[3], 401, false, "")),
            (4, answer(paths[4], 404, false, "")),
            (5, answer(paths[5], 200, false, "")),
        ] {
            let mut answers = open.clone();
            answers[at] = bad;
            let said = failed(Act::Open, &answers);
            assert_eq!(said.len(), 1, "{at}: {said:?}");
            assert!(
                said[0].starts_with(&format!("{}: wanted", paths[at])),
                "{said:?}"
            );
        }
        assert_eq!(failed(Act::Open, &[]).len(), paths.len());
    }
}
