//! Core vocabulary — actions, resources, scope, rules, decisions.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Action — what the caller is trying to do.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Read,
    Create,
    Update,
    Close,
    SignOff,
    Delete,
    /// Flip a draft Workflow (or similar lifecycle resource) to active.
    /// Separate from Update so organizations can let many roles draft
    /// while restricting who can actually make a draft live.
    Publish,
    /// Flip an active resource to retired. Pairs with Publish.
    Retire,
}

impl Action {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Create => "create",
            Self::Update => "update",
            Self::Close => "close",
            Self::SignOff => "sign-off",
            Self::Delete => "delete",
            Self::Publish => "publish",
            Self::Retire => "retire",
        }
    }
}

impl std::str::FromStr for Action {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "read" => Ok(Self::Read),
            "create" => Ok(Self::Create),
            "update" => Ok(Self::Update),
            "close" => Ok(Self::Close),
            "sign-off" => Ok(Self::SignOff),
            "delete" => Ok(Self::Delete),
            "publish" => Ok(Self::Publish),
            "retire" => Ok(Self::Retire),
            other => Err(format!("unknown action: {other}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Resource — the noun being acted on. Tier-extensible string newtype;
// tenants introduce new kinds via `Resource::new(...)` without forking core.
// ---------------------------------------------------------------------------

/// Resource is a policy-gated kind of thing — what a rule says "Read /
/// Update / Close / SignOff is allowed on." Tier-1 (state-machine OS)
/// kinds are `job`, `step`, `policy-rule`, `workflow`, `step-plugin`;
/// module + tenant crates introduce their own kinds (`invoice`,
/// `account`, `specimen`, …) by calling `Resource::new("specimen")`
/// without modifying core. Helper constructors are provided for the
/// 13 kinds the platform ships out of the box; they're shorthand —
/// not the gating list.
///
/// Wire + DB format is the bare kebab-case string ("policy-rule",
/// "workflow", "purchase-order"). `#[serde(transparent)]` makes the
/// newtype invisible on the wire — a v1 policy_rules row with
/// `resource = 'invoice'` deserializes the same after this lift.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Resource(String);

impl Resource {
    /// Construct from any kebab-case-ish string. No validation: callers
    /// own the namespace.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }

    // ---- Platform-level (Tier 1) resources -------------------------
    /// Every kind of packet. Create on it is the ALL-KINDS grant: the
    /// deploy superuser and break-glass hold it, and it opens a packet
    /// of any kind (design 222fc982).
    pub fn job() -> Self {
        Self::new("job")
    }
    /// Packets of one kind — what opening a packet asks Create on
    /// (design 222fc982, decided 2026-09-27; backlog 6dc75abd). A tenant
    /// grants a role Create on `job:user-feedback` so it can file
    /// feedback without also being able to file an `ops-request`, which
    /// plain Create on [`Resource::job`] would admit. The one spelling:
    /// admission, tenant seeds and their pins all build it here.
    pub fn job_of_kind(kind: &str) -> Self {
        Self::new(format!("job:{kind}"))
    }
    pub fn step() -> Self {
        Self::new("step")
    }
    pub fn policy_rule() -> Self {
        Self::new("policy-rule")
    }
    pub fn workflow() -> Self {
        Self::new("workflow")
    }
    /// Reading an unpublished draft — a workflow or station version
    /// never published — WITHOUT any authoring verb (backlog f21804d8,
    /// design 600c07d7, decided 2026-10-17). Until then a draft was read
    /// only by who may author one, so a read-only observer that captures
    /// the complete graph could qualify only by being granted Create,
    /// Update or Publish on `workflow`. Deliberately not a shipped
    /// resource: the read-only roles (the auditor's, which an audit-opted
    /// guest also carries) would inherit it, and a draft is an author's
    /// workspace. The deploy superuser holds it in `default_rules`; an
    /// install grants a named observer role as a policy row.
    pub fn workflow_draft() -> Self {
        Self::new("workflow-draft")
    }
    /// Raw audit-log rows, wherever they are surfaced as results —
    /// global search, a View over `events`, any future reader.
    ///
    /// The log itself is still written and tailed out-of-band; this
    /// governs who may be handed its rows back as a *result set*,
    /// which is a different question and one that used to have no
    /// answer at all.
    pub fn event() -> Self {
        Self::new("event")
    }
    /// The estate: the machines BOSS declares it runs on and the loop's
    /// readings of them — `GET /api/estate/nodes`, `/observations` and
    /// `/comparisons` (backlog e5f7b51e). Its own resource rather than
    /// `subject` + `event`, which those reads asked at first, because
    /// the break-glass session must read it during a recovery and must
    /// NOT gain `subject` (a door key, not a data key): one grant opens
    /// exactly these three reads and nothing else.
    pub fn estate() -> Self {
        Self::new("estate")
    }

    /// The general ledger as a readable surface: accounts, the trial
    /// balance, the three statements, journal entries, tax liability,
    /// bills.
    ///
    /// All-or-nothing by nature. A financial statement is a
    /// company-wide aggregate with no owner to narrow by — there is no
    /// such thing as "my share of the balance sheet" — so the only
    /// meaningful question is whether this caller may see the
    /// company's finances at all.
    pub fn ledger() -> Self {
        Self::new("ledger")
    }

    /// Closing an accounting period (`POST /api/ledger/periods/{id}/lock`)
    /// is Close, and reopening one (`/unlock`) is Update (backlog
    /// 25a4f7f9, 2026-09-28: both doors asked for nothing past the
    /// `ledger` READ grant, so every finance reader could freeze a month
    /// or reopen one). Two actions so a tenant can let one role close
    /// months while reopening — which lets a closed month's history be
    /// rewritten — stays with another. Not a shipped resource, so the
    /// read-only roles inherit none of it; the deploy superuser holds both
    /// in `default_rules`, and tenants grant their finance leads. Creating
    /// a fiscal year (`POST /api/ledger/periods`) is Create here too
    /// (backlog 34f0a954).
    pub fn ledger_period() -> Self {
        Self::new("ledger-period")
    }

    /// Identity rows — the `subjects` table, across every kind.
    ///
    /// Coarser than the per-kind resources (`account`, `employee`,
    /// `asset`) on purpose: those govern a Subject's *detail*, this
    /// governs whether you may enumerate identity at all. A surface
    /// that lists Subjects of mixed kinds has no single per-kind
    /// resource to ask about, and asking none was the previous
    /// answer.
    pub fn subject() -> Self {
        Self::new("subject")
    }

    pub fn step_plugin() -> Self {
        Self::new("step-plugin")
    }

    /// Starting a step FOR someone else: a claim through the claim door
    /// that names a holder other than the caller (design 611fbffd,
    /// answered 2026-09-26). The step's own declared executor needs no
    /// grant; anyone else needs Update on this. Deliberately not a
    /// shipped resource — the read-only roles would inherit it — so the
    /// deploy superuser holds it in `default_rules` and a tenant grants
    /// its dispatch leads as policy rows.
    pub fn step_assign() -> Self {
        Self::new("step-assign")
    }

    /// Writing the dispatcher's rule registry: a draft is Create, making
    /// it live is Publish, taking one out of service is Retire (backlog
    /// 847af5c7, 2026-09-27: the three `boss-dispatcher` doors took no
    /// caller, and a rule drives side effects — spawns, ops-requests,
    /// converges). Deliberately not a shipped resource, so no read-only
    /// role inherits it; the deploy superuser holds it in `default_rules`.
    pub fn dispatcher_rule() -> Self {
        Self::new("dispatcher-rule")
    }

    /// The resource-pool registry's live door (backlog f399458f): read a
    /// lineage, publish a version, retire the active one. A pool amount
    /// is how much work the factory admits at once, so by default it is
    /// the deploy superuser's, held in `default_rules`. Not shipped: the
    /// host pools name the estate's machines, which the read-only roles
    /// are granted by name (`estate`), never by inheritance.
    pub fn pool() -> Self {
        Self::new("pool")
    }

    /// Four fields of each active pool and nothing else: its name, the
    /// active version, its status and the models it lists, which is what
    /// a recorded car probe needs (backlog 32258e45, design 5c5a76a2).
    /// Read on [`Resource::pool`] opens the whole rows, billing included,
    /// and every pool's history. Not shipped and in no default rule: a
    /// person grants one named reader a user override.
    pub fn pool_active() -> Self {
        Self::new("pool-active")
    }

    /// Writing the SubjectKind registry — today its one write, a kind's
    /// metadata merge, which is Update (backlog abc2e9d5, 2026-09-28:
    /// until then the registry had no write door, so a migration UPDATE
    /// with no event was the only way to set a kind's `module`). Not a
    /// shipped resource, for the dispatcher-rule reason; the deploy
    /// superuser holds it in `default_rules`.
    pub fn subject_kind() -> Self {
        Self::new("subject-kind")
    }

    /// Writing the Class registry: declaring rows (`POST
    /// /api/classes/batch`) is Create, editing one is Update, withdrawing
    /// one is Retire (backlog 553cf479, 2026-09-28: the three doors
    /// checked the caller's access tier and never asked policy, so no
    /// rule could narrow or widen who edits a taxonomy). Not a shipped
    /// resource, for the dispatcher-rule reason; the deploy superuser
    /// holds it in `default_rules`, and reads of the registry ask no one.
    pub fn class() -> Self {
        Self::new("class")
    }

    /// Writing the Locations registry — today its one write, the
    /// declaration batch (`POST /api/locations/batch`), which is Create
    /// (backlog 59deda40, 2026-09-28: the door checked the caller's
    /// access tier and never asked policy, the classes doors' shape
    /// before 553cf479). Not a shipped resource, for the dispatcher-rule
    /// reason; the deploy superuser holds it in `default_rules`, and
    /// reads of the registry ask no one.
    pub fn location() -> Self {
        Self::new("location")
    }

    /// Writing the business-calendar registry (`POST
    /// /api/calendar/business-calendars/batch`): declaring a code the
    /// registry does not hold is Create, and `?mode=take` — which
    /// replaces a held code's closed set wholesale — is Update (backlog
    /// 59deda40). A reservation on a calendar is `schedule`, not this.
    /// Not shipped; the deploy superuser holds it in `default_rules`.
    pub fn business_calendar() -> Self {
        Self::new("business-calendar")
    }

    /// Writing the chart of accounts (`POST /api/ledger/accounts/batch`,
    /// Create; backlog 59deda40). Neither `account` — a customer
    /// Subject, which tenants grant to their sales roles — nor `ledger`,
    /// the finance READ surface every finance role holds: declaring a GL
    /// account is the operating model's machinery. Not shipped; the
    /// deploy superuser holds it in `default_rules`.
    pub fn ledger_account() -> Self {
        Self::new("ledger-account")
    }

    /// Writing the tenant's tax regime — its filing kinds and sales-tax
    /// rates, one door (`POST /api/ledger/tax/batch`, Create; backlog
    /// 59deda40). Named for the regime rather than for rates alone,
    /// because the door writes both tables. Not shipped; the deploy
    /// superuser holds it in `default_rules`.
    pub fn tax_regime() -> Self {
        Self::new("tax-regime")
    }

    /// Publishing the ledger's posting and projection rules (`POST
    /// /api/ledger/posting-rules/batch` and `/fact-projection-rules/batch`,
    /// Create; backlog 432f0eb4). Not `ledger`, the grant a tenant gives
    /// its finance leads to post and settle: the posting path takes the
    /// newest version of a fact kind's rule, so publishing one rewrites
    /// how every later fact posts. Not shipped; the deploy superuser
    /// holds it in `default_rules`.
    pub fn posting_rule() -> Self {
        Self::new("posting-rule")
    }

    // ---- Module-tier shorthands ------------------------------------
    // Helpers stay in core for call-site ergonomics; the tier-purity
    // property is that `Resource::new("specimen")` works for anything
    // else without a core change.
    pub fn account() -> Self {
        Self::new("account")
    }
    /// A DTC buyer — a `customer` Subject in boss-customers: a name, an
    /// email and a phone (backlog cda177ef, 2026-11-19: the list
    /// `/api/customers` and the row `/api/customers/{id}` asked nobody,
    /// so a Basic guest read every buyer's contact details). Not `account`,
    /// the B2B relationship a tenant's sales roles hold by account team:
    /// a buyer has no account team, team or department, so its read is
    /// all-or-nothing. Shipped, so the deploy superuser and the
    /// read-only auditor read it, and the `visitor` does not.
    pub fn customer() -> Self {
        Self::new("customer")
    }
    pub fn employee() -> Self {
        Self::new("employee")
    }
    /// An employee's pay — the fields on an `employee` row that the
    /// `employee` grant does NOT carry (backlog c7484d0e, 2026-09-23:
    /// every roster read had handed every salary to any signed-in
    /// viewer). Deliberately not a shipped resource: the read-only
    /// roles inherit Read on those, and one of them is the anonymous
    /// visitor. Granted per role as policy rows.
    pub fn compensation() -> Self {
        Self::new("compensation")
    }
    /// An employee's schedule — their availability, assignments, shift
    /// patterns and week-grid row (backlog a621d091, 2026-09-25: every
    /// scheduling read answered any session and any headerless
    /// caller). An employee reads their own without a grant; this
    /// resource is what anyone else needs, in a scope that covers them.
    /// Not a shipped resource, for the reason `compensation` is not:
    /// the read-only roles would inherit it, and one of them is the
    /// anonymous visitor. Granted per role as policy rows.
    pub fn schedule() -> Self {
        Self::new("schedule")
    }
    pub fn invoice() -> Self {
        Self::new("invoice")
    }
    pub fn agreement() -> Self {
        Self::new("agreement")
    }
    pub fn asset() -> Self {
        Self::new("asset")
    }
    pub fn shipment() -> Self {
        Self::new("shipment")
    }
    pub fn part() -> Self {
        Self::new("part")
    }
    pub fn purchase_order() -> Self {
        Self::new("purchase-order")
    }
}

impl std::fmt::Display for Resource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for Resource {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(s.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Scope — the filter applied by a rule. v1 has six variants (per D1).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    /// Never allowed.
    None,
    /// Rows the caller owns directly (owner_id match).
    #[serde(rename = "self")]
    Self_,
    /// Accounts on the caller's account team, and rows whose subject
    /// references one of those accounts (per D2: multi-rep).
    Territory,
    /// Rows whose owner is the caller OR one of the caller's direct reports.
    Team,
    /// Rows scoped to the named department (per D3).
    Department(String),
    /// No restriction.
    All,
}

impl Scope {
    /// Serialize to the DB `scope` column format.
    /// 'none' | 'self' | 'territory' | 'team' | '`department:<name>`' | 'all'
    pub fn to_db_string(&self) -> String {
        match self {
            Self::None => "none".to_string(),
            Self::Self_ => "self".to_string(),
            Self::Territory => "territory".to_string(),
            Self::Team => "team".to_string(),
            Self::Department(d) => format!("department:{d}"),
            Self::All => "all".to_string(),
        }
    }

    pub fn from_db_string(s: &str) -> Result<Self, String> {
        match s {
            "none" => Ok(Self::None),
            "self" => Ok(Self::Self_),
            "territory" => Ok(Self::Territory),
            "team" => Ok(Self::Team),
            "all" => Ok(Self::All),
            other if other.starts_with("department:") => {
                Ok(Self::Department(other[11..].to_string()))
            }
            other => Err(format!("unknown scope: {other}")),
        }
    }

    /// True when every grant of `other` is also a grant of `self`, as
    /// SHAPES. A scope is relative to whoever holds it — a granter's
    /// `team` is its own reports, a grantee's is theirs — so this cannot
    /// compare rows; it compares breadth. `all` contains everything,
    /// every scope contains `none` and itself, and `team` (owner is
    /// the holder or a direct report) contains `self`. `territory` and
    /// a department are otherwise incomparable, so neither contains the
    /// other. Used to refuse a grant beyond what the granter holds
    /// (backlog b8e75382).
    pub fn contains(&self, other: &Scope) -> bool {
        match (self, other) {
            (Self::All, _) | (_, Self::None) => true,
            (Self::Team, Self::Self_) => true,
            (a, b) => a == b,
        }
    }
}

/// The id every rule is stored and looked up under. The engine finds a
/// rule ONLY by this id, so a row whose id is not derived from its own
/// role, resource and action would be displayed as one grant and
/// enforced as another (backlog b8e75382, F2). One function, so the
/// constructor, the engine and the write door's check cannot disagree.
pub fn rule_id(role: &str, resource: &Resource, action: Action) -> String {
    format!("{}:{}:{}", role, resource.as_str(), action.as_str())
}

/// The separator [`rule_id`] joins with. A resource may carry one
/// (`step-signoff:<role>`), so a role that carries one derives the id of
/// a different grant — role `reviewer:step-signoff` on `x` and role
/// `reviewer` on `step-signoff:x` are one id — and a write carrying it
/// is refused (backlog b8e75382, S1 of the hold review of car a8becd52).
pub const RULE_ID_SEPARATOR: char = ':';

/// A role a rule id can be derived from without ambiguity.
pub fn refuse_ambiguous_role(role: &str) -> Result<(), String> {
    if role.contains(RULE_ID_SEPARATOR) {
        return Err(format!(
            "role {role} carries '{RULE_ID_SEPARATOR}', the separator a rule id joins role, \
             resource and action with, so its id would name a different grant; a role never \
             carries one"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Rule — one (role, resource, action) → scope binding.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRule {
    /// `role:resource:action`.
    pub id: String,
    pub role: String,
    pub resource: Resource,
    pub action: Action,
    pub scope: Scope,
    pub active: bool,
}

impl PolicyRule {
    pub fn new(role: impl Into<String>, resource: Resource, action: Action, scope: Scope) -> Self {
        let role = role.into();
        let id = rule_id(&role, &resource, action);
        Self {
            id,
            role,
            resource,
            action,
            scope,
            active: true,
        }
    }
}

// ---------------------------------------------------------------------------
// User override — per-user exception to the role rule. Delegation,
// coverage, temporary elevation.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserOverride {
    pub id: String,
    pub user_id: String,
    pub resource: Resource,
    pub action: Action,
    pub scope: Scope,
    pub reason: String,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl UserOverride {
    pub fn is_active_at(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        self.expires_at.is_none_or(|exp| exp > now)
    }
}

// ---------------------------------------------------------------------------
// User context passed into every policy check.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct User {
    pub id: String,
    pub role: String,
    #[serde(default = "default_tier")]
    pub access_tier: AccessTier,
    /// Accounts on the user's account team (per D2). Pre-computed at
    /// session start and refreshed every few minutes.
    #[serde(default)]
    pub territory_account_ids: Vec<String>,
    /// Employees reporting to this user. Pre-computed at session start.
    #[serde(default)]
    pub direct_report_ids: Vec<String>,
    #[serde(default)]
    pub department: Option<String>,
}

impl User {
    /// The id [`crate::CurrentUser`] gives a request that carried no
    /// `x-boss-user` header at all.
    pub const ANONYMOUS_ID: &'static str = boss_core::roles::ANONYMOUS_USER_ID;

    /// The role [`crate::CurrentUser`] gives that request. Named once
    /// so a door can refuse it by name rather than by spelling it
    /// (backlog e84de48e: two doors admitted it by spelling it).
    pub const ANONYMOUS_ROLE: &'static str = boss_core::roles::GUEST_ROLE;

    /// The caller a request with no identity header is: nobody, at
    /// user tier. No door trusts it (David, 2026-09-25: "Agreed on
    /// not trusting requests without the identity header"); a policy
    /// rule may still grant the `guest` role something explicitly, as
    /// the defaults grant it a workflow read.
    pub fn anonymous() -> User {
        User {
            id: Self::ANONYMOUS_ID.to_string(),
            role: Self::ANONYMOUS_ROLE.to_string(),
            access_tier: AccessTier::User,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        }
    }

    /// The identity a service presents when it asks policy on its own
    /// account: `automation:<service>` (its `boss-ports` name, the one
    /// `machine_gate::mount` takes), at operator tier — the shape the
    /// dispatcher, the escalation router and the gateway's own writes
    /// already sign with. [`crate::ReqwestPolicyClient`] sends it as
    /// `x-boss-user` on every `/check` (backlog b8e75382 F7 / e84de48e):
    /// until 2026-09-29 it sent none, so the policy service could not tell
    /// a service asking about the person in front of it from a stranger
    /// on its port asking about anyone. The policy service judges it on
    /// its signed arm, which admits a holder of Read on `policy-rule` at
    /// scope all — hence `platform-admin`.
    pub fn service(service: &str) -> User {
        User {
            id: format!("automation:{service}"),
            role: boss_core::roles::PLATFORM_ADMIN_ROLE.to_string(),
            access_tier: AccessTier::Operator,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: Some("platform".to_string()),
        }
    }

    /// Whether this caller presents a service's identity — the
    /// `automation:` id [`User::service`] makes. ASSERTED, not proven:
    /// behind the gateway (which replaces `x-boss-user` from the session)
    /// nothing verifies it until the machine token enforces, so a door
    /// may use it to decide how to ANSWER, never to grant.
    pub fn is_service(&self) -> bool {
        self.id.starts_with("automation:")
    }

    /// Whether this is the [`User::anonymous`] caller — or one whose
    /// header claims its role, which is no more of an identity.
    pub fn is_anonymous(&self) -> bool {
        self.role == Self::ANONYMOUS_ROLE
    }

    /// The ambient [`ActorId`](boss_core::actor::ActorId) this request
    /// acts as — used by the request-context middleware as the default
    /// actor for any event a handler emits without naming one. Keyed on
    /// `id`, not `role` (a `system-sim` role with a real employee id is
    /// still a human; the role only marks the event simulated).
    ///
    /// Returns `None` for an anonymous request (no `x-boss-user`); the
    /// emit then falls back to the emitting service's own automation
    /// identity. There is no `"system"` actor — every automated id maps
    /// to a named `Automation`.
    ///
    /// The legacy automation spellings below are checked BEFORE
    /// delegating to `ActorId::from_str`, because they are
    /// colon-bearing ids that predate the agent wire form:
    /// `rule:bill-approve` is a firing dispatch rule, not a `rule`-mode
    /// agent. Everything left over goes through the type's own parse,
    /// which sorts `<mode>:<model>` agents from bare employee ids.
    pub fn ambient_actor(&self) -> Option<boss_core::actor::ActorId> {
        use boss_core::actor::ActorId;
        let id = self.id.as_str();
        if id == Self::ANONYMOUS_ID {
            return None;
        }
        if let Some(slug) = automation_slug(id) {
            return Some(ActorId::Automation(slug.to_string()));
        }
        // `<mode>:<model>` → Agent; anything else → Human. Infallible.
        id.parse().ok()
    }
}

/// The automation slug a wire id names, or `None` for an id that is not
/// an automation's. ONE definition of the wire spellings, read by
/// [`User::ambient_actor`] (who the audit log says acted) and by the
/// role resolver (`role_reader`, whose row answers for the caller) — so
/// a write is judged under the same identity it is recorded under
/// (backlog ddf0773e: the resolver compared the wire spelling
/// `rule:<name>` to rows keyed by the recorded one and found none).
///
///   automation:<slug> → <slug>           (already typed)
///   rule:<name>       → rule:<name>      (the firing rule)
///   system:<proc>     → <proc>           (e.g. dispatcher)
///   system            → platform         (legacy catch-all)
///   *-sim / *-runner  → <id>
pub fn automation_slug(id: &str) -> Option<&str> {
    if let Some(slug) = id.strip_prefix("automation:") {
        return Some(slug);
    }
    if id == "system"
        || id.starts_with("rule:")
        || id.starts_with("system:")
        || id.ends_with("-sim")
        || id.ends_with("-runner")
    {
        let slug = id.strip_prefix("system:").unwrap_or(id);
        return Some(if slug == "system" { "platform" } else { slug });
    }
    None
}

fn default_tier() -> AccessTier {
    AccessTier::User
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccessTier {
    User,
    Operator,
    Auditor,
}

// ---------------------------------------------------------------------------
// Decision — what the engine returns.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "kebab-case")]
pub enum Decision {
    Allow { scope: Scope },
    Deny { reason: String },
}

impl Decision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow { .. })
    }
}

// ---------------------------------------------------------------------------
// Predicate — resource-agnostic intent produced by scope_predicate.
// Each repository adapter translates this into its own WHERE clause.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Predicate {
    /// Scope::All → always true.
    Unrestricted,
    /// Scope::None → always false; caller should short-circuit.
    None,
    /// Scope::Self_ → WHERE owner_id = $1.
    OwnerIs { user_id: String },
    /// Scope::Territory → WHERE account_id IN (...) (or resource-
    /// specific join for subjects).
    AccountIn { account_ids: Vec<String> },
    /// Scope::Team → WHERE owner_id IN (self + direct reports).
    OwnerIn { user_ids: Vec<String> },
    /// Scope::Department(d) → resource-specific department filter.
    DepartmentIs { department: String },
}

impl Predicate {
    pub fn is_unrestricted(&self) -> bool {
        matches!(self, Self::Unrestricted)
    }

    /// Collapse this predicate to an **owner allow-list** for a
    /// surface whose only narrowing column is `owner_id`.
    ///
    /// `None` means unrestricted; `Some(list)` means "owner must be
    /// in this list", and an empty list therefore means nothing
    /// matches. That asymmetry is the trap this method exists to
    /// stop being retyped: `None` reads like "no access" and means
    /// the opposite, so every copy of the translation is a chance to
    /// turn a denial into full access.
    ///
    /// `AccountIn` narrows by a Subject rather than an owner and so
    /// cannot be expressed here; it collapses to deny rather than
    /// widening to allow. `DepartmentIs` is all-or-nothing on whether
    /// the caller is in that department, since these surfaces carry
    /// no department column.
    ///
    /// boss-search and boss-views had byte-identical copies of this,
    /// differing only in the wrapper type they returned. jobs-api
    /// keeps its own translation: it maps `AccountIn` onto a real
    /// subject join, so it genuinely does more than this.
    pub fn owner_allow_list(&self, user: &User) -> Option<Vec<String>> {
        match self {
            Self::Unrestricted => Option::None,
            Self::None => Some(Vec::new()),
            Self::OwnerIs { user_id } => Some(vec![user_id.clone()]),
            Self::OwnerIn { user_ids } => Some(user_ids.clone()),
            Self::DepartmentIs { department } => {
                if user.department.as_deref() == Some(department.as_str()) {
                    Option::None
                } else {
                    Some(Vec::new())
                }
            }
            Self::AccountIn { .. } => Some(Vec::new()),
        }
    }

    pub fn matches_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

#[cfg(test)]
mod owner_allow_list_tests {
    use super::*;

    fn user(id: &str, department: Option<&str>) -> User {
        User {
            id: id.to_string(),
            role: "r".to_string(),
            access_tier: AccessTier::User,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: department.map(str::to_string),
        }
    }

    #[test]
    fn unrestricted_is_none_and_deny_is_empty_not_the_other_way_round() {
        // The whole reason this lives in one place.
        let u = user("emp-1", None);
        assert_eq!(Predicate::Unrestricted.owner_allow_list(&u), None);
        assert_eq!(Predicate::None.owner_allow_list(&u), Some(vec![]));
    }

    #[test]
    fn owner_predicates_become_the_allow_list() {
        let u = user("emp-1", None);
        assert_eq!(
            Predicate::OwnerIs {
                user_id: "emp-1".into()
            }
            .owner_allow_list(&u),
            Some(vec!["emp-1".to_string()])
        );
        assert_eq!(
            Predicate::OwnerIn {
                user_ids: vec!["a".into(), "b".into()]
            }
            .owner_allow_list(&u),
            Some(vec!["a".to_string(), "b".to_string()])
        );
    }

    #[test]
    fn department_is_all_or_nothing_on_membership() {
        let inside = user("emp-1", Some("brewhouse"));
        let outside = user("emp-2", Some("sales"));
        let p = Predicate::DepartmentIs {
            department: "brewhouse".into(),
        };
        assert_eq!(p.owner_allow_list(&inside), None, "in the department → all");
        assert_eq!(p.owner_allow_list(&outside), Some(vec![]));
        // No department at all is not membership.
        assert_eq!(p.owner_allow_list(&user("emp-3", None)), Some(vec![]));
    }

    #[test]
    fn account_scope_collapses_to_deny_never_to_allow() {
        // It narrows by Subject, which these surfaces cannot express.
        // Widening would hand an account-scoped caller everything.
        let u = user("emp-1", None);
        assert_eq!(
            Predicate::AccountIn {
                account_ids: vec!["acc-1".into()]
            }
            .owner_allow_list(&u),
            Some(vec![])
        );
    }
}

#[cfg(test)]
mod ambient_actor_tests {
    use super::*;
    use boss_core::actor::ActorId;

    fn user(id: &str) -> User {
        User {
            id: id.to_string(),
            role: "r".to_string(),
            access_tier: AccessTier::User,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        }
    }

    /// An agent session authenticates as `<mode>:<model>`. It must
    /// land on the Agent arm — not Human, which is what made 104 step
    /// assignments read as an unknown employee.
    #[test]
    fn an_agent_session_is_an_agent_not_a_human() {
        for id in ["claude:fable", "claude:opus-5"] {
            let a = user(id).ambient_actor().unwrap();
            assert_eq!(a.to_string(), id);
            assert!(a.is_agent(), "{id} should be an agent");
            assert!(!a.is_human(), "{id} must not count as staff");
        }
    }

    /// The pre-existing automation shapes keep winning over the agent
    /// colon-split — `rule:<name>` is a firing rule, not a `rule`-mode
    /// agent, and this ordering is the reason it stays that way.
    #[test]
    fn automation_shapes_still_beat_the_agent_split() {
        let cases = [
            ("automation:dispatcher", "automation:dispatcher"),
            ("rule:bill-approve", "automation:rule:bill-approve"),
            ("system:dispatcher", "automation:dispatcher"),
            ("system", "automation:platform"),
            ("brewery-sim", "automation:brewery-sim"),
        ];
        for (id, want) in cases {
            let a = user(id).ambient_actor().unwrap();
            assert_eq!(a.to_string(), want, "for x-boss-user id {id}");
            assert!(!a.is_agent(), "{id} is an automation, not an agent");
        }
    }

    #[test]
    fn a_plain_employee_id_is_still_human_and_anonymous_is_still_none() {
        assert_eq!(
            user("emp-032").ambient_actor(),
            Some(ActorId::human("emp-032"))
        );
        assert_eq!(user("anonymous").ambient_actor(), None);
    }
}

#[cfg(test)]
mod grant_shape_tests {
    use super::*;

    /// Backlog b8e75382 (rule 1): a granter may hand out only what it
    /// holds, compared as breadth because a scope is relative to its
    /// holder.
    #[test]
    fn a_scope_contains_itself_and_narrower_shapes_only() {
        let dept = Scope::Department("service".into());
        for s in [
            Scope::None,
            Scope::Self_,
            Scope::Territory,
            Scope::Team,
            dept.clone(),
            Scope::All,
        ] {
            assert!(Scope::All.contains(&s), "all contains {s:?}");
            assert!(s.contains(&s), "{s:?} contains itself");
            assert!(s.contains(&Scope::None), "{s:?} contains none");
        }
        assert!(Scope::Team.contains(&Scope::Self_));
        assert!(!Scope::Self_.contains(&Scope::Team));
        assert!(!Scope::Team.contains(&Scope::All));
        assert!(!Scope::None.contains(&Scope::Self_));
        assert!(!Scope::Territory.contains(&Scope::Self_));
        assert!(!dept.contains(&Scope::Department("finance".into())));
        assert!(!dept.contains(&Scope::Team));
    }

    /// The id the engine looks a rule up by is the one the constructor
    /// writes.
    #[test]
    fn a_rule_is_stored_under_the_id_the_engine_asks_for() {
        let r = PolicyRule::new("reviewer", Resource::job(), Action::SignOff, Scope::Self_);
        assert_eq!(r.id, "reviewer:job:sign-off");
        assert_eq!(r.id, rule_id(&r.role, &r.resource, r.action));
    }
}
