//! Human job-owner resolution (subject-model Q7, approved
//! 2026-07-15): every Job names a responsible HUMAN owner. Steps may
//! be automation-owned; the Job — the unit of accountability — may
//! not. Before this, 18k+ live jobs were owned by `system-sim` /
//! `automation:*` / `rule:*` actors and zero by people.
//!
//! Resolution runs server-side in the create handler, so callers
//! (the sim, dispatcher spawn rules, /shop) don't each need roster
//! knowledge:
//!
//! 1. If the requested owner is an ACTIVE EMPLOYEE, keep it — a
//!    human choice is never overridden.
//! 2. Otherwise resolve the kind's `metadata.owner_role` (registry
//!    data — same channel as `surfaces`) to an active holder,
//!    hash-spread over the job id so ownership distributes across
//!    holders yet stays deterministic across replays.
//! 3. No `owner_role`? Fall back to the first role-bearing step's
//!    `authority_role` — the platform meta-kinds resolve this way
//!    (workflow-design → a workflow-approver holder).
//! 4. Nothing resolves → the create is rejected. A Job with no
//!    responsible human is the modeling error Q7 exists to end.
//!
//! The owner is who is ACCOUNTABLE, never who FILED. Replacing an
//! agent's or a rule's id here is right for the owner — the Self/Team
//! policy scope, the `notify_on_done` wait-is-over signal and the
//! terminal notification route on it — but it left the person credited
//! with the filing on every such packet (all 984 ops-requests closed in
//! two days read `emp-david`, backlog 958edca6). The filer is recorded
//! beside it, at the same admission, as `metadata.opened_by`
//! ([`crate::opened_by`]).
//!
//! Same opt-in shape as the subject-existence gate:
//! `JobsApiState::roster: Option<Arc<dyn RosterLookup>>`; `None`
//! skips resolution (in-memory adapters without an upstream stack).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;

/// Minimal roster port: who actively holds a role, and is this id an
/// active employee at all.
#[async_trait]
pub trait RosterLookup: Send + Sync {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String>;
    async fn is_active_employee(&self, id: &str) -> Result<bool, String>;
    /// The first active platform-admin hire, and whether `id` is an active
    /// person, both from ONE reading of the roster: read apart, an empty
    /// first answer and a whole second one say a present person left. This
    /// read authorizes an act, so a configured filing override or a cache
    /// of role holders cannot supply its answer.
    async fn platform_owner_and_whether_active(
        &self,
        _id: &str,
    ) -> Result<Option<(String, bool)>, String> {
        Err("this roster does not resolve the platform owner".into())
    }
    /// Every ACTIVE person seated at a station, with the station names
    /// they are seated at in their row's order (design 59728673 D4,
    /// backlog 274148b2 car 2). A person seated nowhere is absent.
    ///
    /// A roster that does not serve seats ANSWERS AN ERROR, never an
    /// empty list (builder rule 21.2): an empty answer would route every
    /// flag to the root's fallback as if nobody were seated, and the
    /// person seated lower in the tree would never see theirs.
    async fn seated(&self) -> Result<Vec<crate::flag_desk::Seat>, String> {
        Err("this roster does not serve seats (`stations` on the people row)".into())
    }
    /// Is `id` a person's own id, whatever their status (c3e83668)? The
    /// active roster cannot say no: an inactive person is still one. A
    /// roster that does not serve this ANSWERS AN ERROR, never `false`.
    async fn native_person_exists(&self, _id: &str) -> Result<bool, String> {
        Err("this roster does not say whether an id is a person's".into())
    }
    /// Is `address` a person's address, whatever their status and in any
    /// letter case? `known` is a person the caller knows to exist, with
    /// an address: a listing that does not show them was not read whole,
    /// and is an error.
    async fn person_holds_address(&self, _address: &str, _known: &str) -> Result<bool, String> {
        Err("this roster does not say whose an address is".into())
    }
}

/// True when the id names a machine-shaped actor rather than a
/// person: the `ActorId` union's non-human arms plus the historical
/// pseudo-owners the audit catalogued.
///
/// The union's own parse decides the first half: every colon-bearing
/// id is a machine — a named automation (`automation:<slug>`,
/// `rule:<name>`) or an agent session (`<mode>:<model>`, e.g.
/// `claude:opus-5`) — and so is a registered agent's bare id
/// (`agent-claude`, design 6fda05ae). Reading it off `ActorId` rather
/// than off a copy of its prefixes is what keeps this predicate and
/// `ActorId::is_human` one definition (§9a): the `agent-` spelling
/// would otherwise have needed adding here by hand, and until it was,
/// a registered agent would have owned a Job as if it were staff.
pub fn is_automation_shaped(owner: &str) -> bool {
    owner.is_empty()
        || owner
            .parse::<boss_core::actor::ActorId>()
            .is_ok_and(|a| !a.is_human())
        || owner.starts_with("system")
        || owner == "direct-shop"
        || owner == "bootstrap"
}

/// Whether admission keeps `requested` as the owner exactly as sent —
/// the one rule [`resolve_owner`] applies first, and the one the
/// already-admitted comparison in the create handler asks, so a re-send
/// is compared on the owner only when admission would have stored it
/// (backlog dc7c91cc, SF-B: a departed owner is replaced by a role
/// holder, and comparing the SENT id with the stored one refused every
/// byte-identical re-send, forever). `roster` is `None` where no
/// resolution runs, and then a human-shaped owner is kept.
pub async fn kept_as_sent(roster: Option<&dyn RosterLookup>, requested: &str) -> bool {
    if is_automation_shaped(requested) {
        return false;
    }
    let Some(roster) = roster else {
        return true;
    };
    match roster.is_active_employee(requested).await {
        Ok(true) => true,
        // A human-shaped id that isn't on the active roster (departed
        // employee, typo) falls through to role resolution rather than
        // silently owning work.
        Ok(false) => false,
        // Roster unavailable: keep the caller's human-shaped choice
        // rather than wedging creates on a people-api blip.
        // Automation-shaped owners do NOT get this grace — they have no
        // claim to keep.
        Err(_) => true,
    }
}

/// Resolve the responsible human for a job. `requested` is whatever
/// the caller put on the wire; `job_id` seeds the deterministic
/// spread; `owner_role` / `step_fallback_role` come from the kind
/// spec. Returns the resolved employee id, or Err with the reason
/// the create must be rejected.
pub async fn resolve_owner(
    roster: &dyn RosterLookup,
    requested: &str,
    job_id: &str,
    owner_role: Option<&str>,
    step_fallback_role: Option<&str>,
) -> Result<String, String> {
    if kept_as_sent(Some(roster), requested).await {
        return Ok(requested.to_string());
    }

    for role in [owner_role, step_fallback_role].into_iter().flatten() {
        let holders = roster
            .active_holders(role)
            .await
            .map_err(|e| format!("roster lookup for role `{role}` failed: {e}"))?;
        if !holders.is_empty() {
            // Deterministic spread: stable across replays (job ids
            // are deterministic in sim runs), distributed across
            // holders. Sort first — the roster's order is not part
            // of the contract.
            let mut sorted = holders;
            sorted.sort();
            let idx = (fxhash(job_id) as usize) % sorted.len();
            return Ok(sorted[idx].clone());
        }
    }

    Err(format!(
        "no responsible human resolvable for owner `{requested}` \
         (owner_role {owner_role:?}, step fallback {step_fallback_role:?}) — \
         every Job names a human owner (Q7)"
    ))
}

/// Small stable string hash (FNV-1a) — NOT DefaultHasher, whose seed
/// varies per process and would break replay determinism.
fn fxhash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// HTTP-backed roster over boss-people, with a short TTL cache so a
/// sim burst of creates doesn't turn into a people-api hammer.
pub struct ReqwestRosterLookup {
    /// Stamped with the machine token, redirects off (review S2 of
    /// design 6805c764 car 2: this roster read sent none).
    client: boss_core::machine_token::Client,
    people_base: String,
    cache: Mutex<HashMap<String, (Instant, Vec<String>)>>,
    ttl: Duration,
}

#[derive(serde::Deserialize)]
struct EmployeeRow {
    id: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    hire_date: Option<chrono::NaiveDate>,
    #[serde(default)]
    email: Option<String>,
    /// The person's seats (design 59728673 D4), absent when seated nowhere.
    #[serde(default)]
    stations: Option<Vec<String>>,
}

/// The production roster read's whole-request bound. Named so a test can
/// state a fixture delay RELATIVE to it rather than retype the number
/// (f10419f9).
pub const ROSTER_TIMEOUT: Duration = Duration::from_secs(5);

/// The most people one roster read asks for.
const ROSTER_PAGE: usize = 1000;

impl ReqwestRosterLookup {
    pub fn new(people_base: impl Into<String>) -> Self {
        Self {
            client: boss_core::machine_token::Client::build(
                reqwest::Client::builder().timeout(ROSTER_TIMEOUT),
            )
            .expect("reqwest client"),
            people_base: people_base.into(),
            cache: Mutex::new(HashMap::new()),
            ttl: Duration::from_secs(60),
        }
    }

    async fn fetch_all(&self) -> Result<Vec<EmployeeRow>, String> {
        let url = format!("{}/api/people?limit={ROSTER_PAGE}", self.people_base);
        let mut h = reqwest::header::HeaderMap::new();
        let user = serde_json::json!({
            "id": "system-jobs",
            "role": "system",
            "access_tier": "operator",
            "territory_account_ids": [],
            "direct_report_ids": [],
            "department": null,
        })
        .to_string();
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&user) {
            h.insert("x-boss-user", v);
        }
        let resp = self
            .client
            .get(&url)
            .headers(h)
            .send()
            .await
            // Display retains only the URL; keep the original transport cause
            // so a timeout, refused connection and broken reply stay distinct.
            .map_err(|e| format!("{e:?}"))?;
        if !resp.status().is_success() {
            return Err(format!("{url} {}", resp.status()));
        }
        let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        // Tolerate both bare-array and {employees: []} shapes.
        let rows = body.get("employees").cloned().unwrap_or(body);
        serde_json::from_value(rows).map_err(|e| e.to_string())
    }

    async fn holders_uncached(&self, role: &str) -> Result<Vec<String>, String> {
        let rows = self.fetch_all().await?;
        Ok(rows
            .into_iter()
            .filter(|r| {
                r.role.as_deref() == Some(role)
                    && r.status.as_deref().unwrap_or("active") == "active"
            })
            .map(|r| r.id)
            .collect())
    }
}

#[async_trait]
impl RosterLookup for ReqwestRosterLookup {
    async fn platform_owner_and_whether_active(
        &self,
        id: &str,
    ) -> Result<Option<(String, bool)>, String> {
        let rows = self.fetch_all().await?;
        // A full page may be cut, and a person past the cut has not left.
        if rows.len() >= ROSTER_PAGE {
            return Err(format!(
                "the people listing filled its page of {ROSTER_PAGE}, so it does not show it was read whole"
            ));
        }
        let active = rows
            .iter()
            .any(|row| row.id == id && row.status.as_deref().unwrap_or("active") == "active");
        let holders = rows
            .into_iter()
            .filter(|row| {
                row.role.as_deref() == Some(boss_core::roles::PLATFORM_ADMIN_ROLE)
                    && row.status.as_deref() == Some("active")
            })
            .map(|row| boss_core::platform_owner::Holder {
                id: row.id,
                hire_date: row.hire_date,
            })
            .collect::<Vec<_>>();
        Ok(boss_core::platform_owner::first_hire(&holders).map(|owner| (owner, active)))
    }

    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        if let Some((at, holders)) = self.cache.lock().unwrap().get(role)
            && at.elapsed() < self.ttl
        {
            return Ok(holders.clone());
        }
        let holders = self.holders_uncached(role).await?;
        // Absence is not a fact worth remembering. At bootstrap an
        // empty roster for a role is exactly the state about to change
        // — the baseline seed races the first spawn rules — and caching
        // it for the full TTL converted that one-second race into a
        // fatal minute: the brewery prepare's Q7 resolution failed
        // against a poisoned entry while the just-seeded admin sat
        // invisible, aborting the whole fresh install (2026-08-22).
        // Populated rosters keep the cache that shields people-api
        // from sim bursts; emptiness gets re-asked.
        if !holders.is_empty() {
            self.cache
                .lock()
                .unwrap()
                .insert(role.to_string(), (Instant::now(), holders.clone()));
        }
        Ok(holders)
    }

    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        let rows = self.fetch_all().await?;
        Ok(rows
            .iter()
            .any(|r| r.id == id && r.status.as_deref().unwrap_or("active") == "active"))
    }

    /// The exact-id door (`GET /api/people/{id}/exists`), which reads the
    /// row whatever its status and applies no roster scope. Uncached. A
    /// server without the door answers 404, which is no answer, never
    /// "no such person".
    async fn native_person_exists(&self, id: &str) -> Result<bool, String> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Answer {
            exists: bool,
        }
        let mut url = reqwest::Url::parse(&self.people_base).map_err(|e| e.to_string())?;
        url.path_segments_mut()
            .map_err(|()| "the people base address takes no path".to_string())?
            .pop_if_empty()
            .extend(["api", "people", id, "exists"]);
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("{e:?}"))?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(format!("the exact-id read returned {}", response.status()));
        }
        let body = response.bytes().await.map_err(|e| format!("{e:?}"))?;
        serde_json::from_slice::<Answer>(&body)
            .map(|answer| answer.exists)
            .map_err(|e| format!("the exact-id answer is unreadable: {e}"))
    }

    async fn person_holds_address(&self, address: &str, known: &str) -> Result<bool, String> {
        let rows = self.fetch_all().await?;
        // Two ways an address can be missing from a listing and still be
        // somebody's: the page was full, or rows are served without them.
        let control = rows.iter().any(|r| r.id == known && r.email.is_some());
        if !control || rows.len() >= ROSTER_PAGE {
            return Err(format!(
                "the people listing ({} rows) does not show it was read whole: it must carry \
                 {known:?} with an address and be shorter than {ROSTER_PAGE}",
                rows.len()
            ));
        }
        let address = address.trim();
        Ok(rows
            .iter()
            .filter_map(|r| r.email.as_deref())
            .any(|email| email.trim().eq_ignore_ascii_case(address)))
    }

    /// Read uncached: a seat write re-routes open flags on the next desk
    /// read (design 59728673 D4), not a TTL later.
    async fn seated(&self) -> Result<Vec<crate::flag_desk::Seat>, String> {
        let rows = self.fetch_all().await?;
        Ok(rows
            .into_iter()
            .filter(|r| r.status.as_deref().unwrap_or("active") == "active")
            .filter_map(|r| {
                let stations = r.stations.filter(|s| !s.is_empty())?;
                Some(crate::flag_desk::Seat {
                    person: r.id,
                    stations,
                })
            })
            .collect())
    }
}

#[cfg(test)]
pub mod test_helpers {
    //! In-memory roster for tests: role → holder ids.

    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    pub struct InMemoryRoster {
        pub by_role: HashMap<String, Vec<String>>,
    }

    impl InMemoryRoster {
        pub fn new() -> Self {
            Self::default()
        }
        pub fn with_holder(mut self, role: &str, id: &str) -> Self {
            self.by_role
                .entry(role.to_string())
                .or_default()
                .push(id.to_string());
            self
        }
    }

    #[async_trait]
    impl RosterLookup for InMemoryRoster {
        async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
            Ok(self.by_role.get(role).cloned().unwrap_or_default())
        }
        async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
            Ok(self.by_role.values().any(|v| v.iter().any(|h| h == id)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_helpers::InMemoryRoster;

    /// A roster over a fixture people service answering `people` on every
    /// path. Unstamped: a fixture never reads a machine credential.
    async fn over(
        status: axum::http::StatusCode,
        people: serde_json::Value,
    ) -> (
        ReqwestRosterLookup,
        std::sync::Arc<Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            seen.lock().unwrap().push(uri.to_string());
            let answer = (status, people.to_string());
            async move { answer }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let roster = ReqwestRosterLookup {
            client: boss_core::machine_token::Client::unstamped(reqwest::Client::builder())
                .unwrap(),
            people_base: format!("http://{}", listener.local_addr().unwrap()),
            cache: Mutex::new(HashMap::new()),
            ttl: Duration::from_secs(60),
        };
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (roster, asked, server)
    }

    /// c3e83668: only a whole boolean from the exact-id door is an answer.
    #[tokio::test]
    async fn a_native_person_is_known_only_from_a_whole_exact_answer() {
        use axum::http::StatusCode;
        use serde_json::json;
        for (status, body, expected) in [
            (StatusCode::OK, json!({"exists": true}), Some(true)),
            (StatusCode::OK, json!({"exists": false}), Some(false)),
            (StatusCode::OK, json!({}), None),
            (StatusCode::OK, json!({"exists": null}), None),
            (StatusCode::OK, json!({"exists": "false"}), None),
            (
                StatusCode::OK,
                json!({"exists": false, "partial": true}),
                None,
            ),
            (StatusCode::NOT_FOUND, json!({"exists": false}), None),
            (StatusCode::FORBIDDEN, json!({"exists": false}), None),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"exists": false}),
                None,
            ),
        ] {
            let (roster, asked, server) = over(status, body.clone()).await;
            let read = roster.native_person_exists("a/person?x=1#y").await;
            server.abort();
            assert_eq!(read.as_ref().ok().copied(), expected, "{body}: {read:?}");
            assert_eq!(
                *asked.lock().unwrap(),
                ["/api/people/a%2Fperson%3Fx=1%23y/exists"],
                "one read, of the exact id, and no fallback"
            );
        }
        let plain = InMemoryRoster::new();
        assert!(plain.native_person_exists("any").await.is_err());
        assert!(plain.person_holds_address("any", "any").await.is_err());
    }

    /// The owner and whether a person is active are read off ONE listing,
    /// and a listing that fills its page shows neither (backlog 0c35b081).
    #[tokio::test]
    async fn the_owner_and_a_persons_presence_come_from_one_whole_page() {
        use axum::http::StatusCode;
        use serde_json::json;
        let row = |id: &str, role: &str, status: &str| json!({"id": id, "role": role, "status": status, "hire_date": "2020-01-01"});
        let page = json!([
            row("emp-owner", boss_core::roles::PLATFORM_ADMIN_ROLE, "active"),
            row("emp-here", "operator", "active"),
            row("emp-left", "operator", "terminated"),
        ]);
        let (roster, asked, server) = over(StatusCode::OK, page).await;
        for (id, active) in [("emp-here", true), ("emp-left", false), ("emp-none", false)] {
            let read = roster.platform_owner_and_whether_active(id).await;
            assert_eq!(read, Ok(Some(("emp-owner".into(), active))), "{id}");
        }
        assert_eq!(asked.lock().unwrap().len(), 3, "one read for each question");
        server.abort();

        let mut full = vec![row("emp-1", "operator", "active"); ROSTER_PAGE - 1];
        full.push(row(
            "emp-owner",
            boss_core::roles::PLATFORM_ADMIN_ROLE,
            "active",
        ));
        let (roster, _, server) = over(StatusCode::OK, json!(full)).await;
        let read = roster.platform_owner_and_whether_active("emp-none").await;
        server.abort();
        assert!(
            read.as_ref()
                .is_err_and(|why| why.contains("filled its page")),
            "{read:?}"
        );
    }

    /// c3e83668: "no person has this address" needs a listing that shows
    /// it was whole. An inactive person's address is still theirs.
    #[tokio::test]
    async fn an_address_is_nobodys_only_on_a_listing_read_whole() {
        use serde_json::json;
        let david = json!({"id": "emp-david", "email": "David@login.example"});
        let left = json!({"id": "emp-left", "email": "left@login.example", "status": "inactive"});
        let full: Vec<_> = (1..ROSTER_PAGE)
            .map(|n| json!({"id": format!("emp-{n}"), "email": "x@login.example"}))
            .chain([david.clone()])
            .collect();
        for (people, address, expected) in [
            (json!([david, left]), "david@LOGIN.example", Some(true)),
            (json!([david, left]), "left@login.example", Some(true)),
            (json!([david, left]), "codex@login.example", Some(false)),
            (json!([left]), "codex@login.example", None),
            (json!([]), "codex@login.example", None),
            (
                json!([{"id": "emp-david"}, left]),
                "codex@login.example",
                None,
            ),
            (json!(full), "codex@login.example", None),
        ] {
            let (roster, _, server) = over(axum::http::StatusCode::OK, people).await;
            let read = roster.person_holds_address(address, "emp-david").await;
            server.abort();
            assert_eq!(read.as_ref().ok().copied(), expected, "{address}: {read:?}");
        }
    }

    #[tokio::test]
    async fn automation_owner_resolves_to_role_holder_deterministically() {
        let roster = InMemoryRoster::new()
            .with_holder("bookkeeper", "emp-bk-2")
            .with_holder("bookkeeper", "emp-bk-1");
        let a = resolve_owner(&roster, "system-sim", "job-1", Some("bookkeeper"), None)
            .await
            .unwrap();
        let b = resolve_owner(&roster, "system-sim", "job-1", Some("bookkeeper"), None)
            .await
            .unwrap();
        assert_eq!(a, b, "same job id must resolve identically");
        assert!(a.starts_with("emp-bk-"));
    }

    #[tokio::test]
    async fn human_owner_is_kept_and_unresolvable_is_rejected() {
        let roster = InMemoryRoster::new().with_holder("brewer", "emp-brew-1");
        let kept = resolve_owner(&roster, "emp-brew-1", "j", Some("brewer"), None)
            .await
            .unwrap();
        assert_eq!(kept, "emp-brew-1");

        let err = resolve_owner(&roster, "automation:seed", "j", Some("bookkeeper"), None).await;
        assert!(err.is_err(), "no holder for the role and no fallback");
    }

    /// Q7 says every Job names a responsible HUMAN owner. An agent is
    /// a CPU, not a person, so an agent-shaped owner must resolve away
    /// to a role holder exactly like an automation does — including
    /// when the roster is unreachable, where a human-shaped id is kept
    /// on faith and a machine-shaped one has no claim to keep.
    #[tokio::test]
    async fn an_agent_owner_is_machine_shaped_and_resolves_to_a_human() {
        assert!(is_automation_shaped("claude:opus-5"));
        assert!(is_automation_shaped("claude:fable"));
        // The registry spelling (design 6fda05ae) is the same class in
        // a colon-free id; the shape test reads it off the ActorId
        // parse rather than off a second copy of the prefix.
        assert!(is_automation_shaped("agent-claude"));
        assert!(!is_automation_shaped("emp-brew-1"));

        let roster = InMemoryRoster::new().with_holder("brewer", "emp-brew-1");
        for agent in ["claude:fable", "agent-claude"] {
            let owner = resolve_owner(&roster, agent, "j", Some("brewer"), None)
                .await
                .unwrap();
            assert_eq!(owner, "emp-brew-1", "{agent}");
        }
    }

    #[tokio::test]
    async fn roster_transport_failure_keeps_the_original_source_chain() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                drop(socket);
            }
        });
        let roster = ReqwestRosterLookup {
            client: boss_core::machine_token::Client::unstamped(
                reqwest::Client::builder().timeout(Duration::from_secs(5)),
            )
            .unwrap(),
            people_base: base,
            cache: Mutex::new(HashMap::new()),
            ttl: Duration::from_secs(60),
        };
        let error = roster.active_holders("platform-admin").await.unwrap_err();
        server.abort();
        assert!(
            error.contains("source:"),
            "original transport source lost: {error}"
        );
    }

    #[tokio::test]
    async fn step_authority_role_is_the_fallback() {
        let roster = InMemoryRoster::new().with_holder("workflow-approver", "emp-lead-1");
        let owner = resolve_owner(&roster, "system-sim", "j", None, Some("workflow-approver"))
            .await
            .unwrap();
        assert_eq!(owner, "emp-lead-1");
    }

    /// The 2026-08-22 fresh-install abort: docs indexing fired a spawn
    /// rule before the baseline seed ran, the resulting empty
    /// platform-admin lookup was cached for the full TTL, and the
    /// brewery prepare's morning-brew bootstrap then failed Q7 against
    /// the poisoned cache while the just-seeded admin sat invisible —
    /// aborting the install. Absence at bootstrap is exactly the state
    /// about to change; it must be re-asked, while populated rosters
    /// keep the cache that protects people-api from sim bursts.
    #[tokio::test]
    async fn an_empty_holder_list_is_not_cached() {
        use std::sync::Arc;
        use std::sync::Mutex as StdMutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let people: Arc<StdMutex<Vec<serde_json::Value>>> = Arc::new(StdMutex::new(vec![]));
        let served = people.clone();
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&requests);
        let app = axum::Router::new().route(
            "/api/people",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                assert!(headers.get(boss_core::machine_token::HEADER).is_none());
                let first = seen.fetch_add(1, Ordering::SeqCst) == 0;
                let rows = served.lock().unwrap().clone();
                async move {
                    // The control for f10419f9: the first answer arrives
                    // AFTER the production bound. Gate 516946b3 went red
                    // here with "TimedOut after 14.8 s" against this
                    // in-process stub, because the read carried a
                    // wall-clock deadline that a loaded gate pod's
                    // scheduler, not the code, decided. The subject is the
                    // cache; the read waits on the fixture's answer.
                    if first {
                        tokio::time::sleep(ROSTER_TIMEOUT + Duration::from_secs(1)).await;
                    }
                    axum::Json(serde_json::Value::Array(rows))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        // This cache fixture exercises real HTTP, but must never read or
        // transmit the estate's mounted token. It carries NO request
        // timeout: the stub shares this test's one runtime thread, so a
        // wall-clock bound here measured the gate pod's scheduler rather
        // than the cache, and nothing in this test asserts the production
        // `ROSTER_TIMEOUT` (f10419f9). It cannot hang instead: a handler
        // that panics drops its connection and a server that ends refuses
        // the next one, both of which the read reports as an error.
        let roster = ReqwestRosterLookup {
            client: boss_core::machine_token::Client::unstamped(reqwest::Client::builder())
                .unwrap(),
            people_base: base,
            cache: Mutex::new(HashMap::new()),
            ttl: Duration::from_secs(60),
        };
        assert!(
            !server.is_finished(),
            "fixture server ended before the roster read"
        );
        let began = Instant::now();
        assert_eq!(
            roster.active_holders("platform-admin").await.unwrap_or_else(|error| {
                panic!("initial roster read failed after {:?}, server ended={}, requests={}: {error}", began.elapsed(), server.is_finished(), requests.load(Ordering::SeqCst))
            }),
            Vec::<String>::new(),
            "roster starts empty"
        );

        // The baseline seed lands one second later.
        people.lock().unwrap().push(serde_json::json!({
            "id": "emp-admin", "role": "platform-admin", "status": "active"
        }));
        assert_eq!(
            roster.active_holders("platform-admin").await.unwrap_or_else(|error| {
                panic!("seeded roster read failed after {:?}, server ended={}, requests={}: {error}", began.elapsed(), server.is_finished(), requests.load(Ordering::SeqCst))
            }),
            vec!["emp-admin".to_string()],
            "the just-seeded admin must be visible immediately — empty is not a fact"
        );

        // A populated roster IS cached: a second holder appearing does
        // not show up until the TTL expires.
        people.lock().unwrap().push(serde_json::json!({
            "id": "emp-admin-2", "role": "platform-admin", "status": "active"
        }));
        assert_eq!(
            roster.active_holders("platform-admin").await.unwrap_or_else(|error| {
                panic!("cached roster read failed after {:?}, server ended={}, requests={}: {error}", began.elapsed(), server.is_finished(), requests.load(Ordering::SeqCst))
            }),
            vec!["emp-admin".to_string()],
            "populated results keep the TTL cache"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        server.abort();
    }
}
