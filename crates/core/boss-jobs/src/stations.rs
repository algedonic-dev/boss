//! Station registry — Q1–Q4 ratified 2026-08-13, folded into docs/architecture-decisions.md; tree: station-tree.md.
//!
//! A **station** is an abstract priority queue that routes or holds
//! job-packet traffic until there is bandwidth or capability to
//! handle the packet. Everything about a station is registry data —
//! never a code path. Membership is DERIVED: the row's `predicate`
//! is evaluated over open Jobs at read time (see
//! [`crate::station_queue`]); there is no mutable current-station
//! field on the packet.
//!
//! Shape mirrors `StepPluginRegistry` / `WorkflowRegistry`:
//! append-only versioning + a status lifecycle (draft → active →
//! retired), a partial unique index enforcing at most one active row
//! per name, and every write recording its event atomically with the
//! row (the workflow-registry-events posture).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::registry::WorkflowStatus;
use crate::station_queue::{DisciplineKey, StationPredicate, default_discipline};
use crate::station_routes::{PreparedRoutingPublication, StationRouteSet};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// The ratified station taxonomy (the station registry, and since 2026-11-03
/// the factory taxonomy's M2; now docs/design/factory-taxonomy-v2.md): all
/// rows, one registry. The variants are the spec's own closed
/// vocabulary — which flavors of queue exist — not a tenant-extensible
/// taxonomy (those go through the Class registry).
///
/// TWO FAMILIES. `actor`, `group` and `constraint` are the taxonomy's
/// GENERIC station, sorted by who serves it; `equipment` is a station
/// that is shared process equipment, operated by an automaton, whose
/// capacity is its `bays`. The fourth kind, `batch`, was DELETED (item 0a78f8f8,
/// design 4348b857 Q1, decided 2026-11-02): a batch station is an
/// equipment station whose automaton's program is a cadence, so the
/// loading dock became equipment and the review queues that also said
/// `batch` were always a group's. A row still spelling `batch` is
/// refused at every door — the viability lint at every publish, the
/// stored column's CHECK and its parse — and survives only as
/// [`StationKind::RetiredBatch`], the log's own spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StationKind {
    /// Every executor has one — the personal queue (My Day rendered).
    Actor,
    /// Served by a set of actors: departments, teams.
    Group,
    /// Membership defined by capability predicates (skills,
    /// authority, sign-off rights), not an enumerated roster.
    Constraint,
    /// Shared process equipment (the gates, the dock): operated by ONE
    /// automaton the row names, shared by many protocols, and bounded
    /// by the `bays` the row declares — the non-fungible constraint on
    /// top of the pools. Both are required on this kind and refused on
    /// every other ([`crate::station_lint`]).
    Equipment,
    /// NOT A KIND A ROW MAY HAVE: the deleted `batch`, as the record
    /// spelled it before item 0a78f8f8, kept so the record still reads
    /// and still hashes. Every station publication of the dock, the
    /// review queues and repair before 2026-11-03 says `batch`, and so
    /// does every move-diagnosis receipt the log keeps (its
    /// `inputs.stations`; the model that wrote them was retired with
    /// the correction ledger, backlog a9c424ee) — read as any other
    /// kind it would re-serialize differently and no longer hash as
    /// recorded. So the spelling round-trips here and nowhere else:
    /// the viability lint refuses it at every publish (seed bundle,
    /// authoring door, `publish_declared`), the stored column's CHECK
    /// refuses it, and [`std::str::FromStr`] — the stored row's parse —
    /// does not know it.
    #[serde(rename = "batch")]
    RetiredBatch,
}

impl StationKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Actor => "actor",
            Self::Group => "group",
            Self::Constraint => "constraint",
            Self::Equipment => "equipment",
            Self::RetiredBatch => "batch",
        }
    }
}

impl std::str::FromStr for StationKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "actor" => Ok(Self::Actor),
            "group" => Ok(Self::Group),
            "constraint" => Ok(Self::Constraint),
            "equipment" => Ok(Self::Equipment),
            other => Err(format!("unknown station kind: {other}")),
        }
    }
}

/// The equipment station whose bays ARE the gate capacity — `boss
/// gate`'s bound, the resident supervisor's, and the slots the yard
/// draws. Declared at `infra/platform/stations/gates.toml`.
///
/// ONE HOME FOR THE NUMBER (CLAUDE.md §9a, item 0a78f8f8). Until this
/// car the capacity was `gate_max_concurrent` on the train-conductor
/// delivery policy; that column is dropped and every reader takes the
/// gates row's `bays` instead.
pub const GATES_STATION: &str = "gates";

/// The gate capacity a reader uses when the gates row cannot be read —
/// a dark registry must not stop a gate, so `boss gate` and the yard
/// fall back here. It is a fallback, not a copy: the pin
/// `the_compiled_gate_bays_are_the_gates_rows` (boss-jobs,
/// tests/platform_stations_bundle.rs) holds it equal to the gates row's
/// `bays` as the seed loader derives them — the sum of `gates.toml`'s
/// `gate_hosts` bays, which the row no longer types (design f0a10a23
/// D1) — and it is the ONE compiled fallback — the yard's and the
/// CLI's were two constants held equal across crates until this car
/// (`2` from delivery policy v11, backlog 9a460e74: two bays delivered
/// 2.62 gates/h on the saturated Kingston gate drive, three occupied
/// throughout 2.38; `3` since gates v4, backlog a082371d, design
/// 121f44a1 D2: the Micron 7400 that replaced it left a gate CPU-bound;
/// `4` since gates v11, design f0a10a23 car 5: w-4's one bay beside
/// w-1's three; `5` since gates v16, backlog c5bb354b: w-4 runs two).
pub const COMPILED_GATE_BAYS: i32 = 5;

/// The longest station name a claim may record, in bytes (backlog
/// 6cd25f86).
///
/// ONE BOUND, read by the publish gate ([`crate::station_lint`]) and by
/// the claims history's fold. The fold alone held it, as a literal, so a
/// row past it published, a claim there recorded the name whole, and that
/// one immutable fact stopped the projection.
pub const STATION_NAME_MAX_BYTES: usize = 256;

/// Whether the claims history can record a claim standing at a station of
/// this name: not blank, and within [`STATION_NAME_MAX_BYTES`].
pub fn claimable_station_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= STATION_NAME_MAX_BYTES
}

/// Who may claim a packet FROM this station — role slugs, and since
/// design c87fb59b car 3 the rate-card models an agent must run.
/// Checked at the claim CAS when the claim names its station. Absent =
/// any actor may claim.
///
/// THE ROLES ARE WHATEVER THE STEP'S SELECTOR SPELLS, and that is two
/// vocabularies, not one (backlog 4b103f0f). A projected row copies
/// the step's `authority_role`, which may be a PLATFORM role
/// (`platform-admin`, what a request asserts about itself) or a Class
/// code under `(employee, role)` (`engineering-agent`, what the roster
/// and the agents registry hold). The claim door therefore judges a
/// claimant over EVERY role spelling the record holds for it rather
/// than the one the request carries — see [`Self::admits_roles`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StationCapability {
    #[serde(default)]
    pub roles: Vec<String>,
    /// The models an AGENT claimant must run one of, as
    /// `agent_rate_card` spells them (`opus-5[1m]`). Written by the
    /// `(role, model)` projection (`station_projection::agent_stations`)
    /// so a station stands for "a `platform-admin`-role agent on
    /// opus-5[1m]"; an agents-registry row serves the station when its
    /// `default_model` is one of these. Empty gates no agent out, and
    /// a person — who runs no model — is gated by `roles` alone.
    /// Skipped on the wire when empty so every roles-only row the
    /// registry already holds reads back unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
}

impl StationCapability {
    /// Whether an actor holding `role` may claim from this station.
    /// An empty roles list gates nobody out (a declared-but-empty
    /// capability is a vacuous constraint, not a lockout).
    pub fn allows_role(&self, role: &str) -> bool {
        self.admits_roles(&[role])
    }

    /// Whether an actor may claim, judged over EVERY role the record
    /// holds for it: the one its request asserts, plus — for a
    /// registered agent — the Class code its `agents` row declares.
    ///
    /// ONE DECISION, TWO VOCABULARIES (backlog 4b103f0f). The roster
    /// the dispatcher nominates from reads `agents.role`, and a step
    /// addressed `audience = { role = X }` resolves to every HOLDER of
    /// X, agents included (migration 20260918022311). The claim door
    /// used to compare only `user.role`, which every named CLI caller
    /// carries as `platform-admin` — so an agent routed by the role it
    /// HOLDS was refused at the door by the role it ASSERTS, and the
    /// registry's `role` was read by nothing at the claim. Asking over
    /// both spellings is what reconciles them; an empty roles list
    /// still gates nobody out (a declared-but-empty capability is a
    /// vacuous constraint, not a lockout).
    pub fn admits_roles(&self, roles: &[&str]) -> bool {
        self.roles.is_empty()
            || roles
                .iter()
                .any(|held| self.roles.iter().any(|r| r == held))
    }

    /// Whether an actor that runs `models` (an agent's `default_model`;
    /// empty for a person) may claim from this station. Empty on
    /// either side gates nobody out: no models declared is a roles-only
    /// station, and no models run is not an agent.
    pub fn allows_model(&self, models: &[String]) -> bool {
        self.models.is_empty()
            || models.is_empty()
            || models.iter().any(|m| self.models.contains(m))
    }
}

/// The page context a surface needs to render this station whole.
///
/// The row declares it, the queue envelope echoes it, and the lens
/// renders whatever the row says with no frontend change — a page's
/// header and which supplementary panels it carries — so a surface
/// that already holds the queue holds everything it needs to draw
/// itself.
///
/// What it deliberately is NOT: the panels' *data*. A panel key names
/// a renderer the surface already has (the `step_plugins` idiom: the
/// row names the bundle, the bundle knows its own source). Putting
/// fetch URLs in the registry would let a row point a browser
/// anywhere, and putting the panel *contents* here would make
/// `boss-jobs` a client of every service a page reads from. A panel
/// fetches its own data; the station registry carries the queue and
/// how it is framed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StationLens {
    /// Small type above the title (`System Model · Design review`).
    /// Optional: not every page sits under a section.
    #[serde(default)]
    pub eyebrow: Option<String>,
    /// The page's heading. The one required field — a lens with no
    /// title is a page with no name, and falling back to the
    /// station's `title` would silently publish an operator-facing
    /// heading that was written as a registry label.
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    /// Supplementary panels this page carries, in render order, named
    /// by renderer key. Plain strings for the same reason
    /// `DisciplineKey`s are: the surface renders the vocabulary the
    /// registry declares, and a key it does not know is skipped
    /// rather than crashing the page. Empty (the default) = the queue
    /// is the whole page.
    #[serde(default)]
    pub panels: Vec<String>,
    /// Whether the queue envelope should carry each member's STEPS.
    ///
    /// Off by default and deliberately opt-in per station: it costs one
    /// `list_steps` per member, and most lenses render a row from the
    /// Job alone. A lens that places packets at the stop they have
    /// reached cannot — "where is this one" is a fact about its steps,
    /// and without them the surface either guesses or degrades to a
    /// list, which is what it was trying to stop being.
    ///
    /// Declared here rather than inferred from the predicate because
    /// the predicate answers who is IN the queue; this answers what the
    /// reader needs in order to draw it.
    #[serde(default)]
    pub with_steps: bool,
}

/// Optional authored grid cell; coordinates are cells, never hand-set pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorPlacement {
    pub row: u16,
    pub col: u16,
}

/// The width of every station's floor, in floor units: the floor a
/// station's children are placed on is this many units wide and
/// [`FLOOR_HEIGHT`] tall, whatever size the view draws it at (backlog
/// e3a927c3). One size for every floor, read off the Plan artboard David
/// chose the station view on (https://claude.ai/artifact/DriP1eEZq8zSxj1oTRuYs8,
/// 2026-11-19, a 1440 x 900 frame), so a placement copied off that
/// artboard is a placement here, unscaled.
pub const FLOOR_WIDTH: u32 = 1440;
/// The height of every station's floor, in floor units: see [`FLOOR_WIDTH`].
pub const FLOOR_HEIGHT: u32 = 900;

/// Where a station stands on its PARENT's floor: a box, `x`/`y` its top
/// left corner and `w`/`h` its size, in that floor's units
/// ([`FLOOR_WIDTH`] x [`FLOOR_HEIGHT`]) — backlog e3a927c3, David
/// 2026-11-19: "stations sit in 2D at FIXED positions so operators learn
/// the floor". Registry data on the row, so moving a station is a version
/// bump and never a deploy.
///
/// Optional: a station with none is laid out by the view on a fallback
/// grid, never refused. The viability lint refuses a box that is empty,
/// leaves its parent's floor, or sits on a row with no parent
/// (`station_lint::check_placement`), and the publish door and the seed
/// refuse one that overlaps an active sibling's
/// ([`validate_station_placements`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationPlacement {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl StationPlacement {
    /// The right and bottom edges, widened so a box near `u32::MAX`
    /// cannot wrap into one that looks inside the floor.
    fn far_edges(&self) -> (u64, u64) {
        (
            u64::from(self.x) + u64::from(self.w),
            u64::from(self.y) + u64::from(self.h),
        )
    }

    /// Whether the box lies wholly on a floor of [`FLOOR_WIDTH`] x
    /// [`FLOOR_HEIGHT`] units.
    pub fn inside_the_floor(&self) -> bool {
        let (right, bottom) = self.far_edges();
        right <= u64::from(FLOOR_WIDTH) && bottom <= u64::from(FLOOR_HEIGHT)
    }

    /// Whether two boxes share any area. Edges are half-open, so two
    /// boxes that only touch along a side do not overlap.
    pub fn overlaps(&self, other: &StationPlacement) -> bool {
        let (right, bottom) = self.far_edges();
        let (other_right, other_bottom) = other.far_edges();
        u64::from(self.x) < other_right
            && u64::from(other.x) < right
            && u64::from(self.y) < other_bottom
            && u64::from(other.y) < bottom
    }
}

/// The steps that RECORD what crosses a station, for a station whose
/// crossings its own predicate cannot see afterwards (backlog 11fb5155,
/// design 5704c7dc). The loading dock is the case: a car parks when its
/// `gate` step completes and leaves when a train's `collect` step does,
/// and boarding writes `train` on the car, which the dock's predicate asks
/// to be absent. So `GET /api/stations/flow` counts these two completions
/// for such a row, and its predicate for every other.
///
/// Data on the row (CLAUDE.md §9): core holds no car or train rule. Both
/// marks are declared or neither is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationFlowMarks {
    pub arrived: FlowMark,
    pub departed: FlowMark,
}

/// One crossing mark: a packet of `kind` crosses when its step `step`
/// completes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowMark {
    /// The packet kind whose step records the crossing.
    pub kind: String,
    /// That step's slug.
    pub step: String,
    /// The Job metadata list the crossing is counted over: one per entry,
    /// where one packet carries several across (a train's
    /// `boarded_jobs`). `None` = one per packet. A packet with no such key
    /// carries none yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub each: Option<String>,
    /// The outcomes a CLOSED packet of `kind` must have closed on for its
    /// crossing to stand; an open one always counts. A cancelled train's
    /// cars came back, so they did not leave. Empty = any packet counts,
    /// open or not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_outcome_in: Vec<String>,
}

impl FlowMark {
    /// Whether `job` is a packet whose crossing this mark counts.
    pub fn counts(&self, job: &boss_core::job::Job) -> bool {
        use boss_core::job::JobStatus;
        job.kind == self.kind
            && (self.closed_outcome_in.is_empty()
                || match job.status {
                    JobStatus::Open => true,
                    JobStatus::Closed => job
                        .metadata
                        .get("outcome")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|o| self.closed_outcome_in.iter().any(|named| named == o)),
                    JobStatus::Draft | JobStatus::Cancelled => false,
                })
    }

    /// How many crossings `job` carries: one, or one per entry of the list
    /// the mark names. A key that is there and is not a list is not a
    /// count of zero, and the refusal names the packet.
    pub fn crossings(&self, job: &boss_core::job::Job) -> Result<u64, String> {
        let Some(key) = &self.each else {
            return Ok(1);
        };
        match job.metadata.get(key) {
            None => Ok(0),
            Some(serde_json::Value::Array(entries)) => Ok(entries.len() as u64),
            Some(_) => Err(format!(
                "a crossing is counted per entry of `{key}`, and {} {}'s is not a list",
                self.kind, job.id
            )),
        }
    }

    /// The mark in words, as the flow row says what it counted.
    fn words(&self) -> String {
        let of = match &self.each {
            Some(key) => format!("each `{key}` entry of a {}", self.kind),
            None => format!("each {}", self.kind),
        };
        let ends = match self.closed_outcome_in.as_slice() {
            [] => String::new(),
            named => format!(", on an open packet or one closed {}", named.join(" or ")),
        };
        format!("{of} whose `{}` completed{ends}", self.step)
    }
}

impl StationFlowMarks {
    /// What a flow row counted by these marks says it was counted from.
    pub fn counted_from(&self) -> String {
        format!(
            "arrived: {}; departed: {}",
            self.arrived.words(),
            self.departed.words()
        )
    }
}

/// How long work may stand still at a station before its floor draws it
/// past its bound (backlog f54fa212): a packet waiting, a claim held, and
/// the station itself quiet while it holds work. Hours, each optional. A
/// bound the row does not declare is the nearest station's up its parents,
/// and the floor's stated default where none declares it. It colours a
/// floor; nothing is refused or moved by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StillBound {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_hours: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_hours: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<u32>,
}

/// Whether a station stands for good or is made for one claim — the two
/// modes of the ONE station of the station tree (T2 of design 4b27a65a,
/// backlog 3f58c823; handoff §2). A STANDING station is a row an operator
/// declares; an AD HOC one is instantiated under a standing parent when a
/// step needs a workspace and released with it. Nothing instantiates ad
/// hoc stations yet — resolution is T6 (baac0b65) — so the platform
/// bundle declares only standing rows; the mode is on the row so the
/// tree read can say which is which the day both exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StationMode {
    Standing,
    AdHoc,
}

impl StationMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Standing => "standing",
            Self::AdHoc => "ad-hoc",
        }
    }
}

impl std::str::FromStr for StationMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "standing" => Ok(Self::Standing),
            "ad-hoc" => Ok(Self::AdHoc),
            other => Err(format!("unknown station mode: {other}")),
        }
    }
}

/// The protected destinations named by ac03ddee D9. This classification
/// belongs to the station version, independent of the car review's area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StationTrustBoundary {
    Credentials,
    Policy,
    Money,
}

/// Memory and ephemeral storage limits a station declares to its launcher.
/// Both quantities are positive and expressed in MiB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationHostBudget {
    pub memory_mib: std::num::NonZeroU32,
    pub ephemeral_storage_mib: std::num::NonZeroU32,
}

/// A full station row. Serializes directly to the `stations` columns
/// with the same names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StationSpec {
    pub name: String,
    pub version: i32,
    pub status: WorkflowStatus,
    pub title: String,
    pub kind: StationKind,
    /// The automaton that operates an `equipment` station, as the actor
    /// id it signs with (`automation:gate-runner`) — it must parse as
    /// `ActorId::Automation`, the set an automaton executor is drawn
    /// from. Required on `equipment`, refused on every other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automaton: Option<String>,
    /// How many packets an `equipment` station serves at once — its
    /// bays (at least 1). Required on `equipment`, refused on every
    /// other kind: a generic station's bandwidth is its capability and
    /// reservations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bays: Option<i32>,
    /// The queue-membership predicate over packets — see
    /// [`StationPredicate`] for the documented JSON shape.
    pub predicate: StationPredicate,
    /// Queue ordering as data; `priority, then age` default.
    #[serde(default = "default_discipline")]
    pub discipline: Vec<DisciplineKey>,
    /// How long a *terminal* packet stays in this station's queue,
    /// counted from `closed_on`. `None` (the default, and every
    /// holding/routing station) = in-flight packets only, since a
    /// station that routes traffic has nothing to say about traffic
    /// that already left.
    ///
    /// Declared per station rather than baked into the predicate
    /// because it is a *retention* rule, not a membership rule: the
    /// predicate says which packets are this station's, the window
    /// says how long a departed one lingers on the board. Keeping it
    /// off the predicate also keeps
    /// [`StationPredicate::matches`](crate::station_queue::StationPredicate::matches)
    /// clockless.
    #[serde(default)]
    pub terminal_window_days: Option<u32>,
    /// Optional capability gate at the claim CAS.
    #[serde(default)]
    pub capability: Option<StationCapability>,
    /// Visual rollup grouping (team/department) — view-level clutter
    /// control, not a data-model claim.
    #[serde(default)]
    pub rollup_parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor: Option<FloorPlacement>,
    /// The stations a packet goes to NEXT from this one — its outbound
    /// routes, by station name (pass item 4 of design ccfe87ff, backlog
    /// 1bb8c479). Declared only where the tree shows a packet taking the
    /// route; the floor lays its stations out along them. Every name is
    /// a station some active row declares: the seed refuses any other
    /// ([`validate_station_edges`]) before it publishes a row, and the
    /// live publish door refuses it too ([`gate_publish`]), and no
    /// name appears twice: the viability lint refuses that at the seed's
    /// load and at every publish ([`crate::station_lint`]). Empty (the
    /// default) is skipped on the wire, so a row declaring none — every
    /// row before this field — serializes, hashes and reads as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<String>,
    /// THE STATION TREE (T2 of design 4b27a65a, backlog 3f58c823). Six
    /// fields, each optional and each skipped on the wire when absent, so
    /// a row declaring none — every row before this car, and every row a
    /// protocol projects — serializes, hashes and reads exactly as
    /// before, and a build that predates them reads a row that has them
    /// by skipping the keys (StationSpec denies no unknown field; the
    /// rollback pin in tests/station_tree.rs holds that).
    ///
    /// `id` is the station's stable identity: it does not change when the
    /// row is versioned, re-parented or renamed, and it is what `parent`
    /// names. A row with no `id` is outside the tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The `id` of the station this one stands in. `None` on a tree row is
    /// the ROOT, and the platform seed refuses a tree with any number of
    /// roots but one ([`crate::station_tree::validate_station_tree`]). The
    /// station's ADDRESS is derived from this chain of parents and never
    /// stored (handoff §3 rule 9: code never names an address), so
    /// re-parenting a station is this one field and a version bump.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Standing or ad hoc ([`StationMode`]). Declared by every tree row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<StationMode>,
    /// The active workflow kind that this standing station runs on
    /// admission (ac03ddee D2). Each admission pins a version separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admits_with: Option<String>,
    /// A declared protected destination. Absence leaves the station
    /// unclassified and supplies no routing or release authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_boundary: Option<StationTrustBoundary>,
    /// How many claims the station seats at once. On an `equipment` row it
    /// is the same number as `bays`, and the viability lint refuses a
    /// difference: `bays` retires in a later car and this takes its place
    /// (additive only, `bundle_decision_20261106_1944Z` on 4b27a65a).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<i32>,
    // NO `machines` (backlog 096a4354). A station's machines are the
    // automation rows whose `station` is its `id`, read from them
    // ([`crate::station_tree::machines_at`]); the list this row carried
    // was a second, partial copy. The `stations.machines` column stays
    // (DEFAULT '{}'), unread and unwritten, because the build before this
    // one names it in its SELECT and INSERT: dropping it would brick a
    // rollback.
    /// What this station holds from its parent, per pool name — reserved
    /// capacity. A child's allocations, summed per pool, never exceed what
    /// its parent holds; the root holds every pool whole, so a child of the
    /// root is judged against the pool's own capacity (handoff §3 rule 2,
    /// [`crate::station_tree::validate_station_tree`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allocation: BTreeMap<String, crate::resources::Quantity>,
    /// Launcher budgets keyed by the host pool in `allocation`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub host_budgets: BTreeMap<String, StationHostBudget>,
    /// The most this station, with everything standing in it, BORROWS of
    /// a pool from its parent at once, per pool name (backlog 30c1efe8;
    /// David 2026-11-19: "Stations may also have internal limits on the
    /// dynamic resources they request for their own reasons"). Its
    /// `allocation` is what it reserves, used first by its own work; past
    /// that a claim borrows up the parent chain, and this bounds the
    /// borrowing at this level. A pool it does not name is borrowed
    /// without a limit of its own, bounded only by what its parents can
    /// lend ([`crate::flow_resources::plan`]). The root borrows from
    /// nothing, so it declares none ([`crate::station_tree`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub borrow_limit: BTreeMap<String, crate::resources::Quantity>,
    /// The most work this station's FEED may hold at once (backlog
    /// 277df300, design 09bf454d as David amended it on 2026-12-01): the
    /// runs in progress at every station whose [`Self::feeds`] names this
    /// one, plus this station's own depth, waiting and being worked
    /// (`crate::station_feed::FEED_PARTS`; a held car owed a repair, a
    /// train's gate and main's full gate are named beside the count and
    /// hold no place, backlog 6e5570d0, design dbe69786). A
    /// constraint declares it; a claim at a feeding station may start
    /// while the feed holds fewer. It bounds work in process through the
    /// constraint (CONWIP), not the room in front of it, so it is named
    /// for the feed and not for a bay, and it holds no number, station or
    /// protocol of its own: moving the limit is a row edit.
    ///
    /// `None` = no limit: the station never stops anyone, whoever feeds
    /// it. `crate::station_feed` counts the feed and GET /api/stations/load
    /// serves it (f8ae2894). The claim transaction checks the feed before
    /// admitting a new builder or repair (22d20e93). It is the one capacity
    /// field an exact publication may change (David, 2026-12-17, on
    /// 2e49ef93); `bays` and `allocation` still change by a car.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_limit: Option<i32>,
    /// The stations, by name, whose feed this station's work enters (backlog
    /// 277df300): the constraints downstream of it whose [`Self::feed_limit`]
    /// its own runs in progress count against. Not [`Self::edges`], which
    /// says where a packet goes next and is drawn; a station may feed a
    /// constraint its packets reach as another protocol's packet, as a
    /// build's car reaches the gates as a gate-run. Every name is an active
    /// station that declares a `feed_limit`, and no station feeds itself
    /// through any chain of them ([`validate_station_feeds`]). Empty (the
    /// default) is skipped on the wire, as `edges` is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feeds: Vec<String>,
    /// The steps that record what crosses this station, where its own
    /// predicate cannot see them afterwards ([`StationFlowMarks`], backlog
    /// 11fb5155). `None` = its flow is counted by its predicate, as every
    /// row's was. Skipped on the wire when absent, as `edges` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<StationFlowMarks>,
    /// How long work may stand still here ([`StillBound`], backlog
    /// f54fa212). Skipped on the wire when absent, as `edges` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_bound: Option<StillBound>,
    /// How long a pull that found this station empty stands before its
    /// puller asks again, in minutes (design ecc45bb1 Q1, item 2ae53ee2).
    /// A station that declares it stores an Empty original under the
    /// pull's request, `check_at` this many minutes after the pull was
    /// judged, so the pool runner settles the pull on the record and waits
    /// for the station's own interval rather than a constant of its own.
    /// `None` = the station stores nothing for an empty pull and answers
    /// 204 alone, as every station did before. Skipped on the wire when
    /// absent, as `edges` is; the viability lint refuses 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_recheck_minutes: Option<u32>,
    /// How long an accepted gate request may wait on a host with no free
    /// bay before it may move to one that has, in minutes (design ba7d80d1,
    /// backlog 7fe00359; the choice is [`crate::gate_move::next_move`]'s).
    /// `None` = a request never moves, as every request did before; the
    /// gates row declares none until a moved request carries what follows
    /// it. A build that drops the key when it writes a version writes one
    /// that moves nothing. Skipped on the wire when absent, as `edges` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_move_after_minutes: Option<u32>,
    /// The line the station's card rail draws, as a Design token code
    /// (`it` draws `--map-line-it`): identity, never state. Declared on the
    /// root and the stations under it; every station below inherits the
    /// nearest one up its parents (design c4854fd4, backlog 85cb2103).
    /// Skipped on the wire when absent, like the tree fields above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// Where the station stands on its parent's floor ([`StationPlacement`],
    /// backlog e3a927c3). Skipped on the wire when absent, like the tree
    /// fields above, so a row declaring none serializes, hashes and reads
    /// as before, and a build before it reads past the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<StationPlacement>,
    // No `upstream`: the walk upstream is the parent station's page,
    // derived from the tree (design deba3000), and the field, its
    // column and its envelope echo retired together (backlog
    // d2cb38af). A body or an older event payload that still carries
    // the key decodes, because this struct does not deny unknown
    // fields, and the key is never written back.
    /// Optional page context for a surface that renders this station
    /// whole. `None` = no page claims this station, which is the
    /// common case: most stations are queues read by a lens that has
    /// its own identity.
    #[serde(default)]
    pub lens: Option<StationLens>,
    pub created_at: DateTime<Utc>,
}

impl StationSpec {
    /// Convenience constructor for tests + seeds.
    ///
    /// `now` is the caller's clock reading, taken as a parameter for
    /// the same reason every write method on [`StationRegistry`] takes
    /// one: only the clock service reads wall time, so a row's
    /// `created_at` is stamped with whatever `now` the caller was
    /// handed — sim-time under a sim deploy, wall time otherwise. A
    /// constructor that called `Utc::now()` itself would stamp wall
    /// time regardless of clock-api mode (`infra/lint/no-wallclock.sh`).
    pub fn draft(
        name: impl Into<String>,
        title: impl Into<String>,
        kind: StationKind,
        predicate: StationPredicate,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            name: name.into(),
            version: 1,
            status: WorkflowStatus::Draft,
            title: title.into(),
            kind,
            automaton: None,
            bays: None,
            predicate,
            discipline: default_discipline(),
            terminal_window_days: None,
            capability: None,
            rollup_parent: None,
            floor: None,
            edges: Vec::new(),
            id: None,
            parent: None,
            mode: None,
            admits_with: None,
            trust_boundary: None,
            capacity: None,
            allocation: BTreeMap::new(),
            host_budgets: BTreeMap::new(),
            borrow_limit: BTreeMap::new(),
            feed_limit: None,
            feeds: Vec::new(),
            flow: None,
            still_bound: None,
            empty_recheck_minutes: None,
            gate_move_after_minutes: None,
            line: None,
            placement: None,
            lens: None,
            created_at: now,
        }
    }

    /// The kind of the protocol a packet admits with here, or none. A row
    /// that declares one names it. A row that declares none admits with
    /// the shared default when it is a standing station with an id, and
    /// with nothing otherwise: an ad-hoc station, or an old row with no
    /// mode, keeps the path it has (backlog 6f709551). Every reader asks
    /// this one method, the frame, the routes and the roster alike: each
    /// held the rule itself, and one left the default out (96101597).
    /// Whether a version of that kind is live is the reader's question,
    /// and whether a declared one may be used here is
    /// [`validate_admission_protocol`]'s.
    pub fn admission_kind(&self) -> Option<&str> {
        let takes_default = self.mode == Some(StationMode::Standing)
            && self.id.as_deref().is_some_and(|id| !id.trim().is_empty());
        self.admits_with
            .as_deref()
            .or(takes_default.then_some(crate::station_frames::DEFAULT_ADMISSION_WORKFLOW))
    }

    /// This row with its predicate bound to `actor` — the row a read
    /// edge actually evaluates.
    ///
    /// `None` means the row declares a per-actor queue
    /// ([`crate::station_queue::SELF`]) and this caller is not an
    /// identified actor, so the station has no queue for them. The
    /// caller renders an empty queue; it must never fall back to the
    /// unbound row.
    pub fn bind_self(&self, actor: Option<&str>) -> Option<StationSpec> {
        Some(StationSpec {
            predicate: self.predicate.bind_self(actor)?,
            ..self.clone()
        })
    }
}

/// Every edge of `rows` naming a station no ACTIVE row of `among`
/// declares, one refusal each, naming the station that declares the edge
/// and the one it could not find (pass item 4 of design ccfe87ff, backlog
/// 1bb8c479). The ONE definition of the question, asked at both doors a
/// station row is published through: the seed on the tree's bundle
/// against itself (`rows == among`), before any publish — the same place
/// and the same rows a pool's station is judged against
/// ([`crate::pools::validate_pool_stations`]) — and the live authoring
/// door, on the promoted draft against the active rows
/// ([`gate_publish`]; until backlog 5b80b9f4 that door never asked it).
/// The tree-wide pin runs it on the platform bundle. An edge named twice
/// is refused per row by the viability lint (`station_lint::check_edges`).
pub fn validate_station_edges(
    rows: &[StationSpec],
    among: &[StationSpec],
) -> Vec<crate::station_lint::StationLintError> {
    rows.iter()
        .flat_map(|from| from.edges.iter().map(move |to| (from, to)))
        .filter(|(_, to)| {
            !among
                .iter()
                .any(|s| &s.name == *to && s.status == WorkflowStatus::Active)
        })
        .map(|(from, to)| crate::station_lint::StationLintError {
            station: from.name.clone(),
            field: "edges".into(),
            reason: format!("declares an edge to `{to}`, which no active station row declares"),
        })
        .collect()
}

/// Every feed of `rows` that nothing could count: one naming a station no
/// ACTIVE row of `among` declares, one naming an active station that
/// declares no [`StationSpec::feed_limit`], and a station whose feeds lead
/// back to itself, which would wait on its own work (backlog 277df300). One
/// refusal each, naming both stations, or the way round the cycle.
///
/// The ONE definition of the question, asked where a station row is
/// published, as [`validate_station_edges`] is: the seed on the bundle
/// against itself, and the live door on the promoted draft against the
/// active rows ([`gate_publish`]). Only `rows` answer for their feeds, so a
/// constraint's row that DROPS its limit publishes while another row still
/// names it: that is how a limit is turned off, and a station with no limit
/// stops no one. What a row proves alone (a limit below one, a feed named
/// twice, either field on a row outside the tree) is the viability lint's
/// (`station_lint::check_feed`).
pub fn validate_station_feeds(
    rows: &[StationSpec],
    among: &[StationSpec],
) -> Vec<crate::station_lint::StationLintError> {
    let refuse = |station: &StationSpec, reason: String| crate::station_lint::StationLintError {
        station: station.name.clone(),
        field: "feeds".into(),
        reason,
    };
    rows.iter()
        .flat_map(|row| {
            let unread = row.feeds.iter().filter_map(|to| {
                match active_named(among, to) {
                    None => Some(format!(
                        "declares that it feeds `{to}`, which no active station row declares"
                    )),
                    Some(s) if s.feed_limit.is_none() => Some(format!(
                        "declares that it feeds `{to}`, which declares no `feed_limit`, so the \
                         feed would bound nothing: declare the limit on `{to}` first, or drop \
                         the feed"
                    )),
                    Some(_) => None,
                }
                .map(|why| refuse(row, why))
            });
            let round = feed_cycle(row, among).map(|way| {
                refuse(
                    row,
                    format!(
                        "its feeds lead back to itself ({}): a station that feeds itself would \
                         wait on its own work",
                        way.iter()
                            .map(|n| format!("`{n}`"))
                            .collect::<Vec<_>>()
                            .join(" -> ")
                    ),
                )
            });
            unread.chain(round).collect::<Vec<_>>()
        })
        .collect()
}

/// Every row of `rows` that declares its crossing marks where nothing
/// could count by them (backlog 11fb5155): a station with stations
/// standing in it, whose flow is the distinct steps of its whole subtree
/// and adds no crossings to them, and a station standing in one that
/// declares marks, which would make that one such a station. One refusal
/// each, naming both.
///
/// Asked where a station row is published, as [`validate_station_edges`]
/// is: the seed on the bundle against itself, and the live door on the
/// promoted draft against the active rows ([`gate_publish`]). What a row
/// proves alone is the viability lint's (`station_lint::check_flow`), and
/// whether the marks name steps some protocol declares is
/// [`validate_flow_mark_steps`]'s.
pub fn validate_station_flow_marks(
    rows: &[StationSpec],
    among: &[StationSpec],
) -> Vec<crate::station_lint::StationLintError> {
    let active = |s: &&StationSpec| s.status == WorkflowStatus::Active;
    let refuse =
        |row: &StationSpec, holder: &str, stands: &str| crate::station_lint::StationLintError {
            station: row.name.clone(),
            field: "flow".into(),
            reason: format!(
                "`{stands}` stands in `{holder}`, which declares `flow`: a station with stations \
                 in it counts the distinct steps of its subtree, and a crossing is not a step"
            ),
        };
    rows.iter()
        .flat_map(|row| {
            let holds = among
                .iter()
                .filter(active)
                .filter(|s| row.flow.is_some() && row.id.is_some() && s.parent == row.id)
                .map(|s| refuse(row, &row.name, &s.name));
            let stands_in = among
                .iter()
                .filter(active)
                .filter(|s| s.flow.is_some() && s.id.is_some() && s.id == row.parent)
                .map(|s| refuse(row, &s.name, &row.name));
            holds.chain(stands_in).collect::<Vec<_>>()
        })
        .collect()
}

/// Every crossing mark of `rows` that names a kind, a step or a closing
/// outcome no row of `workflows` declares (backlog 11fb5155): a renamed
/// step would otherwise read as a station nothing crosses. Asked by the
/// seed, which holds both bundles, before any row is published.
pub fn validate_flow_mark_steps(
    rows: &[StationSpec],
    workflows: &[crate::registry::WorkflowSpec],
) -> Vec<crate::station_lint::StationLintError> {
    rows.iter()
        .filter_map(|row| Some((row, row.flow.as_ref()?)))
        .flat_map(|(row, marks)| {
            [("arrived", &marks.arrived), ("departed", &marks.departed)]
                .map(move |(side, mark)| (row, side, mark))
        })
        .flat_map(|(row, side, mark)| {
            let unknown: Vec<String> = match workflows.iter().find(|w| w.kind == mark.kind) {
                None => vec![format!("kind `{}`, which no workflow declares", mark.kind)],
                Some(w) => {
                    let step = (!w.steps.iter().any(|s| s.title == mark.step)).then(|| {
                        format!("step `{}`, which `{}` does not declare", mark.step, w.kind)
                    });
                    let outcomes = mark
                        .closed_outcome_in
                        .iter()
                        .filter(|o| {
                            !w.steps
                                .iter()
                                .filter_map(|s| s.terminal.as_ref())
                                .any(|t| t.outcome == **o)
                        })
                        .map(|o| format!("outcome `{o}`, which `{}` never closes on", w.kind));
                    step.into_iter().chain(outcomes).collect()
                }
            };
            unknown
                .into_iter()
                .map(move |what| crate::station_lint::StationLintError {
                    station: row.name.clone(),
                    field: format!("flow.{side}"),
                    reason: format!("names {what}, so it would count nothing"),
                })
        })
        .collect()
}

fn active_named<'a>(among: &'a [StationSpec], name: &str) -> Option<&'a StationSpec> {
    among
        .iter()
        .find(|s| s.name == name && s.status == WorkflowStatus::Active)
}

/// The way from `from` along feeds back to itself, when there is one. Each
/// station is entered once, so the walk ends on any rows.
fn feed_cycle<'a>(from: &'a StationSpec, among: &'a [StationSpec]) -> Option<Vec<&'a str>> {
    let mut entered: BTreeSet<&str> = BTreeSet::new();
    let mut ways: Vec<(&StationSpec, Vec<&str>)> = vec![(from, vec![from.name.as_str()])];
    while let Some((at, way)) = ways.pop() {
        for to in &at.feeds {
            let on: Vec<&str> = way.iter().copied().chain([to.as_str()]).collect();
            if *to == from.name {
                return Some(on);
            }
            if entered.insert(to)
                && let Some(next) = active_named(among, to)
            {
                ways.push((next, on));
            }
        }
    }
    None
}

/// Every equipment row of `rows` whose automaton is no REGISTERED
/// automation — no id of `registered`, the automations registry
/// (`automation_actors`, published from `infra/platform/automations/`) —
/// one refusal each, naming the station, the field and the automaton
/// (backlog d0cf2cdc). The automaton an equipment station names decides
/// which actor may operate its bays, and the viability lint checks only
/// that it is SPELLED as an automation id: `automation:anything` parses.
///
/// The ONE definition of the question, asked wherever a station row is
/// published: the live door and the dry run through [`gate_publish`],
/// the platform seed on the whole bundle before any publish, and the
/// tree-wide pin on the bundle against the automations bundle. An
/// automaton the lint already refuses (not spelled as an automation id)
/// is that lint's to name and is not named twice here.
pub fn validate_station_automatons(
    rows: &[StationSpec],
    registered: &[String],
) -> Vec<crate::station_lint::StationLintError> {
    rows.iter()
        .filter(|s| s.kind == StationKind::Equipment)
        .filter_map(|s| s.automaton.as_deref().map(|a| (s, a)))
        .filter(|(_, a)| crate::station_lint::is_automation_id(a))
        .filter(|(_, a)| !registered.iter().any(|r| r == a))
        .map(|(s, a)| crate::station_lint::StationLintError {
            station: s.name.clone(),
            field: "automaton".into(),
            reason: format!(
                "automaton `{a}` is not a registered automation: no row of the \
                 automations registry (infra/platform/automations/) holds that id, so \
                 nothing operates this station's bays. Register the automation first, \
                 or name one that is."
            ),
        })
        .collect()
}

/// Every placement of `rows` that overlaps the placement of an ACTIVE
/// sibling in `among` — a row of a different name standing on the same
/// parent's floor — one refusal each, naming both stations and both boxes
/// (backlog e3a927c3). Two stations drawn on top of each other is a floor
/// an operator cannot learn, which is the reason placements are fixed.
///
/// The ONE definition of the question, asked where a station row is
/// published, as [`validate_station_edges`] is: the seed on the bundle
/// against itself (`rows == among`, so an overlapping pair is named once
/// from each side), and the live door on the promoted draft against the
/// active rows ([`gate_publish`]). Whether a box is non-empty, on its
/// parent's floor at all, and on a row with a parent is provable from the
/// row alone and is the viability lint's (`station_lint::check_placement`).
/// A row with no placement is never judged: the view lays it out on its
/// fallback grid.
pub fn validate_station_placements(
    rows: &[StationSpec],
    among: &[StationSpec],
) -> Vec<crate::station_lint::StationLintError> {
    rows.iter()
        .filter_map(|row| Some((row, row.placement?, row.parent.as_deref()?)))
        .flat_map(|(row, placed, parent)| {
            among
                .iter()
                .filter(move |other| {
                    other.status == WorkflowStatus::Active
                        && other.name != row.name
                        && other.parent.as_deref() == Some(parent)
                })
                .filter_map(move |other| {
                    other
                        .placement
                        .filter(|theirs| theirs.overlaps(&placed))
                        .map(|theirs| (row, placed, other, theirs))
                })
        })
        .map(
            |(row, ours, other, theirs)| crate::station_lint::StationLintError {
                station: row.name.clone(),
                field: "placement".into(),
                reason: format!(
                    "the box at ({}, {}) sized {}x{} overlaps `{}`'s at ({}, {}) sized {}x{} \
                     on their parent's floor; siblings stand apart so the floor can be read",
                    ours.x,
                    ours.y,
                    ours.w,
                    ours.h,
                    other.name,
                    theirs.x,
                    theirs.y,
                    theirs.w,
                    theirs.h
                ),
            },
        )
        .collect()
}

/// Every row of `rows` that would replace an ACTIVE row of its name in
/// `active` carrying an id, and does not carry that same id — one
/// refusal each, naming the row and both ids (backlog a215ade3).
///
/// A NEW VERSION OF A STATION KEEPS ITS PREDECESSOR'S ID. Live routing
/// rules name a station by id (`from`, `to`, and the route set's
/// parent), and so does every child row's `parent`. A version that
/// changed or dropped the id would leave them naming a station no
/// active row is — the dangling route the retirement guard
/// (`refuse_retirement_with_live_routes`, car 1ba07462) refuses, reached
/// with no retirement for it to see: a publish retires its predecessor
/// with its own UPDATE, and the database holds one active row per name,
/// never per id. A new id is a new station, published under a new name.
///
/// A first id on a row that had none is not refused: nothing could name
/// the station by an id it did not have. A retired predecessor is not
/// judged either: retiring it was the retirement guard's question.
///
/// The ONE definition of the question, asked wherever a row replaces an
/// active one: the live door and its dry run through [`gate_publish`],
/// each adapter's declared write against the rows it reads under its
/// lock, and the station seed on its bundle before any write.
pub fn validate_station_ids_kept(
    rows: &[StationSpec],
    active: &[StationSpec],
) -> Vec<crate::station_lint::StationLintError> {
    rows.iter()
        .filter_map(|row| {
            active
                .iter()
                .filter(|a| a.status == WorkflowStatus::Active && a.name == row.name)
                .find_map(|a| a.id.as_deref())
                .filter(|kept| row.id.as_deref() != Some(*kept))
                .map(|kept| (row, kept))
        })
        .map(|(row, kept)| crate::station_lint::StationLintError {
            station: row.name.clone(),
            field: "id".into(),
            reason: format!(
                "a new version keeps its predecessor's id: the active row holds id `{kept}` \
                 and this version {}. Live routes and child rows name the station by that \
                 id, so they would name no active station. A new id is a new station: \
                 publish it under a new name.",
                match row.id.as_deref() {
                    Some(id) => format!("declares `{id}`"),
                    None => "declares none".to_string(),
                }
            ),
        })
        .collect()
}

/// The publish door's viability gate: `spec`'s own lint
/// ([`crate::station_lint::gate_active`]), its edges judged against
/// `active`, the registry's active rows, with `spec` taking its name's
/// place among them as the promotion would leave it, and its automaton
/// judged against `registered`, the automation ids the automations
/// registry holds ([`validate_station_automatons`]). Both adapters'
/// `publish` run it on the draft their write actually promotes, and the
/// dry run (`POST /api/stations/_validate`) runs it on the spec it is
/// handed, so a clean dry run publishes and a refusal reads the same.
///
/// It also refuses a draft that changes or drops the id of the active
/// row it replaces ([`validate_station_ids_kept`], backlog a215ade3).
///
/// Only `spec`'s OWN edges are judged: another active row's broken edge
/// (to a station retired since) is not this publish's to answer for.
/// Backlog 5b80b9f4: the door ran only the row-alone lint, so a row
/// naming an edge to no active station published by hand at /system
/// while the seed refused the same row. Backlog d0cf2cdc: the same for
/// an automaton no registered automation answers to.
///
/// `registered` need hold only the ids `spec` names — an adapter reads
/// the one row ([`StationRegistry::registered_automatons`]).
pub fn gate_publish(
    spec: &StationSpec,
    active: &[StationSpec],
    registered: &[String],
) -> Result<(), Vec<crate::station_lint::StationLintError>> {
    let after = stations_after_publish(spec, active);
    let problems: Vec<_> = crate::station_lint::gate_active(spec)
        .err()
        .unwrap_or_default()
        .into_iter()
        // Against `active`, not `after`: the predecessor `after` drops is
        // the row whose id this version must keep (backlog a215ade3).
        .chain(validate_station_ids_kept(
            std::slice::from_ref(spec),
            active,
        ))
        .chain(validate_station_edges(std::slice::from_ref(spec), &after))
        .chain(validate_station_feeds(std::slice::from_ref(spec), &after))
        .chain(validate_station_flow_marks(
            std::slice::from_ref(spec),
            &after,
        ))
        .chain(validate_station_placements(
            std::slice::from_ref(spec),
            &after,
        ))
        .chain(validate_station_automatons(
            std::slice::from_ref(spec),
            registered,
        ))
        .collect();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

/// Project a station draft as active in the same slot its publication uses.
pub(crate) fn stations_after_publish(
    spec: &StationSpec,
    active: &[StationSpec],
) -> Vec<StationSpec> {
    let promoted = StationSpec {
        status: WorkflowStatus::Active,
        ..spec.clone()
    };
    active
        .iter()
        .filter(|row| row.name != spec.name)
        .cloned()
        .chain(std::iter::once(promoted))
        .collect()
}

/// The owner of the named active workflow in a loaded bundle or registry
/// snapshot. A draft cannot satisfy a station's admission declaration.
fn declared_admission_owner<'a>(
    kind: &str,
    workflows: &'a [crate::registry::WorkflowSpec],
) -> Option<&'a str> {
    active_admission_workflow(kind, workflows).and_then(crate::station_tree::protocol_owner)
}

pub(crate) fn active_admission_workflow<'a>(
    kind: &str,
    workflows: &'a [crate::registry::WorkflowSpec],
) -> Option<&'a crate::registry::WorkflowSpec> {
    workflows
        .iter()
        .find(|w| w.kind == kind && w.status == WorkflowStatus::Active)
}

/// Check declarations before seeding a platform bundle, by the judgment
/// the live doors ask. A staged default outside the bundle imposes no
/// duties on existing admission protocols.
pub fn validate_bundled_admission_protocols(
    stations: &[StationSpec],
    workflows: &[crate::registry::WorkflowSpec],
) -> Vec<crate::station_lint::StationLintError> {
    stations
        .iter()
        .filter_map(|station| judge_admission(station, workflows).err())
        .collect()
}

/// Why `station`, admitting with `protocol`, loses a duty of `default`:
/// a declared protocol extends the default and never replaces it (design
/// 187ab077 D1/D4, backlog 631e65d8), so it carries each of the default's
/// nonterminal steps by title and kind.
fn dropped_default_duties(
    station: &StationSpec,
    default: &crate::registry::WorkflowSpec,
    protocol: &crate::registry::WorkflowSpec,
) -> Option<crate::station_lint::StationLintError> {
    let dropped: Vec<_> = default
        .steps
        .iter()
        .filter(|duty| duty.terminal.is_none())
        .filter(|duty| {
            !protocol.steps.iter().any(|step| {
                step.title == duty.title && step.kind == duty.kind && step.terminal.is_none()
            })
        })
        .map(|duty| format!("`{}` ({})", duty.title, duty.kind))
        .collect();
    (!dropped.is_empty()).then(|| crate::station_lint::StationLintError {
        station: station.name.clone(),
        field: "admits_with".into(),
        reason: format!(
            "station `{}` admits with `{kind}`, which drops default admission duties {}: a \
             declared protocol extends `{}` and never replaces it. Give `{kind}` a nonterminal \
             step of each of those titles and kinds, publish it, then retry",
            station.name,
            dropped.join(", "),
            default.kind,
            kind = protocol.kind,
        ),
    })
}

/// Which active `stations` would admit without a default duty once
/// `candidate` is the live version of its kind (backlog f141e0c4): those
/// admitting with it, or, when it is the default itself, every station
/// that declares a protocol. Judging the default too keeps a live protocol
/// from being in breach before anyone edits it. `active` holds the live
/// protocols it joins.
pub(crate) fn admission_duties_dropped_by(
    candidate: &crate::registry::WorkflowSpec,
    stations: &[StationSpec],
    active: &[crate::registry::WorkflowSpec],
) -> Vec<crate::station_lint::StationLintError> {
    let live = |kind: &str| {
        if kind == candidate.kind {
            Some(candidate)
        } else {
            active_admission_workflow(kind, active)
        }
    };
    let Some(default) = live(crate::station_frames::DEFAULT_ADMISSION_WORKFLOW) else {
        return Vec::new();
    };
    stations
        .iter()
        .filter(|station| station.status == WorkflowStatus::Active)
        .filter_map(|station| {
            let kind = station.admits_with.as_deref()?;
            (kind == candidate.kind || default.kind == candidate.kind)
                .then(|| dropped_default_duties(station, default, live(kind)?))?
        })
        .collect()
}

/// THE ONE JUDGMENT of a station row's admission declaration against the
/// `active` protocols: the bundle's lint, every live station door and its
/// dry run ask this (backlog f141e0c4).
///
/// WHILE THE DEFAULT IS NOT LIVE IT IMPOSES NO DUTY. It is staged outside
/// the bundle, and the LIVE version of a protocol a station declares may
/// not carry its duties yet (the bundle's does, 631e65d8, and goes live by
/// its own publication), so judging a row against an unpublished default
/// would refuse every ordinary edit of it and of its station. The rule
/// starts with the default's own publication, which
/// [`admission_duties_dropped_by`] refuses until the live protocols carry
/// the duties.
pub(crate) fn judge_admission(
    station: &StationSpec,
    active: &[crate::registry::WorkflowSpec],
) -> Result<(), crate::station_lint::StationLintError> {
    let Some(kind) = station.admits_with.as_deref() else {
        return Ok(());
    };
    validate_admission_protocol(station, declared_admission_owner(kind, active))?;
    let default =
        active_admission_workflow(crate::station_frames::DEFAULT_ADMISSION_WORKFLOW, active);
    match (default, active_admission_workflow(kind, active)) {
        (Some(default), Some(protocol)) => {
            dropped_default_duties(station, default, protocol).map_or(Ok(()), Err)
        }
        _ => Ok(()),
    }
}

/// A refused declaration as the dry run's one problem; any other error
/// stays an error, never a clean answer.
fn refused_problem(
    judged: Result<(), StationError>,
) -> Result<Option<crate::station_lint::StationLintError>, StationError> {
    match judged {
        Ok(()) => Ok(None),
        Err(StationError::Unviable(problems)) => Ok(problems.into_iter().next()),
        Err(other) => Err(other),
    }
}

/// Check a station's admission declaration against the active workflow.
/// The owner is the standing station's stable id, independent of its name
/// or position in the tree.
pub fn validate_admission_protocol(
    spec: &StationSpec,
    owner: Option<&str>,
) -> Result<(), crate::station_lint::StationLintError> {
    let Some(kind) = spec.admits_with.as_deref() else {
        return Ok(());
    };
    let reason = match (spec.mode, spec.id.as_deref(), owner) {
        _ if kind.trim().is_empty() => "the admission workflow kind must be nonempty".into(),
        (Some(StationMode::Standing), Some(id), Some(owner)) if id == owner => return Ok(()),
        (Some(StationMode::Standing), Some(id), Some(owner)) => {
            format!("active workflow `{kind}` belongs to station `{owner}`, expected `{id}`")
        }
        (Some(StationMode::Standing), Some(_), None) => {
            format!("no active workflow `{kind}` declares an owner")
        }
        _ => "only a standing station with an id can declare an admission protocol".into(),
    };
    Err(crate::station_lint::StationLintError {
        station: spec.name.clone(),
        field: "admits_with".into(),
        reason,
    })
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum StationError {
    #[error("station not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("invalid spec: {0}")]
    Invalid(String),
    /// The spec parsed and is well-formed — it just describes a queue
    /// that cannot behave as declared. Distinct from `Invalid` because
    /// the caller gets a problem *list* to render, not a message, and
    /// because it leaves as 422 rather than 400. See
    /// [`crate::station_lint`].
    #[error("station is not viable: {} problem(s)", .0.len())]
    Unviable(Vec<crate::station_lint::StationLintError>),
    #[error("storage error: {0}")]
    Storage(String),
}

/// `terminal_window_days` as the `stations.terminal_window_days` INT
/// column holds it, or `Invalid` naming the station when it cannot.
///
/// The row carries a `u32` and Postgres has no unsigned INT, so a
/// window past `i32::MAX` days has no stored spelling. The Pg adapter
/// used to clamp it to `i32::MAX` on the way in: the write answered the
/// window it was handed, recorded that window on its fact, and stored a
/// different one, while the double stored it as handed — so the row,
/// the fact and the other adapter each said something else (backlog
/// be459ab9, found by the adapters-agree suite on 2026-09-29). Both
/// adapters now refuse it before writing anything, through this one
/// check.
pub(crate) fn window_column(spec: &StationSpec) -> Result<Option<i32>, StationError> {
    spec.terminal_window_days
        .map(|days| {
            i32::try_from(days).map_err(|_| {
                StationError::Invalid(format!(
                    "station {}: terminal_window_days {days} exceeds the widest window \
                     a row can hold ({} days)",
                    spec.name,
                    i32::MAX
                ))
            })
        })
        .transpose()
}

// ---------------------------------------------------------------------------
// Port
// ---------------------------------------------------------------------------

pub trait StationSelectionRows {
    fn rows(&self) -> &[StationSpec];
}

struct LockedStationSelectionRows<'a> {
    _guard: std::sync::MutexGuard<'a, HashMap<(String, i32), StationSpec>>,
    active: Vec<StationSpec>,
}

impl StationSelectionRows for LockedStationSelectionRows<'_> {
    fn rows(&self) -> &[StationSpec] {
        &self.active
    }
}

#[async_trait]
pub trait StationRegistry: Send + Sync {
    /// What [`judge_admission`] finds wrong with `spec`'s admission
    /// declaration against the live protocols, for the authoring dry run.
    /// The publish path asks the same function under its own write fence.
    async fn admission_problem(
        &self,
        _spec: &StationSpec,
    ) -> Result<Option<crate::station_lint::StationLintError>, StationError> {
        Err(StationError::Storage(
            "workflow registry unavailable".into(),
        ))
    }

    /// The automation ids `spec` names that the automations registry
    /// holds — empty when it names none, or names one no row answers
    /// to. The registered half of [`gate_publish`], which the dry run
    /// reads here and `publish` reads inside its own write (backlog
    /// d0cf2cdc). An adapter with no registry to read refuses a spec
    /// that names an automaton rather than answering empty, which would
    /// read as "unregistered" for a registry it never asked.
    async fn registered_automatons(&self, spec: &StationSpec) -> Result<Vec<String>, StationError> {
        if spec.automaton.is_some() {
            return Err(StationError::Storage(
                "automation registry unavailable".into(),
            ));
        }
        Ok(Vec::new())
    }
    fn try_lock_active_selection_rows(
        &self,
    ) -> Result<Option<Box<dyn StationSelectionRows + '_>>, crate::port::JobsError> {
        Err(crate::port::JobsError::Storage(
            "station adapter has no nonblocking selection fence".into(),
        ))
    }
    /// Acquire the actual local writer guard before any selection effects.
    fn lock_active_selection_rows(
        &self,
    ) -> Result<Box<dyn StationSelectionRows + '_>, crate::port::JobsError> {
        Err(crate::port::JobsError::Storage(
            "station adapter has no local selection fence".into(),
        ))
    }
    /// Currently-active spec for `name`.
    async fn get_active(&self, name: &str) -> Result<StationSpec, StationError>;

    /// Specific historical version.
    async fn get_version(&self, name: &str, version: i32) -> Result<StationSpec, StationError>;

    /// Every active station, name-ordered byte for byte (`-` before a
    /// letter) — never by a database's locale.
    async fn list_active(&self) -> Result<Vec<StationSpec>, StationError>;

    /// Every version of one name (oldest first). Includes drafts +
    /// retired.
    async fn list_versions(&self, name: &str) -> Result<Vec<StationSpec>, StationError>;

    /// Every name this registry has ever held a row of, any status,
    /// sorted byte for byte — the recovery export's walk
    /// (`crate::registry_export`, backlog c26aacaa). Refuses rather
    /// than answering a short list when the adapter cannot enumerate.
    async fn lineage_names(&self) -> Result<Vec<String>, StationError> {
        Err(StationError::Storage(
            "station adapter cannot enumerate its lineages".into(),
        ))
    }

    /// Stage an immutable routing draft for its parent and exact version.
    /// A publisher must check its authority before calling this storage
    /// operation. Staging does not activate the draft.
    ///
    /// An exact retry returns the original event ID. A different draft for
    /// the same version conflicts and leaves the recorded draft intact.
    async fn stage_routing_draft(
        &self,
        _draft: &StationRouteSet,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<uuid::Uuid, StationError> {
        Err(StationError::Storage(
            "station adapter cannot stage routing drafts".into(),
        ))
    }

    /// Read the immutable routing draft for this exact parent and version.
    /// Only a supporting adapter can determine whether it is absent.
    async fn get_routing_draft(
        &self,
        _parent: &str,
        _version: i32,
    ) -> Result<Option<StationRouteSet>, StationError> {
        Err(StationError::Storage(
            "station adapter cannot read routing drafts".into(),
        ))
    }

    /// Revalidate the exact stored draft and identify protected destinations
    /// against one current snapshot. This read supplies no publication or
    /// release authority.
    async fn prepare_routing_publication(
        &self,
        _parent: &str,
        _version: i32,
    ) -> Result<PreparedRoutingPublication, StationError> {
        Err(StationError::Storage(
            "station adapter cannot prepare routing publication".into(),
        ))
    }

    /// Record an inert held publication of the exact draft. No route becomes
    /// active. An exact retry returns the original receipt.
    async fn hold_routing_publication(
        &self,
        _parent: &str,
        _version: i32,
        _draft_event: uuid::Uuid,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<uuid::Uuid, StationError> {
        Err(StationError::Storage(
            "station adapter cannot hold routing publications".into(),
        ))
    }

    /// Make the exact draft the parent's live route set. Refuses a draft
    /// naming a protected destination (only David's release activates
    /// those) and a version not newer than the live one. An exact retry
    /// returns the original receipt. The caller checks publish authority.
    async fn publish_routing(
        &self,
        _parent: &str,
        _version: i32,
        _draft_event: uuid::Uuid,
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<uuid::Uuid, StationError> {
        Err(StationError::Storage(
            "station adapter cannot publish routing".into(),
        ))
    }

    /// Make a HELD publication of the exact draft its parent's live route
    /// set, on the platform owner's passkey approval `approval`, judged
    /// against `approvers` in the write's own transaction (D9(d) of design
    /// ac03ddee, aae79d4d). The caller's identity is no part of that
    /// authority. An exact retry returns the original receipt.
    async fn release_routing_publication(
        &self,
        _parent: &str,
        _version: i32,
        _draft_event: uuid::Uuid,
        _approval: uuid::Uuid,
        _approvers: &[String],
        _stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::station_route_release::RoutingRelease, StationError> {
        Err(StationError::Storage(
            "station adapter cannot release routing publications".into(),
        ))
    }

    /// The parent's live route set and the receipt that published it, or
    /// `None` when no set was ever published for it.
    async fn live_routing(
        &self,
        _parent: &str,
    ) -> Result<Option<(uuid::Uuid, StationRouteSet)>, StationError> {
        Err(StationError::Storage(
            "station adapter cannot read live routing".into(),
        ))
    }

    /// Append a new draft row. Version = max(version)+1 or 1.
    ///
    /// Every write method takes `actor` + `now` — a station edit is a
    /// network configuration change, so the adapter builds the
    /// corresponding event via `events::station_registry_event` and
    /// records it atomically with the row. Records
    /// `jobs.station.draft_saved` (payload = the stored draft).
    ///
    /// `Invalid`, writing nothing, when the row cannot be stored as
    /// written (a `terminal_window_days` past `i32::MAX`); `publish_declared`
    /// refuses the same.
    async fn create_draft(
        &self,
        spec: StationSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError>;

    /// [`Self::publish_draft`] on the newest draft the name holds.
    /// `NotFound` when it holds none.
    async fn publish(
        &self,
        name: &str,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        let version = self
            .list_versions(name)
            .await?
            .iter()
            .filter(|row| row.status == WorkflowStatus::Draft)
            .map(|row| row.version)
            .max()
            .ok_or_else(|| {
                StationError::NotFound(format!("no draft to publish for station: {name}"))
            })?;
        self.publish_draft(name, version, actor, now).await
    }

    /// Flip `actor`'s own draft, the newest version `name` holds, to
    /// active and demote the previous active. Transactional; records
    /// `jobs.station.published` (payload = the promoted spec) with the
    /// row flips.
    ///
    /// THE ONE PROMOTION OF A DRAFT, so its guards hold for every caller
    /// (backlog 2e49ef93; until then a latest-draft route beside it had
    /// none of them). The incumbent's protected fields are preserved
    /// during the write, and a name that was live and is retired is a
    /// conflict: there is no live row to hold those fields to
    /// ([`checked_station_publish_incumbent`]).
    ///
    /// Unjudged against the tree: a door publishes through
    /// [`Self::publish_draft_judged`].
    async fn publish_draft(
        &self,
        name: &str,
        version: i32,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        self.publish_draft_judged(name, version, actor, now, &|_, _, _| Ok(()))
            .await
    }

    /// [`Self::publish_draft`], judged against the tree it lands in
    /// (backlog 2e49ef93): inside the write, under the one lock every
    /// declared station write takes, the adapter hands `judge` the active
    /// rows as they stand and as the promotion would leave them, and the
    /// active pools, held still by the same write (review aee80c64, A2).
    /// `Err(why)` refuses the write as a `Conflict` naming the row and
    /// `why`, writing nothing. An adapter that cannot hold the tree still
    /// across its read and its write refuses rather than writing unjudged.
    async fn publish_draft_judged(
        &self,
        _name: &str,
        _version: i32,
        _actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
        _judge: &TreeChangeJudge<'_>,
    ) -> Result<StationSpec, StationError> {
        Err(StationError::Storage(
            "station adapter cannot publish a selected draft".into(),
        ))
    }

    /// Flip the active row to retired. Idempotent if already retired
    /// — and silent then too: only a write that touched a row records
    /// `jobs.station.retired` (payload = the retired spec).
    ///
    /// Unjudged against the tree: a door retires through
    /// [`Self::retire_judged`].
    async fn retire(
        &self,
        name: &str,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<(), StationError> {
        self.retire_judged(name, actor, now, &|_, _, _| Ok(()))
            .await
    }

    /// [`Self::retire`], judged against the tree it leaves (backlog
    /// 2e49ef93) under the same locks as [`Self::publish_draft_judged`]:
    /// a station whose children, or whose pools, still name it keeps its
    /// row. `Err(why)` refuses the write as a `Conflict`, writing nothing;
    /// a name with no active row asks `judge` nothing.
    async fn retire_judged(
        &self,
        _name: &str,
        _actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
        _judge: &TreeChangeJudge<'_>,
    ) -> Result<(), StationError> {
        Err(StationError::Storage(
            "station adapter cannot judge a retirement against the tree it leaves".into(),
        ))
    }

    /// Publish `spec` at ITS OWN declared version — the platform
    /// bundle's write (`crate::station_seed`, backlog 393d3234).
    ///
    /// `create_draft` + `publish` assign `max(version) + 1`, which is
    /// right for an author and wrong for a bundle: a bundle row
    /// carries its version (a version bump is the edit path), and a
    /// fresh deployment must land `loading-dock` at v3 — the version
    /// the migrations produced and every in-flight reference names —
    /// not at v1 with two versions of history nobody wrote.
    ///
    /// In one transaction: the viability gate, retire any active row
    /// of the same name, INSERT the row active at `spec.version` with
    /// `created_at = now`, record `jobs.station.published` (payload =
    /// the row written). `Conflict`, writing nothing, when
    /// `spec.version` is not above the newest version the name holds in
    /// any status — an existing row is never overwritten, and a live
    /// row is never retired for a lower one; the caller's classify is a
    /// read taken before this write, so the floor lives here (backlog
    /// df793bd7, `crate::declared_version`). `Unviable`, writing nothing,
    /// when `spec` changes or drops the id of the active row it would
    /// retire ([`validate_station_ids_kept`], backlog a215ade3).
    async fn publish_declared(
        &self,
        spec: StationSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError>;

    /// [`Self::publish_declared`], judged against the tree as it stands
    /// when the row is written (backlog 713cf842, review a6433bff B1):
    /// inside the write, under the one lock every declared station write
    /// takes, the adapter reads the active rows and hands them to
    /// `judge`, BEFORE this row replaces its name's. `Err(why)` refuses
    /// the write as a `Conflict` naming the row and `why`, writing
    /// nothing. The station seed's order is found against an earlier
    /// read, and a publication landing between that read and this write
    /// can make the planned write break the books; this is where that is
    /// caught. An adapter that cannot hold the tree still across its read
    /// and its write refuses rather than writing unjudged.
    async fn publish_declared_judged(
        &self,
        _spec: StationSpec,
        _actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
        _judge: &TreeJudge<'_>,
    ) -> Result<StationSpec, StationError> {
        Err(StationError::Storage(
            "station adapter cannot judge a declared write against the tree it lands in".into(),
        ))
    }

    /// [`Self::publish_declared_judged`] for a station that takes a new
    /// NAME and keeps its id (David, 2026-12-03, on `ecea7948`:
    /// Engineering's Design station becomes Architecture). The row named
    /// `from` is retired and `spec` published in ONE write, both facts
    /// recorded, so no reader sees the id twice or not at all and nothing
    /// that names the station by id (a child's `parent`, a route, a placed
    /// step) moves. `judge` is handed the tree before the write, `from`
    /// still in it. [`checked_rename`] says what may be renamed.
    async fn rename_declared_judged(
        &self,
        _spec: StationSpec,
        _from: &str,
        _actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
        _judge: &TreeJudge<'_>,
    ) -> Result<StationSpec, StationError> {
        Err(StationError::Storage(
            "station adapter cannot rename a station in one write".into(),
        ))
    }

    /// Publish a parent and its child as a single judged change (58ee2187).
    /// Both expected active versions must still stand, unless both requested
    /// declarations are already active verbatim. Replays write no events.
    /// The judge receives the full proposed active tree under the write lock.
    /// The caller must supply its pool and workload-eligibility checks there.
    async fn publish_linked_pair_judged(
        &self,
        _changes: [LinkedStationVersion; 2],
        _actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
        _judge: &TreeJudge<'_>,
    ) -> Result<[StationSpec; 2], StationError> {
        Err(StationError::Storage(
            "station adapter cannot publish a linked pair atomically".into(),
        ))
    }
}

pub struct LinkedStationVersion {
    pub expected_active_version: i32,
    pub declaration: StationSpec,
}

fn require_latest_draft(name: &str, expected: i32, newest: i32) -> Result<(), StationError> {
    if expected > 0 && expected == newest {
        return Ok(());
    }
    Err(StationError::Conflict(format!(
        "cannot publish station {name} v{expected}: the newest version is v{newest}"
    )))
}

fn require_draft_author(
    name: &str,
    version: i32,
    author: Option<&str>,
    actor: &boss_core::actor::ActorId,
) -> Result<(), StationError> {
    if author == Some(actor.to_string().as_str()) {
        return Ok(());
    }
    Err(StationError::Conflict(format!(
        "cannot publish station {name} v{version}: save a draft under your own actor first"
    )))
}

/// Judge an exact publication against the active row it replaces, and
/// return that row's version so the caller retires only the incumbent
/// this judgment read (2e49ef93).
///
/// Every field of [`StationSpec`] is classed here, with no `..`: a new
/// field does not compile until someone says whether this route may
/// change it (review 3b655861, F1-F3; the seven-field list this replaced
/// let the route drop a station's `trust_boundary`). A field that carries
/// authority or capacity, or might, is PROTECTED: bound by name below,
/// compared, and changed only by the source route. EDITABLE fields, bound
/// to `_`, are the queue order, the feed limit (David, 2026-12-17) and
/// what a page draws.
///
/// With no active version there is nothing to keep the fields equal to. A
/// name that was `ever_live` is refused whole, since retiring a station
/// first would otherwise be the way to drop its mark. So is a new name for
/// an id another name was `retired_as`: the id is the station
/// (review 74914b23, A2). One that never was is a new station, and its
/// first version declares them (`None`).
fn checked_station_publish_incumbent(
    draft: &StationSpec,
    active: &[StationSpec],
    ever_live: bool,
    retired_as: Option<&str>,
) -> Result<Option<i32>, StationError> {
    let Some(incumbent) = active.iter().find(|row| row.name == draft.name) else {
        if !ever_live {
            return match retired_as {
                None => Ok(None),
                Some(holder) => Err(StationError::Conflict(format!(
                    "cannot publish station {} v{}: its id is that of the retired station \
                     `{holder}`; a retired station comes back only by a car, whatever its name",
                    draft.name, draft.version
                ))),
            };
        }
        return Err(StationError::Conflict(format!(
            "cannot publish station {} v{}: it was live and has no active version to hold its \
             protected fields to; a retired station comes back only by a car",
            draft.name, draft.version
        )));
    };
    let StationSpec {
        // The row's own bookkeeping: the lineage, and what publication sets.
        name: _,
        version: _,
        status: _,
        created_at: _,
        // Editable: the queue order and the feed limit.
        discipline: _,
        feed_limit: _,
        // Editable: names and drawings, which decide no claim and no route.
        title: _,
        rollup_parent: _,
        floor: _,
        edges: _,
        line: _,
        placement: _,
        lens: _,
        // Protected: which station this is, and where it stands.
        id,
        parent,
        kind,
        mode,
        // Protected: what enters it, who may claim there, what admits it
        // and what a route into it waits for.
        predicate,
        capability,
        automaton,
        admits_with,
        trust_boundary,
        // Protected: what it holds, borrows and counts against.
        bays,
        capacity,
        allocation,
        host_budgets,
        borrow_limit,
        feeds,
        // Protected because they may carry one of the two: a window stops
        // every pull (`station_claim`), an empty recheck sets the pace of
        // them, and the marks and the bound are what the queue alarm and
        // the floor judge the station by.
        terminal_window_days,
        empty_recheck_minutes,
        flow,
        still_bound,
        // Protected: with one, an accepted gate request may be withdrawn and
        // sent to another host.
        gate_move_after_minutes,
    } = draft;
    let changed = [
        ("id", *id != incumbent.id),
        ("parent", *parent != incumbent.parent),
        ("kind", *kind != incumbent.kind),
        ("mode", *mode != incumbent.mode),
        ("predicate", *predicate != incumbent.predicate),
        ("capability", *capability != incumbent.capability),
        ("automaton", *automaton != incumbent.automaton),
        ("admits_with", *admits_with != incumbent.admits_with),
        (
            "trust_boundary",
            *trust_boundary != incumbent.trust_boundary,
        ),
        ("bays", *bays != incumbent.bays),
        ("capacity", *capacity != incumbent.capacity),
        ("allocation", *allocation != incumbent.allocation),
        ("host_budgets", *host_budgets != incumbent.host_budgets),
        ("borrow_limit", *borrow_limit != incumbent.borrow_limit),
        ("feeds", *feeds != incumbent.feeds),
        (
            "terminal_window_days",
            *terminal_window_days != incumbent.terminal_window_days,
        ),
        (
            "empty_recheck_minutes",
            *empty_recheck_minutes != incumbent.empty_recheck_minutes,
        ),
        ("flow", *flow != incumbent.flow),
        ("still_bound", *still_bound != incumbent.still_bound),
        (
            "gate_move_after_minutes",
            *gate_move_after_minutes != incumbent.gate_move_after_minutes,
        ),
    ];
    let problems: Vec<_> = changed
        .into_iter()
        .filter(|(_, changed)| *changed)
        .map(|(field, _)| crate::station_lint::StationLintError {
            station: draft.name.clone(),
            field: field.into(),
            reason: "exact publication keeps this protected field at its active value".into(),
        })
        .collect();
    if problems.is_empty() {
        Ok(Some(incumbent.version))
    } else {
        Err(StationError::Unviable(problems))
    }
}

fn validate_linked_pair(changes: &[LinkedStationVersion; 2]) -> Result<(), StationError> {
    let [a, b] = changes.each_ref().map(|change| &change.declaration);
    let linked = (a.id.is_some() && a.id == b.parent) || (b.id.is_some() && b.id == a.parent);
    if a.name == b.name || a.id == b.id || !linked {
        return Err(StationError::Invalid(
            "a linked publication requires distinct stations and a parent/child link".into(),
        ));
    }
    for change in changes {
        let spec = &change.declaration;
        if change.expected_active_version < 1 || spec.version <= change.expected_active_version {
            return Err(StationError::Invalid(format!(
                "{}@v{} must name an earlier active version",
                spec.name, spec.version
            )));
        }
        window_column(spec)?;
        crate::station_lint::gate_active(spec).map_err(StationError::Unviable)?;
    }
    Ok(())
}

enum LinkedPublication {
    Replay([StationSpec; 2]),
    Write([StationSpec; 2]),
}

fn plan_linked_pair(
    active: &[StationSpec],
    newest: [i32; 2],
    changes: [LinkedStationVersion; 2],
    now: DateTime<Utc>,
    judge: &TreeJudge<'_>,
) -> Result<LinkedPublication, StationError> {
    let [a, b] = changes;
    let expected = [a.expected_active_version, b.expected_active_version];
    let requested = [a.declaration, b.declaration].map(|row| as_declared_stored(row, now));
    let live = |spec: &StationSpec| {
        active
            .iter()
            .find(|row| row.name == spec.name)
            .ok_or_else(|| StationError::Conflict(format!("{} has no active version", spec.name)))
    };
    let current = [live(&requested[0])?, live(&requested[1])?];
    if current.iter().zip(&requested).all(|(current, requested)| {
        crate::bundle_seed::differing_fields(*current, requested).is_empty()
    }) {
        return Ok(LinkedPublication::Replay(current.map(Clone::clone)));
    }
    for (i, spec) in requested.iter().enumerate() {
        let row = current[i];
        if row.version != expected[i] {
            return Err(StationError::Conflict(format!(
                "{} expected active v{} but reads v{}",
                spec.name, expected[i], row.version
            )));
        }
        if row.id != spec.id || row.parent != spec.parent {
            return Err(StationError::Conflict(format!(
                "{} cannot change its station id or parent in a linked publication",
                spec.name
            )));
        }
        if spec.version <= newest[i] {
            return Err(StationError::Conflict(crate::declared_version::not_above(
                &spec.name,
                spec.version,
                newest[i],
            )));
        }
    }
    let mut proposed: Vec<_> = active
        .iter()
        .filter(|row| requested.iter().all(|spec| spec.name != row.name))
        .chain(&requested)
        .cloned()
        .collect();
    proposed.sort_by(row_order);
    judge(&proposed).map_err(|why| {
        StationError::Conflict(format!(
            "linked station publication refused for {} and {}: {why}",
            requested[0].name, requested[1].name
        ))
    })?;
    Ok(LinkedPublication::Write(requested))
}

/// What a judged write asks of the active rows, read under its lock:
/// `Err(why)` refuses the write. WHICH tree it is handed is the method's
/// (review cd013fa8 A3): [`StationRegistry::publish_declared_judged`]
/// hands the tree BEFORE its row replaces its name's, and
/// [`StationRegistry::publish_linked_pair_judged`] the tree PROPOSED, both
/// rows in it. A judge that applies its own row passed to the second
/// would compare the proposed tree with itself and refuse nothing. `'a`
/// is what the judge may borrow — the seed's own books and row.
pub type TreeJudge<'a> = dyn for<'t> Fn(&'t [StationSpec]) -> Result<(), String> + Send + Sync + 'a;

/// What a judged promotion or retirement asks of the active rows, read
/// under its lock: the tree before the write, the tree after it, and the
/// active pools both are judged by, which no writer can change until the
/// write commits. It is handed both trees because its caller names a
/// station and never holds its row.
pub type TreeChangeJudge<'a> = dyn for<'t> Fn(
        &'t [StationSpec],
        &'t [StationSpec],
        &'t [crate::pools::PoolSpec],
    ) -> Result<(), String>
    + Send
    + Sync
    + 'a;

/// Ask `judge` about `draft` taking its name's place in `active`, both
/// trees in the order the registry reads back ([`row_order`]).
fn judge_promotion(
    draft: &StationSpec,
    active: &[StationSpec],
    pools: &[crate::pools::PoolSpec],
    judge: &TreeChangeJudge<'_>,
) -> Result<(), StationError> {
    let mut before = active.to_vec();
    before.sort_by(row_order);
    let mut after = stations_after_publish(draft, active);
    after.sort_by(row_order);
    judge(&before, &after, pools).map_err(|why| judged_refusal(draft, &why))
}

/// Ask `judge` about `name` leaving `active`, as [`judge_promotion`] asks.
fn judge_retirement(
    name: &str,
    active: &[StationSpec],
    pools: &[crate::pools::PoolSpec],
    judge: &TreeChangeJudge<'_>,
) -> Result<(), StationError> {
    let mut before = active.to_vec();
    before.sort_by(row_order);
    let after: Vec<StationSpec> = before.iter().filter(|r| r.name != name).cloned().collect();
    judge(&before, &after, pools).map_err(|why| {
        StationError::Conflict(format!(
            "cannot retire station {name}: against the active tree as it stands now, \
             it would leave {why}"
        ))
    })
}

/// The active row `spec` renames, `from`, or why it may not.
///
/// THE ID IS THE STATION, SO ONLY ITS ID MAKES A NEW NAME A RENAME: the
/// row named `from` is active, holds the id `spec` declares, and no
/// active row has the new name yet.
///
/// A STATION THAT WORK IS CLAIMED AT KEEPS ITS NAME. A claim, a bay and a
/// feed count are recorded under the station's name, so renaming a row
/// that reserves, bounds or runs work would leave what is open there
/// counted nowhere. Only a row that declares none of it is renamed.
fn checked_rename(
    spec: &StationSpec,
    from: &str,
    active: &[StationSpec],
) -> Result<StationSpec, StationError> {
    let refused = |why: String| {
        Err(StationError::Conflict(format!(
            "cannot rename station `{from}` to `{}`: {why}",
            spec.name
        )))
    };
    let Some(old) = active.iter().find(|row| row.name == from) else {
        return refused(format!("no active station is named `{from}`"));
    };
    if spec.id.is_none() || old.id != spec.id {
        return refused("the two rows declare different ids; a new id is a new station".into());
    }
    if active.iter().any(|row| row.name == spec.name) {
        return refused("an active station already has that name".into());
    }
    let works = [
        ("allocation", !old.allocation.is_empty()),
        ("host_budgets", !old.host_budgets.is_empty()),
        ("bays", old.bays.is_some()),
        ("capacity", old.capacity.is_some()),
        ("feed_limit", old.feed_limit.is_some()),
        ("automaton", old.automaton.is_some()),
        ("admits_with", old.admits_with.is_some()),
        ("trust_boundary", old.trust_boundary.is_some()),
    ];
    let named: Vec<&str> = works.iter().filter(|(_, d)| *d).map(|(f, _)| *f).collect();
    if !named.is_empty() {
        return refused(format!(
            "`{from}` declares {}, and work open there is recorded under its name",
            named.join(", ")
        ));
    }
    Ok(old.clone())
}

/// The refusal a judged write answers with: the row, and what
/// writing it into the tree as it stands would break.
fn judged_refusal(spec: &StationSpec, why: &str) -> StationError {
    StationError::Conflict(format!(
        "{}@v{} refused at its write: against the active tree as it stands now, \
         it would leave {why}",
        spec.name, spec.version
    ))
}

/// The order every adapter hands active station rows back in: by name,
/// byte by byte — the in-memory adapter sorts by it, and Postgres reads
/// `ORDER BY name COLLATE "C"` (`active_rows_in`, backlog be459ab9; the
/// adapters-agree suite holds the two equal). It is not cosmetic: a
/// reader resolving an id two active rows declare takes the FIRST in
/// this order ([`crate::station_tree::by_id`]), so a tree judged in any
/// other order can resolve a parent to a row no reader of the registry
/// does (review 062313bc B1, backlog 713cf842).
pub fn row_order(a: &StationSpec, b: &StationSpec) -> std::cmp::Ordering {
    a.name.as_bytes().cmp(b.name.as_bytes())
}

/// The row a declared write stores for `spec`: ACTIVE whatever status the
/// spec carries, created `now`. Both adapters store exactly this, and the
/// station seed judges a write as this row (review 062313bc B1), so the
/// tree it judges is the tree the write leaves.
pub fn as_declared_stored(mut spec: StationSpec, now: DateTime<Utc>) -> StationSpec {
    spec.status = WorkflowStatus::Active;
    spec.created_at = now;
    spec
}

// ---------------------------------------------------------------------------
// In-memory adapter
// ---------------------------------------------------------------------------

/// The rows of an in-memory station registry: its own, and those a pool
/// registry bound to it ([`crate::pools::InMemoryPools::with_stations`])
/// holds still through a judged write.
pub(crate) type StationRows = Arc<Mutex<HashMap<(String, i32), StationSpec>>>;

/// The active rows of such a store, in the order
/// [`StationRegistry::list_active`] answers.
pub(crate) fn active_rows(rows: &HashMap<(String, i32), StationSpec>) -> Vec<StationSpec> {
    let mut active: Vec<StationSpec> = rows
        .values()
        .filter(|r| r.status == WorkflowStatus::Active)
        .cloned()
        .collect();
    active.sort_by(row_order);
    active
}

pub struct InMemoryStations {
    rows: StationRows,
    // Only read or written with `rows` held, alongside the draft.
    draft_authors: Mutex<HashMap<(String, i32), String>>,
    /// The automations registry an equipment station's automaton is
    /// judged against at publish (backlog d0cf2cdc) — the double's
    /// stand-in for the `automation_actors` table the Pg adapter reads.
    automations: Option<Arc<dyn crate::agents::AgentsRegistry>>,
    workflows: Option<Arc<dyn crate::registry::WorkflowRegistry>>,
    /// The store of the pools a judged write shows its judge, the double's
    /// stand-in for the `resource_pools` table. It is the pool registry's
    /// own store, locked after `rows` and until the write is done, as the Pg
    /// adapter holds that table. Unbound, a judged write is refused: an
    /// empty view would call every pool undeclared (review 8e146810, F1).
    pools: Option<crate::pools::PoolRows>,
    /// What the Pg adapter records into `event_outbox` inside the
    /// row transaction, this adapter collects here — same events at
    /// the same write points, so tests assert the event contract
    /// through the port without a database.
    recorded: Arc<Mutex<Vec<boss_core::event::Event>>>,
}

impl Default for InMemoryStations {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryStations {
    pub fn new() -> Self {
        Self {
            rows: Arc::new(Mutex::new(HashMap::new())),
            draft_authors: Mutex::new(HashMap::new()),
            automations: None,
            workflows: None,
            pools: None,
            recorded: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn with_automations(mut self, automations: Arc<dyn crate::agents::AgentsRegistry>) -> Self {
        self.automations = Some(automations);
        self
    }

    pub fn with_pools(mut self, pools: &crate::pools::InMemoryPools) -> Self {
        self.pools = Some(pools.rows());
        self
    }

    /// This registry's store, for the pool registry bound to it.
    pub(crate) fn rows(&self) -> StationRows {
        self.rows.clone()
    }

    /// The bound pools, held still until the guard is dropped. Asked for
    /// with `rows` held: a station write and a pool write both take the
    /// stations first, so neither can wait on the other in a ring.
    fn hold_the_pools(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, crate::pools::State>, StationError> {
        self.pools
            .as_ref()
            .ok_or_else(|| {
                StationError::Storage(
                    "this in-memory station registry is bound to no pools \
                     (InMemoryStations::with_pools), so it cannot judge a write against them"
                        .into(),
                )
            })?
            .lock()
            .map_err(|error| StationError::Storage(error.to_string()))
    }

    pub fn with_admission_workflows(
        mut self,
        workflows: Arc<dyn crate::registry::WorkflowRegistry>,
    ) -> Self {
        self.workflows = Some(workflows);
        self
    }

    /// Promote the named draft, asking `judge` when there is one.
    async fn promote(
        &self,
        name: &str,
        version: i32,
        actor: &boss_core::actor::ActorId,
        judge: Option<&TreeChangeJudge<'_>>,
    ) -> Result<StationSpec, StationError> {
        // Read the automations registry before taking the station writer
        // mutex; judge the actual promoted draft below (backlog d0cf2cdc).
        let automations = self.automation_ids().await;
        let workflows = self.lock_admission_workflows()?;
        let mut rows = self.rows.lock().unwrap();
        let newest = crate::declared_version::newest(
            rows.values()
                .filter(|row| row.name == name)
                .map(|row| row.version),
        );
        require_latest_draft(name, version, newest)?;
        let latest_draft = rows
            .get(&(name.to_string(), version))
            .filter(|r| r.status == WorkflowStatus::Draft)
            .cloned()
            .ok_or_else(|| {
                StationError::NotFound(format!("no draft to publish for station: {name}"))
            })?;
        let key = (latest_draft.name.clone(), latest_draft.version);
        {
            let authors = self
                .draft_authors
                .lock()
                .map_err(|e| StationError::Storage(e.to_string()))?;
            require_draft_author(name, version, authors.get(&key).map(String::as_str), actor)?;
        }

        // The viability gate, against the row this call actually
        // promotes — not a copy re-read by the caller, which could
        // race a concurrent author. Same placement as the Workflow
        // registry's, for the same reason. Its edges are judged against
        // the active rows under the same lock (backlog 5b80b9f4).
        let active: Vec<StationSpec> = rows
            .values()
            .filter(|r| r.status == WorkflowStatus::Active)
            .cloned()
            .collect();
        let ever_live = rows
            .values()
            .any(|r| r.name == name && r.status != WorkflowStatus::Draft);
        // Another name's retired row holding this draft's id.
        let retired_as = rows
            .values()
            .filter(|r| r.status == WorkflowStatus::Retired && r.name != name)
            .filter(|r| r.id.is_some() && r.id == latest_draft.id)
            .map(|r| r.name.as_str())
            .min();
        checked_station_publish_incumbent(&latest_draft, &active, ever_live, retired_as)?;
        let registered = if latest_draft.automaton.is_some() {
            automations?
        } else {
            Vec::new()
        };
        gate_publish(&latest_draft, &active, &registered).map_err(StationError::Unviable)?;
        Self::check_admission(&latest_draft, workflows.as_deref())?;
        // Held from here until the promotion is recorded.
        let _pools = match judge {
            Some(judge) => {
                let pools = self.hold_the_pools()?;
                judge_promotion(&latest_draft, &active, &pools.active(), judge)?;
                Some(pools)
            }
            None => None,
        };

        for ((n, _), row) in rows.iter_mut() {
            if n == name && row.status == WorkflowStatus::Active {
                row.status = WorkflowStatus::Retired;
            }
        }
        let row = rows.get_mut(&key).unwrap();
        row.status = WorkflowStatus::Active;
        let promoted = row.clone();
        self.record(crate::events::station_registry_event(
            crate::events::STATION_PUBLISHED,
            actor,
            &promoted,
        ));
        Ok(promoted)
    }

    /// The declared write both port methods make: `from` is the name a
    /// renamed station gives up, `None` for a row that keeps its own.
    fn write_declared(
        &self,
        spec: StationSpec,
        from: Option<&str>,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
        judge: &TreeJudge<'_>,
    ) -> Result<StationSpec, StationError> {
        window_column(&spec)?;
        crate::station_lint::gate_active(&spec).map_err(StationError::Unviable)?;
        let workflows = self.lock_admission_workflows()?;
        Self::check_admission(&spec, workflows.as_deref())?;
        let mut rows = self.rows.lock().unwrap();
        let key = (spec.name.clone(), spec.version);
        // The floor, under the one lock every write takes — the Pg
        // adapter's rule (backlog df793bd7).
        let newest = crate::declared_version::newest(
            rows.keys()
                .filter(|(n, _)| *n == spec.name)
                .map(|(_, v)| *v),
        );
        if spec.version <= newest {
            return Err(StationError::Conflict(crate::declared_version::not_above(
                &spec.name,
                spec.version,
                newest,
            )));
        }
        // The tree as it stands, under the same lock (review a6433bff B1).
        let mut active: Vec<StationSpec> = rows
            .values()
            .filter(|r| r.status == WorkflowStatus::Active)
            .cloned()
            .collect();
        active.sort_by(row_order);
        // The predecessor's id, under the same lock (backlog a215ade3).
        let renamed = validate_station_ids_kept(std::slice::from_ref(&spec), &active);
        if !renamed.is_empty() {
            return Err(StationError::Unviable(renamed));
        }
        let old = from
            .map(|from| checked_rename(&spec, from, &active))
            .transpose()?;
        judge(&active).map_err(|why| judged_refusal(&spec, &why))?;
        for ((n, _), row) in rows.iter_mut() {
            if (*n == spec.name || Some(n.as_str()) == from) && row.status == WorkflowStatus::Active
            {
                row.status = WorkflowStatus::Retired;
            }
        }
        let spec = as_declared_stored(spec, now);
        rows.insert(key, spec.clone());
        drop(rows);
        if let Some(mut old) = old {
            old.status = WorkflowStatus::Retired;
            self.record(crate::events::station_registry_event(
                crate::events::STATION_RETIRED,
                actor,
                &old,
            ));
        }
        self.record(crate::events::station_registry_event(
            crate::events::STATION_PUBLISHED,
            actor,
            &spec,
        ));
        Ok(spec)
    }

    /// Retire the active row, asking `judge` when there is one.
    fn close(
        &self,
        name: &str,
        actor: &boss_core::actor::ActorId,
        judge: Option<&TreeChangeJudge<'_>>,
    ) -> Result<(), StationError> {
        let mut rows = self.rows.lock().unwrap();
        let active: Vec<StationSpec> = rows
            .values()
            .filter(|r| r.status == WorkflowStatus::Active)
            .cloned()
            .collect();
        if !active.iter().any(|r| r.name == name) {
            // Idempotent — nothing to do, so nothing to record.
            return Ok(());
        }
        // Held from here until the retirement is recorded.
        let _pools = match judge {
            Some(judge) => {
                let pools = self.hold_the_pools()?;
                judge_retirement(name, &active, &pools.active(), judge)?;
                Some(pools)
            }
            None => None,
        };
        let mut retired: Option<StationSpec> = None;
        for ((n, _), row) in rows.iter_mut() {
            if n == name && row.status == WorkflowStatus::Active {
                row.status = WorkflowStatus::Retired;
                retired = Some(row.clone());
            }
        }
        if let Some(spec) = retired {
            self.record(crate::events::station_registry_event(
                crate::events::STATION_RETIRED,
                actor,
                &spec,
            ));
        }
        Ok(())
    }

    fn lock_admission_workflows(
        &self,
    ) -> Result<Option<Box<dyn crate::registry::WorkflowSelectionRows + '_>>, StationError> {
        // The native claim takes these same writer guards in Workflow,
        // then Station order. Keep that order when publishing.
        self.workflows
            .as_ref()
            .map(|workflows| workflows.lock_active_selection_rows())
            .transpose()
            .map_err(|e| StationError::Storage(e.to_string()))
    }

    fn check_admission(
        spec: &StationSpec,
        workflows: Option<&dyn crate::registry::WorkflowSelectionRows>,
    ) -> Result<(), StationError> {
        if spec.admits_with.is_none() {
            return Ok(());
        }
        let workflows = workflows
            .ok_or_else(|| StationError::Storage("workflow registry unavailable".into()))?;
        judge_admission(spec, workflows.rows())
            .map_err(|problem| StationError::Unviable(vec![problem]))
    }

    /// Every event a write method recorded, in write order — the
    /// in-memory stand-in for `SELECT ... FROM event_outbox`.
    pub fn recorded_events(&self) -> Vec<boss_core::event::Event> {
        self.recorded.lock().unwrap().clone()
    }

    fn record(&self, event: boss_core::event::Event) {
        self.recorded.lock().unwrap().push(event);
    }

    /// Seed helper for tests. Inserts as-is without versioning logic.
    pub fn seed(&self, spec: StationSpec) -> Result<(), StationError> {
        let mut rows = self.rows.lock().unwrap();
        if rows.contains_key(&(spec.name.clone(), spec.version)) {
            return Err(StationError::Conflict(format!(
                "row already exists: {}@{}",
                spec.name, spec.version
            )));
        }
        rows.insert((spec.name.clone(), spec.version), spec);
        Ok(())
    }

    /// Every automation id the wired registry holds, or why it cannot be
    /// read — never an empty list standing in for a registry not wired.
    async fn automation_ids(&self) -> Result<Vec<String>, StationError> {
        let registry = self
            .automations
            .as_ref()
            .ok_or_else(|| StationError::Storage("automation registry unavailable".into()))?;
        let rows = registry
            .list_automations()
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;
        Ok(rows.into_iter().map(|a| a.id).collect())
    }

    fn snapshot(&self) -> Vec<StationSpec> {
        self.rows.lock().unwrap().values().cloned().collect()
    }
}

#[async_trait]
impl StationRegistry for InMemoryStations {
    async fn admission_problem(
        &self,
        spec: &StationSpec,
    ) -> Result<Option<crate::station_lint::StationLintError>, StationError> {
        let workflows = self.lock_admission_workflows()?;
        refused_problem(Self::check_admission(spec, workflows.as_deref()))
    }

    async fn registered_automatons(&self, spec: &StationSpec) -> Result<Vec<String>, StationError> {
        let Some(automaton) = spec.automaton.as_deref() else {
            return Ok(Vec::new());
        };
        Ok(self
            .automation_ids()
            .await?
            .into_iter()
            .filter(|id| id == automaton)
            .collect())
    }
    fn try_lock_active_selection_rows(
        &self,
    ) -> Result<Option<Box<dyn StationSelectionRows + '_>>, crate::port::JobsError> {
        let guard = match self.rows.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(crate::port::JobsError::Storage(
                    "station selection lock poisoned".into(),
                ));
            }
        };
        let mut active: Vec<_> = guard
            .values()
            .filter(|row| row.status == WorkflowStatus::Active)
            .cloned()
            .collect();
        active.sort_by(row_order);
        Ok(Some(Box::new(LockedStationSelectionRows {
            _guard: guard,
            active,
        })))
    }
    fn lock_active_selection_rows(
        &self,
    ) -> Result<Box<dyn StationSelectionRows + '_>, crate::port::JobsError> {
        let guard = self.rows.lock().map_err(|_| {
            crate::port::JobsError::Storage("station selection lock poisoned".into())
        })?;
        let mut active: Vec<_> = guard
            .values()
            .filter(|row| row.status == WorkflowStatus::Active)
            .cloned()
            .collect();
        active.sort_by(row_order);
        Ok(Box::new(LockedStationSelectionRows {
            _guard: guard,
            active,
        }))
    }
    async fn get_active(&self, name: &str) -> Result<StationSpec, StationError> {
        self.snapshot()
            .into_iter()
            .find(|r| r.name == name && r.status == WorkflowStatus::Active)
            .ok_or_else(|| StationError::NotFound(format!("no active station: {name}")))
    }

    async fn get_version(&self, name: &str, version: i32) -> Result<StationSpec, StationError> {
        self.rows
            .lock()
            .unwrap()
            .get(&(name.to_string(), version))
            .cloned()
            .ok_or_else(|| StationError::NotFound(format!("{name}@v{version}")))
    }

    async fn list_active(&self) -> Result<Vec<StationSpec>, StationError> {
        Ok(active_rows(&self.rows.lock().unwrap()))
    }

    async fn list_versions(&self, name: &str) -> Result<Vec<StationSpec>, StationError> {
        let mut rows: Vec<StationSpec> = self
            .snapshot()
            .into_iter()
            .filter(|r| r.name == name)
            .collect();
        rows.sort_by_key(|r| r.version);
        Ok(rows)
    }

    async fn lineage_names(&self) -> Result<Vec<String>, StationError> {
        let names: std::collections::BTreeSet<String> =
            self.snapshot().into_iter().map(|r| r.name).collect();
        Ok(names.into_iter().collect())
    }

    async fn create_draft(
        &self,
        mut spec: StationSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        window_column(&spec)?;
        let mut rows = self.rows.lock().unwrap();
        let newest = crate::declared_version::newest(
            rows.values()
                .filter(|row| row.name == spec.name)
                .map(|row| row.version),
        );
        spec.version = newest + 1;
        spec.status = WorkflowStatus::Draft;
        spec.created_at = now;
        let key = (spec.name.clone(), spec.version);
        self.draft_authors
            .lock()
            .map_err(|e| StationError::Storage(e.to_string()))?
            .insert(key.clone(), actor.to_string());
        rows.insert(key, spec.clone());
        self.record(crate::events::station_registry_event(
            crate::events::STATION_DRAFT_SAVED,
            actor,
            &spec,
        ));
        Ok(spec)
    }

    async fn publish_draft(
        &self,
        name: &str,
        version: i32,
        actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        self.promote(name, version, actor, None).await
    }

    async fn publish_draft_judged(
        &self,
        name: &str,
        version: i32,
        actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
        judge: &TreeChangeJudge<'_>,
    ) -> Result<StationSpec, StationError> {
        self.promote(name, version, actor, Some(judge)).await
    }

    async fn retire(
        &self,
        name: &str,
        actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
    ) -> Result<(), StationError> {
        self.close(name, actor, None)
    }

    async fn retire_judged(
        &self,
        name: &str,
        actor: &boss_core::actor::ActorId,
        _now: DateTime<Utc>,
        judge: &TreeChangeJudge<'_>,
    ) -> Result<(), StationError> {
        self.close(name, actor, Some(judge))
    }

    async fn publish_declared(
        &self,
        spec: StationSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
    ) -> Result<StationSpec, StationError> {
        self.publish_declared_judged(spec, actor, now, &|_| Ok(()))
            .await
    }

    async fn publish_declared_judged(
        &self,
        spec: StationSpec,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
        judge: &TreeJudge<'_>,
    ) -> Result<StationSpec, StationError> {
        self.write_declared(spec, None, actor, now, judge)
    }

    async fn rename_declared_judged(
        &self,
        spec: StationSpec,
        from: &str,
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
        judge: &TreeJudge<'_>,
    ) -> Result<StationSpec, StationError> {
        self.write_declared(spec, Some(from), actor, now, judge)
    }

    async fn publish_linked_pair_judged(
        &self,
        changes: [LinkedStationVersion; 2],
        actor: &boss_core::actor::ActorId,
        now: DateTime<Utc>,
        judge: &TreeJudge<'_>,
    ) -> Result<[StationSpec; 2], StationError> {
        validate_linked_pair(&changes)?;
        let workflows = self.lock_admission_workflows()?;
        let mut rows = self
            .rows
            .lock()
            .map_err(|_| StationError::Storage("station registry lock was poisoned".into()))?;
        let newest = changes.each_ref().map(|change| {
            crate::declared_version::newest(
                rows.keys()
                    .filter(|(name, _)| name == &change.declaration.name)
                    .map(|(_, version)| *version),
            )
        });
        let active: Vec<_> = rows
            .values()
            .filter(|row| row.status == WorkflowStatus::Active)
            .cloned()
            .collect();
        let published = match plan_linked_pair(&active, newest, changes, now, judge)? {
            LinkedPublication::Replay(rows) => return Ok(rows),
            LinkedPublication::Write(rows) => rows,
        };
        for spec in &published {
            Self::check_admission(spec, workflows.as_deref())?;
        }
        let mut recorded = self
            .recorded
            .lock()
            .map_err(|_| StationError::Storage("station event lock was poisoned".into()))?;
        for row in rows.values_mut() {
            if row.status == WorkflowStatus::Active
                && published.iter().any(|spec| spec.name == row.name)
            {
                row.status = WorkflowStatus::Retired;
            }
        }
        for spec in &published {
            rows.insert((spec.name.clone(), spec.version), spec.clone());
        }
        recorded.extend(published.iter().map(|spec| {
            crate::events::station_registry_event(crate::events::STATION_PUBLISHED, actor, spec)
        }));
        Ok(published)
    }
}

// ---------------------------------------------------------------------------
// Postgres adapter
// ---------------------------------------------------------------------------

#[cfg(feature = "postgres")]
mod pg {
    use super::*;
    use sqlx::PgPool;

    /// The automation id `spec` names, if a row of `automation_actors`
    /// holds it — read FOR SHARE inside the publish,
    /// so the row it was judged against stands until the flip commits
    /// (backlog d0cf2cdc).
    async fn registered_automatons_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        spec: &StationSpec,
    ) -> Result<Vec<String>, StationError> {
        let Some(automaton) = &spec.automaton else {
            return Ok(Vec::new());
        };
        let held: Option<String> =
            sqlx::query_scalar("SELECT id FROM automation_actors WHERE id = $1 FOR SHARE")
                .bind(automaton)
                .fetch_optional(&mut **tx)
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
        Ok(held.into_iter().collect())
    }

    pub struct PgStations {
        pool: PgPool,
    }

    /// [`judge_admission`] against the live protocols `conn` reads. The
    /// active versions cannot be retired between this read and the
    /// station publication that relies on it.
    ///
    /// A publication calls this holding a write lock on `stations`
    /// (backlog f141e0c4). A workflow publication the duties bind locks
    /// that table SHARE before it reads the roster, so the two take turns
    /// and the second judges what the first committed. It holds
    /// `workflows` first, the Workflow then Station order the native
    /// claim keeps; this read takes only row locks there.
    async fn judge_admission_in(
        conn: &mut sqlx::PgConnection,
        spec: &StationSpec,
    ) -> Result<(), StationError> {
        let Some(kind) = spec.admits_with.as_deref() else {
            return Ok(());
        };
        let mut active = Vec::new();
        let default = crate::station_frames::DEFAULT_ADMISSION_WORKFLOW;
        for kind in std::collections::BTreeSet::from([kind, default]) {
            active.extend(
                crate::registry::active_workflow_in(&mut *conn, kind, true)
                    .await
                    .map_err(|error| StationError::Storage(error.to_string()))?,
            );
        }
        judge_admission(spec, &active).map_err(|problem| StationError::Unviable(vec![problem]))
    }

    pub(crate) async fn active_rows_in<'e, E>(exec: E) -> Result<Vec<StationSpec>, StationError>
    where
        E: sqlx::Executor<'e, Database = sqlx::Postgres>,
    {
        // BYTE order, `COLLATE "C"`: the port promises "name-ordered",
        // and a bare `ORDER BY name` sorts by the database's locale,
        // which ignores `-` at first level — `suite-ab` listed before
        // `suite-a-z` here and after it in the double. Byte order is
        // the one both adapters can hold (backlog be459ab9, found by
        // the adapters-agree suite; the Workflow and credentials
        // registries were fixed the same way).
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "{SELECT} WHERE status = 'active' ORDER BY name COLLATE \"C\""
        ))
        .fetch_all(exec)
        .await
        .map_err(|e| StationError::Storage(e.to_string()))?;
        rows.into_iter().map(row_to_spec).collect()
    }

    /// Hold the station tree still for one write, and read the active pools
    /// it is judged by. THE ORDER, `stations` then `resource_pools`, is the
    /// one every writer of both keeps (backlog 2e49ef93; review aee80c64,
    /// A2):
    ///
    /// - A judged pool write (`crate::pools`) locks `stations` SHARE before
    ///   its pool's lineage and before it writes a pool row, so whichever of
    ///   the two locks `stations` first commits before the other reads.
    /// - Any other pool write holds a lineage and a pool row and never asks
    ///   for `stations`, so the wait below always ends.
    /// - A claim only reads `resource_pools`, which SHARE admits.
    async fn lock_the_tree_in(
        tx: &mut sqlx::PgConnection,
    ) -> Result<Vec<crate::pools::PoolSpec>, StationError> {
        for lock in [
            "LOCK TABLE stations IN SHARE ROW EXCLUSIVE MODE",
            "LOCK TABLE resource_pools IN SHARE MODE",
        ] {
            sqlx::query(lock)
                .execute(&mut *tx)
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
        }
        crate::pools::active_rows_in(&mut *tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))
    }

    /// Freeze the current declaration by stable id until the accepting
    /// transaction has recorded the workflow and its steps.
    pub(crate) async fn lock_active_by_id(
        tx: &mut sqlx::PgConnection,
        id: &str,
    ) -> Result<StationSpec, StationError> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "{SELECT} WHERE id = $1 AND status = 'active' LIMIT 2 FOR SHARE"
        ))
        .bind(id)
        .fetch_all(tx)
        .await
        .map_err(|error| StationError::Storage(error.to_string()))?;
        let [row] = <[Row; 1]>::try_from(rows).map_err(|rows: Vec<Row>| {
            if rows.is_empty() {
                StationError::NotFound(format!("no active station id: {id}"))
            } else {
                StationError::Conflict(format!("ambiguous active station id: {id}"))
            }
        })?;
        row_to_spec(row)
    }

    impl PgStations {
        /// The declared write both port methods make: `from` is the name a
        /// renamed station gives up, `None` for a row that keeps its own.
        async fn write_declared(
            &self,
            spec: StationSpec,
            from: Option<&str>,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
            judge: &TreeJudge<'_>,
        ) -> Result<StationSpec, StationError> {
            // The viability gate before the transaction opens: an
            // unviable bundle row never occupies the ACTIVE slot, not
            // even for the length of a transaction.
            let window = window_column(&spec)?;
            crate::station_lint::gate_active(&spec).map_err(StationError::Unviable)?;

            // READ COMMITTED by name: the tree `judge` reads must be
            // read AFTER the lock below is granted, from a snapshot that
            // sees every write the lock waited for.
            let mut tx = self
                .pool
                .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;

            // THE FLOOR, inside the write (backlog df793bd7): the
            // newest version of the name, any status, read after every
            // other declared write of it has committed or waits behind
            // this one (`crate::declared_version`). The lineage lock it
            // takes comes BEFORE the table lock below: every claimant and
            // declared station publisher takes the lineage before any
            // table lock (`crate::step_executor::lock_bay_in_tx`,
            // f4479975), and one order is what keeps two of them from
            // each holding what the other waits for.
            let newest = crate::declared_version::lock_and_read_newest(
                &mut tx, "stations", "name", &spec.name,
            )
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;
            if spec.version <= newest {
                return Err(StationError::Conflict(crate::declared_version::not_above(
                    &spec.name,
                    spec.version,
                    newest,
                )));
            }

            // THE ONE LOCK EVERY DECLARED STATION WRITE TAKES (backlog
            // 713cf842, review a6433bff B1), so the tree `judge` reads
            // below is the tree this row lands in. SHARE ROW EXCLUSIVE
            // waits for every transaction that has written a station row
            // to commit, and holds off every other station write — each
            // needs ROW EXCLUSIVE, which it conflicts with — until this
            // one commits; it is self-conflicting, so two declared writes
            // take turns. Plain reads, and a claim's FOR SHARE on its
            // station row, do not conflict with it.
            sqlx::query("LOCK TABLE stations IN SHARE ROW EXCLUSIVE MODE")
                .execute(&mut *tx)
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;

            judge_admission_in(&mut tx, &spec).await?;

            // The tree as it stands, read under the lock above, so no
            // station write can land between this judgement and the
            // commit.
            let active = active_rows_in(&mut *tx).await?;
            // The predecessor's id, read under the same lock, so the row
            // this write retires is the row it was judged against
            // (backlog a215ade3).
            let renamed = validate_station_ids_kept(std::slice::from_ref(&spec), &active);
            if !renamed.is_empty() {
                return Err(StationError::Unviable(renamed));
            }
            let old = from
                .map(|from| checked_rename(&spec, from, &active))
                .transpose()?;
            judge(&active).map_err(|why| judged_refusal(&spec, &why))?;
            refuse_protocol_without_returned_outcomes(&mut tx, &spec, &active).await?;
            refuse_child_its_parent_does_not_route(&mut tx, &spec, &active).await?;

            let spec = as_declared_stored(spec, now);
            if let Some(mut old) = old {
                sqlx::query(
                    "UPDATE stations SET status = 'retired'
                     WHERE name = $1 AND status = 'active'",
                )
                .bind(&old.name)
                .execute(&mut *tx)
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
                old.status = WorkflowStatus::Retired;
                let event = crate::events::station_registry_event(
                    crate::events::STATION_RETIRED,
                    actor,
                    &old,
                );
                boss_events::outbox::record_event_in_tx(&mut tx, &event)
                    .await
                    .map_err(StationError::Storage)?;
            }
            replace_declared_in(&mut tx, &spec, window, actor).await?;
            tx.commit()
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
            Ok(spec)
        }

        pub fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        /// Save a parent routing draft under its immutable version. The
        /// caller supplies an authenticated author stamp. A later publish
        /// must revalidate against current contracts and judge authority
        /// before any declaration is eligible to route packets.
        pub async fn stage_routing_draft(
            &self,
            draft: &crate::station_routes::StationRouteSet,
            stamp: &boss_core::publisher::EventStamp,
        ) -> Result<uuid::Uuid, StationError> {
            use crate::events::STATION_ROUTING_DRAFT_SAVED;
            const SERIALIZATION_RETRIES: usize = 2;
            let id = routing_draft_id(&draft.parent, draft.version);
            let mut retries_remaining = SERIALIZATION_RETRIES;
            loop {
                // Each attempt validates against one registry snapshot and
                // serializes the absence check with the append.
                let mut tx = self
                    .pool
                    .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
                    .await
                    .map_err(|error| StationError::Storage(error.to_string()))?;
                if let Some(previous) = routing_draft_in(&mut *tx, id).await? {
                    return routing_draft_receipt(id, &previous, draft);
                }
                let stations = active_rows_in(&mut *tx).await?;
                let workflows = crate::registry::active_workflow_rows_in(&mut *tx, None)
                    .await
                    .map_err(|error| StationError::Storage(error.to_string()))?;
                draft
                    .validate(&stations, &workflows)
                    .map_err(StationError::Invalid)?;

                let mut event = stamp.event(
                    STATION_ROUTING_DRAFT_SAVED,
                    serde_json::json!({"declaration": draft}),
                );
                if event.source != "jobs"
                    || boss_core::partition::Partition::from_event_payload(&event.payload)
                        .fails_closed()
                {
                    return Err(StationError::Invalid(
                        "routing drafts require a real jobs service stamp".into(),
                    ));
                }
                event.id = id;
                let Some(write_error) = append_routing_event(tx, &event).await? else {
                    return Ok(id);
                };

                // Only a fresh read can settle the requested version after
                // the failed snapshot. SSI can abort independent drafts that
                // share an outbox index page, so retry serialization
                // failures without a recorded version in a new snapshot.
                if let Some(previous) = routing_draft_in(&self.pool, id).await? {
                    return routing_draft_receipt(id, &previous, draft);
                }
                if !is_serialization_failure(&write_error) || retries_remaining == 0 {
                    return Err(StationError::Storage(write_error.to_string()));
                }
                retries_remaining -= 1;
            }
        }

        /// Read an exact draft from the durable event, including after
        /// delivery moves the sole copy from the outbox to the audit log.
        pub async fn get_routing_draft(
            &self,
            parent: &str,
            version: i32,
        ) -> Result<Option<crate::station_routes::StationRouteSet>, StationError> {
            routing_draft_in(&self.pool, routing_draft_id(parent, version)).await
        }

        pub async fn prepare_routing_publication(
            &self,
            parent: &str,
            version: i32,
        ) -> Result<PreparedRoutingPublication, StationError> {
            let mut tx = self
                .pool
                .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .await
                .map_err(|error| StationError::Storage(error.to_string()))?;
            let prepared = prepare_routing_publication_in(&mut tx, parent, version).await?;
            tx.commit()
                .await
                .map_err(|error| StationError::Storage(error.to_string()))?;
            Ok(prepared)
        }

        pub async fn hold_routing_publication(
            &self,
            parent: &str,
            version: i32,
            draft_event: uuid::Uuid,
            stamp: &boss_core::publisher::EventStamp,
        ) -> Result<uuid::Uuid, StationError> {
            use crate::events::STATION_ROUTING_PUBLICATION_HELD;

            if draft_event != routing_draft_id(parent, version) {
                return Err(StationError::Conflict(format!(
                    "routing draft event does not match `{parent}` at v{version}"
                )));
            }
            let mut event = stamp.event(
                STATION_ROUTING_PUBLICATION_HELD,
                serde_json::json!({"draft_event": draft_event}),
            );
            if event.source != "jobs"
                || !boss_core::partition::Partition::from_event_payload(&event.payload).is_real()
            {
                return Err(StationError::Invalid(
                    "held routing publications require a real jobs service stamp".into(),
                ));
            }
            let id = held_publication_id(draft_event);
            event.id = id;
            let mut retries_remaining = 2;
            loop {
                let mut tx = self
                    .pool
                    .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
                    .await
                    .map_err(|error| StationError::Storage(error.to_string()))?;
                if held_routing_publication_exists(&mut *tx, id, draft_event).await? {
                    return Ok(id);
                }
                let prepared = prepare_routing_publication_in(&mut tx, parent, version).await?;
                if prepared.protected_destinations.is_empty() {
                    return Err(StationError::Invalid(
                        "a held routing publication requires a protected destination".into(),
                    ));
                }
                event.payload["protected_destinations"] =
                    serde_json::json!(prepared.protected_destinations);
                let Some(write_error) = append_routing_event(tx, &event).await? else {
                    return Ok(id);
                };
                if held_routing_publication_exists(&self.pool, id, draft_event).await? {
                    return Ok(id);
                }
                if !is_serialization_failure(&write_error) || retries_remaining == 0 {
                    return Err(StationError::Storage(write_error.to_string()));
                }
                retries_remaining -= 1;
            }
        }

        pub async fn publish_routing(
            &self,
            parent: &str,
            version: i32,
            draft_event: uuid::Uuid,
            stamp: &boss_core::publisher::EventStamp,
        ) -> Result<uuid::Uuid, StationError> {
            use crate::events::STATION_ROUTING_PUBLISHED;

            if draft_event != routing_draft_id(parent, version) {
                return Err(StationError::Conflict(format!(
                    "routing draft event does not match `{parent}` at v{version}"
                )));
            }
            let mut event = stamp.event(
                STATION_ROUTING_PUBLISHED,
                serde_json::json!({
                    "draft_event": draft_event,
                    "parent": parent,
                    "version": version,
                }),
            );
            if event.source != "jobs"
                || !boss_core::partition::Partition::from_event_payload(&event.payload).is_real()
            {
                return Err(StationError::Invalid(
                    "routing publications require a real jobs service stamp".into(),
                ));
            }
            let id = routing_publication_id(draft_event);
            event.id = id;
            let mut retries_remaining = 2;
            loop {
                let mut tx = self
                    .pool
                    .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
                    .await
                    .map_err(|error| StationError::Storage(error.to_string()))?;
                routing_goes_live_fence(&mut tx).await?;
                lock_routing_for_publication(&mut tx, parent).await?;
                if published_routing_exists(&mut *tx, id, draft_event).await? {
                    return Ok(id);
                }
                let live = live_routing_in(&mut tx, parent).await?;
                if let Some(live) = live.map(|(_, live)| live.version).filter(|v| *v >= version) {
                    return Err(StationError::Conflict(format!(
                        "`{parent}` routing v{live} is live; v{version} cannot replace it"
                    )));
                }
                let prepared = prepare_routing_publication_in(&mut tx, parent, version).await?;
                if !prepared.protected_destinations.is_empty() {
                    let named: Vec<String> = prepared
                        .protected_destinations
                        .iter()
                        .map(|(station, mark)| format!("{station} ({mark:?})"))
                        .collect();
                    return Err(StationError::Invalid(format!(
                        "`{parent}` v{version} routes into protected destination(s) {}: such a \
                         route is held for David and only his release activates it",
                        named.join(", ")
                    )));
                }
                let Some(write_error) = append_routing_event(tx, &event).await? else {
                    return Ok(id);
                };
                if published_routing_exists(&self.pool, id, draft_event).await? {
                    return Ok(id);
                }
                if !is_serialization_failure(&write_error) || retries_remaining == 0 {
                    return Err(StationError::Storage(write_error.to_string()));
                }
                retries_remaining -= 1;
            }
        }

        /// Make the HELD publication of the exact draft its parent's live
        /// route set on the platform owner's passkey approval (D9(d) of
        /// design ac03ddee, aae79d4d). The approval is read under lock and
        /// judged in the transaction that writes, before anything else is
        /// answered, so every receipt this returns stands on it; the
        /// caller's own identity is only the stamp's actor. The release
        /// writes the same publication receipt the ordinary door would
        /// (one per draft event), so the live reader, the frame pop and
        /// the retirement guard read it unchanged, and its `released`
        /// object names the held receipt, the approval, its approvers and
        /// the protected destinations as they stood at the release.
        pub async fn release_routing_publication(
            &self,
            parent: &str,
            version: i32,
            draft_event: uuid::Uuid,
            approval: uuid::Uuid,
            approvers: &[String],
            stamp: &boss_core::publisher::EventStamp,
        ) -> Result<crate::station_route_release::RoutingRelease, StationError> {
            use crate::events::STATION_ROUTING_PUBLISHED;
            use crate::station_route_release::RoutingRelease;

            if draft_event != routing_draft_id(parent, version) {
                return Err(StationError::Conflict(format!(
                    "routing draft event does not match `{parent}` at v{version}"
                )));
            }
            let mut event = stamp.event(
                STATION_ROUTING_PUBLISHED,
                serde_json::json!({
                    "draft_event": draft_event,
                    "parent": parent,
                    "version": version,
                }),
            );
            if event.source != "jobs"
                || !boss_core::partition::Partition::from_event_payload(&event.payload).is_real()
            {
                return Err(StationError::Invalid(
                    "routing releases require a real jobs service stamp".into(),
                ));
            }
            let id = routing_publication_id(draft_event);
            event.id = id;
            let held = held_publication_id(draft_event);
            let mut retries_remaining = 2;
            loop {
                let mut tx = self
                    .pool
                    .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
                    .await
                    .map_err(|error| StationError::Storage(error.to_string()))?;
                routing_goes_live_fence(&mut tx).await?;
                lock_routing_for_publication(&mut tx, parent).await?;
                let packet = crate::passkey_approval::read_in(&mut tx, approval)
                    .await
                    .map_err(|error| StationError::Storage(error.to_string()))?;
                let Some(packet) = packet else {
                    return Ok(RoutingRelease::NotApproved(format!(
                        "packet {approval} is not on the record"
                    )));
                };
                let released_by = match crate::station_route_release::judge(
                    &packet,
                    parent,
                    version,
                    draft_event,
                    approvers,
                ) {
                    Ok(by) => by,
                    Err(why) => return Ok(RoutingRelease::NotApproved(why)),
                };
                if let Some(released) = released_routing_in(&mut *tx, id, draft_event).await? {
                    return Ok(released);
                }
                let Some(held_for) = held_destinations_in(&mut *tx, held, draft_event).await?
                else {
                    return Err(StationError::Invalid(format!(
                        "`{parent}` v{version} has no held publication: a release makes a held \
                         route set live, and this one was never held"
                    )));
                };
                let live = live_routing_in(&mut tx, parent).await?;
                if let Some(live) = live.map(|(_, live)| live.version).filter(|v| *v >= version) {
                    return Err(StationError::Conflict(format!(
                        "`{parent}` routing v{live} is live; v{version} cannot replace it"
                    )));
                }
                let prepared = prepare_routing_publication_in(&mut tx, parent, version).await?;
                // The approval names the draft, the draft has one held
                // receipt, and that receipt names the protected scope the
                // owner was asked to release. A destination re-marked or
                // unmarked since is another scope: refuse it as stale
                // rather than credit the approval with what the registry
                // says now. The held id derives from the draft alone, so a
                // changed scope is a new draft version, held and approved
                // afresh (review fd47f1be F1).
                if prepared.protected_destinations != held_for {
                    return Err(StationError::Conflict(format!(
                        "`{parent}` v{version} was held for protected destination(s) {} \
                         (held receipt {held}), and the registry now marks {}: the scope \
                         changed since the hold, so this approval does not release it; stage \
                         a new version, hold it and ask for a fresh approval",
                        describe_marks(&held_for),
                        describe_marks(&prepared.protected_destinations),
                    )));
                }
                event.payload["released"] = serde_json::json!({
                    "held_event": held,
                    "approval": approval,
                    "by": released_by,
                    "protected_destinations": held_for,
                });
                let Some(write_error) = append_routing_event(tx, &event).await? else {
                    return Ok(RoutingRelease::Live {
                        event_id: id,
                        released_by,
                    });
                };
                if let Some(released) = released_routing_in(&self.pool, id, draft_event).await? {
                    return Ok(released);
                }
                if !is_serialization_failure(&write_error) || retries_remaining == 0 {
                    return Err(StationError::Storage(write_error.to_string()));
                }
                retries_remaining -= 1;
            }
        }

        pub async fn live_routing(
            &self,
            parent: &str,
        ) -> Result<Option<(uuid::Uuid, crate::station_routes::StationRouteSet)>, StationError>
        {
            let mut tx = self
                .pool
                .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .await
                .map_err(|error| StationError::Storage(error.to_string()))?;
            let live = live_routing_in(&mut tx, parent).await?;
            tx.commit()
                .await
                .map_err(|error| StationError::Storage(error.to_string()))?;
            Ok(live)
        }
    }

    fn routing_publication_id(draft_event: uuid::Uuid) -> uuid::Uuid {
        uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!("urn:boss:jobs:station-routing-published:{draft_event}").as_bytes(),
        )
    }

    fn held_publication_id(draft_event: uuid::Uuid) -> uuid::Uuid {
        uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!("urn:boss:jobs:station-routing-publication-held:{draft_event}").as_bytes(),
        )
    }

    /// The recorded publication of this draft as a release's answer, with
    /// the approvers its `released` object names (none when the ordinary
    /// door wrote it), or `None` when no publication is on the record.
    async fn released_routing_in<'e, E>(
        exec: E,
        id: uuid::Uuid,
        draft_event: uuid::Uuid,
    ) -> Result<Option<crate::station_route_release::RoutingRelease>, StationError>
    where
        E: sqlx::Executor<'e, Database = sqlx::Postgres>,
    {
        let Some(payload) =
            routing_event_in(exec, id, crate::events::STATION_ROUTING_PUBLISHED).await?
        else {
            return Ok(None);
        };
        if payload["draft_event"] != serde_json::json!(draft_event) {
            return Err(StationError::Storage(format!(
                "routing publication {id} has a different draft event"
            )));
        }
        let released_by = payload["released"]["by"]
            .as_array()
            .map(|by| {
                by.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Some(crate::station_route_release::RoutingRelease::Live {
            event_id: id,
            released_by,
        }))
    }

    /// The protected destinations, with their marks, that David's release
    /// of `publication` approved: the `released` object the release door
    /// wrote. Empty for a publication the ordinary door wrote, which
    /// approved no protected destination. A frame pop reads it for the
    /// publication it pinned (aae79d4d).
    pub(crate) async fn released_destinations_in(
        conn: &mut sqlx::PgConnection,
        publication: uuid::Uuid,
    ) -> Result<BTreeMap<String, StationTrustBoundary>, StationError> {
        let payload = routing_event_in(
            &mut *conn,
            publication,
            crate::events::STATION_ROUTING_PUBLISHED,
        )
        .await?
        .ok_or_else(|| {
            StationError::Storage(format!(
                "routing publication {publication} is not on the record"
            ))
        })?;
        match payload.get("released") {
            None => Ok(BTreeMap::new()),
            Some(released) => serde_json::from_value(released["protected_destinations"].clone())
                .map_err(|error| {
                    StationError::Storage(format!(
                        "routing publication {publication}: its release does not read: {error}"
                    ))
                }),
        }
    }

    async fn published_routing_exists<'e, E>(
        exec: E,
        id: uuid::Uuid,
        draft_event: uuid::Uuid,
    ) -> Result<bool, StationError>
    where
        E: sqlx::Executor<'e, Database = sqlx::Postgres>,
    {
        let Some(payload) =
            routing_event_in(exec, id, crate::events::STATION_ROUTING_PUBLISHED).await?
        else {
            return Ok(false);
        };
        if payload["draft_event"] != serde_json::json!(draft_event) {
            return Err(StationError::Storage(format!(
                "routing publication {id} has a different draft event"
            )));
        }
        Ok(true)
    }

    /// Read the newest published version and its draft in the caller's
    /// snapshot. The union keeps byte-identical relay copies as one receipt.
    pub(crate) async fn live_routing_in(
        conn: &mut sqlx::PgConnection,
        parent: &str,
    ) -> Result<Option<(uuid::Uuid, crate::station_routes::StationRouteSet)>, StationError> {
        use crate::events::STATION_ROUTING_PUBLISHED;

        let newest: Vec<(uuid::Uuid, serde_json::Value, Option<i32>)> = sqlx::query_as(
            "SELECT event_id, payload, (payload->>'version')::int AS route_version FROM (
                 SELECT event_id, source, payload FROM event_outbox
                  WHERE kind = $1 AND payload->>'parent' = $2
                 UNION
                 SELECT event_id, source, payload FROM audit_log
                  WHERE kind = $1 AND payload->>'parent' = $2
             ) published
              WHERE source = 'jobs'
              ORDER BY route_version DESC
              LIMIT 2",
        )
        .bind(STATION_ROUTING_PUBLISHED)
        .bind(parent)
        .fetch_all(&mut *conn)
        .await
        .map_err(|error| StationError::Storage(error.to_string()))?;
        let mut newest = newest.into_iter();
        let Some((id, selected, version)) = newest.next() else {
            return Ok(None);
        };
        let version = version.ok_or_else(|| {
            StationError::Storage(format!("routing publication {id} has no version"))
        })?;
        if let Some((other_id, _, other_version)) = newest.next()
            && other_version == Some(version)
        {
            return Err(StationError::Storage(format!(
                "routing parent `{parent}` v{version} has competing publication receipts {id} and {other_id}"
            )));
        }
        // A candidate located by parent/version still has to be one real
        // receipt by identity. This also checks copies outside that lookup.
        let payload = routing_event_in(&mut *conn, id, STATION_ROUTING_PUBLISHED)
            .await?
            .filter(|payload| payload == &selected)
            .ok_or_else(|| {
                StationError::Storage(format!("routing publication {id} changed during lookup"))
            })?;
        let draft_event: uuid::Uuid = serde_json::from_value(payload["draft_event"].clone())
            .map_err(|error| StationError::Storage(format!("routing publication {id}: {error}")))?;
        if routing_publication_id(draft_event) != id {
            return Err(StationError::Storage(format!(
                "routing publication {id} has a different receipt identity for draft {draft_event}"
            )));
        }
        let draft = routing_draft_in(&mut *conn, draft_event)
            .await?
            .ok_or_else(|| {
                StationError::Storage(format!(
                    "routing publication {id} names draft {draft_event}, which is not on the record"
                ))
            })?;
        if draft.parent != parent || serde_json::json!(draft.version) != payload["version"] {
            return Err(StationError::Storage(format!(
                "routing publication {id} disagrees with its draft {draft_event}"
            )));
        }
        Ok(Some((id, draft)))
    }

    /// A live `return` row names an outcome of the station's own return
    /// contract, and the station cannot drop that outcome while the row
    /// is live (design a46cd727 point 2). A raised contract is judged by
    /// `StationRoster::gate_return_transition`; this judges the other way
    /// to change the contract, a station row that admits with another
    /// protocol than the active row it replaces, or with none. A route set
    /// published in the same moment takes its turn on `stations`
    /// (`routing_goes_live_fence`), so the second judges the first.
    async fn refuse_protocol_without_returned_outcomes(
        conn: &mut sqlx::PgConnection,
        spec: &StationSpec,
        active: &[StationSpec],
    ) -> Result<(), StationError> {
        let Some(id) = spec.id.as_deref() else {
            return Ok(());
        };
        let kind = spec.admission_kind();
        if !active
            .iter()
            .any(|row| row.id.as_deref() == Some(id) && row.admission_kind() != kind)
        {
            return Ok(());
        }
        let Some((_, live)) = live_routing_in(&mut *conn, id).await? else {
            return Ok(());
        };
        if !live.rules.iter().any(|rule| rule.to == "return") {
            return Ok(());
        }
        let workflow = match kind {
            Some(kind) => crate::registry::active_workflow_in(&mut *conn, kind, true)
                .await
                .map_err(|error| StationError::Storage(error.to_string()))?,
            None => None,
        };
        let contract = workflow
            .map(|workflow| crate::station_returns::ReturnContract::read(&workflow))
            .transpose()
            .map_err(StationError::Invalid)?
            .flatten();
        let kept = |named: &str| {
            contract
                .iter()
                .flat_map(|contract| &contract.outcomes)
                .any(|outcome| outcome.outcome == named)
        };
        match live.return_row_without(kept) {
            None => Ok(()),
            Some(row) => Err(StationError::Conflict(format!(
                "station `{}` cannot admit with {}: {row}",
                spec.name,
                kind.map_or_else(
                    || "no protocol while a live route returns an outcome of its own".into(),
                    |kind| format!("`{kind}`, whose return contract lacks an outcome it returns")
                ),
            ))),
        }
    }

    /// A PARENT WHOSE ROUTES ARE LIVE ROUTES WHAT A NEW CHILD RETURNS
    /// (backlog 0287007a). A route set is judged for every child when it is
    /// published, and a raised contract when its protocol is; this is the
    /// third way a live route set comes to lack a row, a station row that
    /// adds a child, moves one or gives one another protocol. Its packets
    /// would return to a parent with no row for them and stand there.
    ///
    /// THE CHILD THAT CHANGES NEITHER IS NOT ASKED. A row that keeps its
    /// parent and its protocol opens no gap, and one that already stands
    /// there keeps its ordinary edits: when this landed Engineering held
    /// five standing children its live routes do not name (631e65d8), and
    /// refusing their next title or capacity would close nothing.
    ///
    /// IT ALSO KEEPS WHAT IT GUARANTEED (backlog c9627c3a). The rows route
    /// by an outcome's name, so a child naming another protocol whose
    /// outcome of that name guarantees less sends packets on without a
    /// field the parent's rows were made on. Each protocol this station
    /// admitted with under this parent is asked, not the last alone: a
    /// version between the two may have named none. A contract that weakens
    /// later is refused where its protocol is published.
    ///
    /// The caller holds a write lock on `stations`. A route set
    /// (`routing_goes_live_fence`) and a raised contract
    /// (`registry::hold_the_stations_in`) each hold that table SHARE to
    /// their commit, so of two that meet, the second judges what the first
    /// committed.
    async fn refuse_child_its_parent_does_not_route(
        conn: &mut sqlx::PgConnection,
        spec: &StationSpec,
        active: &[StationSpec],
    ) -> Result<(), StationError> {
        let (Some(parent), Some(kind)) = (spec.parent.as_deref(), spec.admission_kind()) else {
            return Ok(());
        };
        if active.iter().any(|row| {
            row.id == spec.id && row.parent == spec.parent && row.admission_kind() == Some(kind)
        }) {
            return Ok(());
        }
        let Some((_, live)) = live_routing_in(&mut *conn, parent).await? else {
            return Ok(());
        };
        let workflow = crate::registry::active_workflow_in(&mut *conn, kind, true)
            .await
            .map_err(|error| StationError::Storage(error.to_string()))?;
        live.judge_child(spec, workflow.as_slice()).map_err(|why| {
            StationError::Conflict(format!(
                "cannot publish station `{}` v{}: {why} (live routing v{}). Publish routes for \
                 what it returns first; a station not yet under `{parent}` can stand there \
                 `ad-hoc`, declaring no protocol, until they are live",
                spec.name, spec.version, live.version
            ))
        })?;
        let Some(next) = workflow
            .as_ref()
            .map(crate::station_returns::ReturnContract::read)
            .transpose()
            .map_err(StationError::Invalid)?
            .flatten()
        else {
            return Ok(());
        };
        match lost_since_an_earlier_protocol(conn, spec, parent, kind, &next).await? {
            None => Ok(()),
            Some(lost) => Err(StationError::Conflict(format!(
                "cannot publish station `{}` v{}: {lost}",
                spec.name, spec.version
            ))),
        }
    }

    /// What `next`, the return contract of protocol `kind`, withdraws from
    /// an outcome `station` returned to `parent` while it admitted with
    /// another protocol, in words; `None` when it keeps every field. Asked
    /// when the station names the protocol and again when that protocol
    /// raises its contract: one that returned no such outcome on the day it
    /// was named could take the name up later without the field (backlog
    /// c3a106b8).
    pub(crate) async fn lost_since_an_earlier_protocol(
        conn: &mut sqlx::PgConnection,
        station: &StationSpec,
        parent: &str,
        kind: &str,
        next: &crate::station_returns::ReturnContract,
    ) -> Result<Option<String>, StationError> {
        let stood: Vec<Row> = sqlx::query_as(&format!(
            "{SELECT} WHERE id = $1 AND parent = $2 AND status <> 'draft'"
        ))
        .bind(&station.id)
        .bind(parent)
        .fetch_all(&mut *conn)
        .await
        .map_err(|error| StationError::Storage(error.to_string()))?;
        let stood = stood
            .into_iter()
            .map(row_to_spec)
            .collect::<Result<Vec<_>, _>>()?;
        let earlier: std::collections::BTreeSet<&str> = stood
            .iter()
            .filter_map(StationSpec::admission_kind)
            .filter(|earlier| *earlier != kind)
            .collect();
        for earlier in earlier {
            let published = crate::registry::went_live_in(&mut *conn, earlier)
                .await
                .map_err(|error| StationError::Storage(error.to_string()))?;
            let lost = next
                .withdrawn_field(&published)
                .map_err(|why| StationError::Invalid(format!("protocol `{earlier}`: {why}")))?;
            if let Some((outcome, field)) = lost {
                return Ok(Some(format!(
                    "`{kind}` returns `{outcome}` without `{field}`, which station `{}` \
                     guaranteed under `{parent}` while it admitted with `{earlier}`; return it \
                     under a new outcome name `{parent}` routes",
                    station.name
                )));
            }
        }
        Ok(None)
    }

    /// Judge retirement from the same publication records as the live
    /// reader. A reference can survive a move to another parent, so the
    /// current station tree cannot narrow which route sets to read.
    async fn refuse_retirement_with_live_routes(
        conn: &mut sqlx::PgConnection,
        name: &str,
        station: &str,
    ) -> Result<(), StationError> {
        // One record this cannot read refuses every retirement, so the
        // refusal names the station it stopped and, where one is known,
        // the parent it stopped on (backlog ed8edb17).
        let unread = |cause: String| {
            StationError::Storage(format!("cannot retire station `{name}`: {cause}"))
        };
        let parents: Vec<Option<serde_json::Value>> = sqlx::query_scalar(
            "SELECT payload->'parent' FROM event_outbox WHERE kind = $1 AND source = 'jobs'
             UNION
             SELECT payload->'parent' FROM audit_log WHERE kind = $1 AND source = 'jobs'
             ORDER BY 1",
        )
        .bind(crate::events::STATION_ROUTING_PUBLISHED)
        .fetch_all(&mut *conn)
        .await
        .map_err(|error| unread(format!("routing publications could not be read: {error}")))?;

        for parent in &parents {
            let parent = parent
                .as_ref()
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| unread("a routing publication has no valid parent id".into()))?;
            let (_, live) = live_routing_in(conn, parent)
                .await
                .map_err(|error| match error {
                    StationError::Storage(why) => unread(format!(
                        "live routing for `{parent}` could not be read: {why}"
                    )),
                    other => other,
                })?
                .ok_or_else(|| {
                    unread(format!(
                        "live routing for `{parent}` could not be read: its publication is not \
                         on the record"
                    ))
                })?;
            if let Some(rule) = live.rules.iter().find(|rule| {
                live.parent == station
                    || rule.from == station
                    || (rule.to == station && rule.to != "return")
            }) {
                return Err(StationError::Conflict(format!(
                    "cannot retire station `{name}`: live routing for `{parent}` v{} names it \
                     in rule `{}` from `{}` to `{}`",
                    live.version, rule.outcome, rule.from, rule.to
                )));
            }
        }
        Ok(())
    }

    async fn prepare_routing_publication_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        parent: &str,
        version: i32,
    ) -> Result<PreparedRoutingPublication, StationError> {
        let draft_event = routing_draft_id(parent, version);
        let draft = routing_draft_in(&mut **tx, draft_event)
            .await?
            .ok_or_else(|| {
                StationError::NotFound(format!("routing draft for `{parent}` at v{version}"))
            })?;
        let stations = active_rows_in(&mut **tx).await?;
        let workflows = crate::registry::active_workflow_rows_in(&mut **tx, None)
            .await
            .map_err(|error| StationError::Storage(error.to_string()))?;
        draft
            .validate(&stations, &workflows)
            .map_err(StationError::Invalid)?;

        // A return pops the parent frame, so it does not admit into a child.
        let destinations: BTreeSet<_> = draft
            .rules
            .iter()
            .map(|rule| rule.to.as_str())
            .filter(|to| *to != "return")
            .collect();
        let protected_destinations = stations
            .into_iter()
            .filter_map(|row| {
                let id = row.id?;
                let boundary = row.trust_boundary?;
                destinations.contains(id.as_str()).then_some((id, boundary))
            })
            .collect();
        Ok(PreparedRoutingPublication {
            draft_event,
            draft,
            protected_destinations,
        })
    }

    /// A competing write leaves this transaction closed. The caller can
    /// inspect a fresh snapshot to settle the receipt.
    async fn append_routing_event(
        mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
        event: &boss_core::event::Event,
    ) -> Result<Option<sqlx::Error>, StationError> {
        use boss_events::outbox::{StageEventError, record_event_with_cause_in_tx};

        match record_event_with_cause_in_tx(&mut tx, event, None).await {
            Ok(()) => match tx.commit().await {
                Ok(()) => Ok(None),
                Err(error) if competing_routing_event_write(&error) => Ok(Some(error)),
                Err(error) => Err(StationError::Storage(error.to_string())),
            },
            Err(StageEventError::Database(error)) if competing_routing_event_write(&error) => {
                tx.rollback().await.map_err(|rollback| {
                    StationError::Storage(format!("{error}; rollback failed: {rollback}"))
                })?;
                Ok(Some(error))
            }
            Err(error) => Err(StationError::Storage(error.to_string())),
        }
    }

    fn competing_routing_event_write(error: &sqlx::Error) -> bool {
        is_serialization_failure(error)
            || error.as_database_error().is_some_and(|error| {
                error.is_unique_violation()
                    && error.table() == Some("event_outbox")
                    && error.constraint() == Some("event_outbox_event_id_key")
            })
    }

    /// A route set goes live only while no workflow publication is between
    /// its fence and its commit (aae79d4d). A child's changed return
    /// contract is accepted against its parent's live routes, judged
    /// under the workflow publication fence (SHARE ROW EXCLUSIVE on
    /// `workflows`); this SHARE lock conflicts with it, so the two
    /// judgements serialize instead of each reading the other's old
    /// version. Taken as the transaction's first statement, before its
    /// snapshot, so the route set is judged against the contract the
    /// fence's holder committed.
    ///
    /// `stations` is held the same way and for the same reason: a station
    /// publication judges the child it adds or moves against the live
    /// routes (`refuse_child_its_parent_does_not_route`, backlog 0287007a).
    /// LOCK TABLE takes them in the order written, `workflows` and then
    /// `stations`, the order a workflow publication keeps
    /// (`registry::hold_the_stations_in`). A station publication holding
    /// the second asks only for row locks on the first, which SHARE admits.
    async fn routing_goes_live_fence(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), StationError> {
        sqlx::query("LOCK TABLE workflows, stations IN SHARE MODE")
            .execute(&mut **tx)
            .await
            .map_err(|error| StationError::Storage(error.to_string()))?;
        Ok(())
    }

    /// ONE LOCK PER PARENT ORDERS A RETURN AND A PUBLICATION (e8ff389d).
    /// A returning child reads its parent's live routes and then records
    /// what it read; the publisher afterwards asks who stands there with
    /// no route. A return holds the parent's lock shared from its read to
    /// its commit and a publication holds it alone, so each return either
    /// reads the new set or has committed its wait before the set is live.
    /// A publication takes one parent's lock and no packet's, so it cannot
    /// wait in a circle with returns.
    const ROUTING_LOCK: &str = "jobs.station_routing";

    pub(crate) async fn lock_routing_for_return(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        parent: &str,
    ) -> Result<(), StationError> {
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtext($1), hashtext($2))")
            .bind(ROUTING_LOCK)
            .bind(parent)
            .execute(&mut **tx)
            .await
            .map_err(|error| StationError::Storage(error.to_string()))?;
        Ok(())
    }

    async fn lock_routing_for_publication(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        parent: &str,
    ) -> Result<(), StationError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2))")
            .bind(ROUTING_LOCK)
            .bind(parent)
            .execute(&mut **tx)
            .await
            .map_err(|error| StationError::Storage(error.to_string()))?;
        Ok(())
    }

    fn is_serialization_failure(error: &sqlx::Error) -> bool {
        error
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref()
            == Some("40001")
    }

    fn routing_draft_receipt(
        id: uuid::Uuid,
        recorded: &crate::station_routes::StationRouteSet,
        requested: &crate::station_routes::StationRouteSet,
    ) -> Result<uuid::Uuid, StationError> {
        if recorded == requested {
            Ok(id)
        } else {
            Err(StationError::Conflict(format!(
                "routing draft version {} for {} already has a different declaration",
                requested.version, requested.parent
            )))
        }
    }

    fn routing_draft_id(parent: &str, version: i32) -> uuid::Uuid {
        uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!("urn:boss:jobs:station-routing-draft:{version}:{parent}").as_bytes(),
        )
    }

    async fn routing_draft_in<'e, E>(
        exec: E,
        id: uuid::Uuid,
    ) -> Result<Option<crate::station_routes::StationRouteSet>, StationError>
    where
        E: sqlx::Executor<'e, Database = sqlx::Postgres>,
    {
        let Some(payload) =
            routing_event_in(exec, id, crate::events::STATION_ROUTING_DRAFT_SAVED).await?
        else {
            return Ok(None);
        };
        let draft: crate::station_routes::StationRouteSet =
            serde_json::from_value(payload["declaration"].clone())
                .map_err(|error| StationError::Storage(format!("routing draft {id}: {error}")))?;
        if routing_draft_id(&draft.parent, draft.version) != id {
            return Err(StationError::Storage(format!(
                "routing draft event {id} has a different parent or version"
            )));
        }
        Ok(Some(draft))
    }

    async fn held_routing_publication_exists<'e, E>(
        exec: E,
        id: uuid::Uuid,
        draft_event: uuid::Uuid,
    ) -> Result<bool, StationError>
    where
        E: sqlx::Executor<'e, Database = sqlx::Postgres>,
    {
        Ok(held_destinations_in(exec, id, draft_event).await?.is_some())
    }

    /// The protected destinations, with their marks, that the held
    /// publication `id` of `draft_event` was held for, or `None` when the
    /// draft was never held. The hold writes this map once and never
    /// again, so it is the scope a release of that draft may credit
    /// (review fd47f1be F1).
    async fn held_destinations_in<'e, E>(
        exec: E,
        id: uuid::Uuid,
        draft_event: uuid::Uuid,
    ) -> Result<Option<BTreeMap<String, StationTrustBoundary>>, StationError>
    where
        E: sqlx::Executor<'e, Database = sqlx::Postgres>,
    {
        let Some(payload) =
            routing_event_in(exec, id, crate::events::STATION_ROUTING_PUBLICATION_HELD).await?
        else {
            return Ok(None);
        };
        if payload["draft_event"] != serde_json::json!(draft_event) {
            return Err(StationError::Storage(format!(
                "held routing publication {id} has a different draft event"
            )));
        }
        let held: BTreeMap<String, StationTrustBoundary> =
            serde_json::from_value(payload["protected_destinations"].clone()).map_err(|error| {
                StationError::Storage(format!(
                    "held routing publication {id}: its protected destinations do not \
                         read: {error}"
                ))
            })?;
        if held.is_empty() {
            return Err(StationError::Storage(format!(
                "held routing publication {id} names no protected destination"
            )));
        }
        Ok(Some(held))
    }

    fn describe_marks(marks: &BTreeMap<String, StationTrustBoundary>) -> String {
        if marks.is_empty() {
            return "none".into();
        }
        marks
            .iter()
            .map(|(station, mark)| format!("{station} ({mark:?})"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    async fn routing_event_in<'e, E>(
        exec: E,
        id: uuid::Uuid,
        expected_kind: &str,
    ) -> Result<Option<serde_json::Value>, StationError>
    where
        E: sqlx::Executor<'e, Database = sqlx::Postgres>,
    {
        let records: Vec<(String, String, serde_json::Value)> = sqlx::query_as(
            "SELECT source, kind, payload FROM event_outbox WHERE event_id = $1
             UNION
             SELECT source, kind, payload FROM audit_log WHERE event_id = $1",
        )
        .bind(id)
        .fetch_all(exec)
        .await
        .map_err(|error| StationError::Storage(error.to_string()))?;
        match records.as_slice() {
            [] => Ok(None),
            [(source, kind, payload)]
                if source == "jobs"
                    && kind == expected_kind
                    && boss_core::partition::Partition::from_event_payload(payload).is_real() =>
            {
                Ok(Some(payload.clone()))
            }
            _ => Err(StationError::Storage(format!(
                "routing event {id} for {expected_kind} conflicts with the record"
            ))),
        }
    }

    #[derive(sqlx::FromRow)]
    struct Row {
        name: String,
        version: i32,
        status: String,
        title: String,
        kind: String,
        automaton: Option<String>,
        bays: Option<i32>,
        predicate: serde_json::Value,
        discipline: serde_json::Value,
        terminal_window_days: Option<i32>,
        capability: Option<serde_json::Value>,
        rollup_parent: Option<String>,
        floor: Option<serde_json::Value>,
        edges: Vec<String>,
        id: Option<String>,
        parent: Option<String>,
        mode: Option<String>,
        admits_with: Option<String>,
        trust_boundary: Option<sqlx::types::Json<StationTrustBoundary>>,
        host_budgets: sqlx::types::Json<BTreeMap<String, StationHostBudget>>,
        capacity: Option<i32>,
        allocation: serde_json::Value,
        borrow_limit: serde_json::Value,
        feed_limit: Option<i32>,
        feeds: Vec<String>,
        flow: Option<serde_json::Value>,
        still_bound: Option<serde_json::Value>,
        empty_recheck_minutes: Option<i32>,
        gate_move_after_minutes: Option<i32>,
        line: Option<String>,
        placement: Option<serde_json::Value>,
        lens: Option<serde_json::Value>,
        created_at: DateTime<Utc>,
    }

    fn row_to_spec(r: Row) -> Result<StationSpec, StationError> {
        let status = r
            .status
            .parse::<WorkflowStatus>()
            .map_err(StationError::Storage)?;
        let kind = r
            .kind
            .parse::<StationKind>()
            .map_err(StationError::Storage)?;
        let predicate: StationPredicate = serde_json::from_value(r.predicate)
            .map_err(|e| StationError::Storage(format!("stations.predicate: {e}")))?;
        let discipline: Vec<DisciplineKey> = serde_json::from_value(r.discipline)
            .map_err(|e| StationError::Storage(format!("stations.discipline: {e}")))?;
        let capability: Option<StationCapability> = r
            .capability
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| StationError::Storage(format!("stations.capability: {e}")))?;
        let lens: Option<StationLens> = r
            .lens
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| StationError::Storage(format!("stations.lens: {e}")))?;
        Ok(StationSpec {
            name: r.name,
            version: r.version,
            status,
            title: r.title,
            kind,
            automaton: r.automaton,
            bays: r.bays,
            predicate,
            discipline,
            // The column is INT (Postgres has no unsigned); a negative
            // value would be a nonsense window, so it reads as "no
            // window" rather than panicking a cast.
            terminal_window_days: r.terminal_window_days.and_then(|d| u32::try_from(d).ok()),
            capability,
            rollup_parent: r.rollup_parent,
            floor: r
                .floor
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| StationError::Storage(format!("stations.floor: {e}")))?,
            edges: r.edges,
            id: r.id,
            parent: r.parent,
            mode: r
                .mode
                .map(|m| m.parse::<StationMode>())
                .transpose()
                .map_err(StationError::Storage)?,
            admits_with: r.admits_with,
            trust_boundary: r.trust_boundary.map(|mark| mark.0),
            host_budgets: r.host_budgets.0,
            capacity: r.capacity,
            allocation: serde_json::from_value(r.allocation)
                .map_err(|e| StationError::Storage(format!("stations.allocation: {e}")))?,
            borrow_limit: serde_json::from_value(r.borrow_limit)
                .map_err(|e| StationError::Storage(format!("stations.borrow_limit: {e}")))?,
            feed_limit: r.feed_limit,
            feeds: r.feeds,
            flow: r
                .flow
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| StationError::Storage(format!("stations.flow: {e}")))?,
            still_bound: r
                .still_bound
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| StationError::Storage(format!("stations.still_bound: {e}")))?,
            // The column is INT with a CHECK above 0; anything else is a
            // row this build cannot read, refused rather than read as none.
            empty_recheck_minutes: r
                .empty_recheck_minutes
                .map(u32::try_from)
                .transpose()
                .map_err(|e| {
                    StationError::Storage(format!("stations.empty_recheck_minutes: {e}"))
                })?,
            // Refused rather than read as none, by the same rule.
            gate_move_after_minutes: r
                .gate_move_after_minutes
                .map(u32::try_from)
                .transpose()
                .map_err(|e| {
                    StationError::Storage(format!("stations.gate_move_after_minutes: {e}"))
                })?,
            line: r.line,
            placement: r
                .placement
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| StationError::Storage(format!("stations.placement: {e}")))?,
            lens,
            created_at: r.created_at,
        })
    }

    const SELECT: &str = "SELECT name, version, status, title, kind, predicate, discipline, \
                          terminal_window_days, capability, rollup_parent, \
                          lens, created_at, floor, automaton, bays, \
                          edges, id, parent, mode, capacity, allocation, line, \
                          placement, borrow_limit, feed_limit, feeds, flow, \
                          still_bound, admits_with, trust_boundary, host_budgets, \
                          empty_recheck_minutes, gate_move_after_minutes FROM stations";

    /// `placement` as its JSONB column holds it: `{x, y, w, h}`, or NULL
    /// for a row the view lays out on its fallback grid (backlog e3a927c3).
    fn placement_column(spec: &StationSpec) -> Option<serde_json::Value> {
        spec.placement
            .as_ref()
            .and_then(|p| serde_json::to_value(p).ok())
    }

    /// `flow` as its JSONB column holds it: the two marks, or NULL for a
    /// row whose flow its predicate counts (backlog 11fb5155).
    fn flow_column(spec: &StationSpec) -> Option<serde_json::Value> {
        spec.flow
            .as_ref()
            .and_then(|marks| serde_json::to_value(marks).ok())
    }

    /// `still_bound` as its JSONB column holds it: the bounds declared, or
    /// NULL for a row that declares none (backlog f54fa212).
    fn still_bound_column(spec: &StationSpec) -> Option<serde_json::Value> {
        spec.still_bound
            .as_ref()
            .and_then(|bound| serde_json::to_value(bound).ok())
    }

    /// `allocation` as its JSONB column holds it: an object of pool name to
    /// exact decimal string, `{}` for a row that allocates nothing (T2 of
    /// design 4b27a65a, backlog 3f58c823).
    fn allocation_column(spec: &StationSpec) -> serde_json::Value {
        serde_json::to_value(&spec.allocation).unwrap_or_default()
    }

    #[async_trait]
    impl StationRegistry for PgStations {
        async fn stage_routing_draft(
            &self,
            draft: &StationRouteSet,
            stamp: &boss_core::publisher::EventStamp,
        ) -> Result<uuid::Uuid, StationError> {
            PgStations::stage_routing_draft(self, draft, stamp).await
        }

        async fn get_routing_draft(
            &self,
            parent: &str,
            version: i32,
        ) -> Result<Option<StationRouteSet>, StationError> {
            PgStations::get_routing_draft(self, parent, version).await
        }

        async fn prepare_routing_publication(
            &self,
            parent: &str,
            version: i32,
        ) -> Result<PreparedRoutingPublication, StationError> {
            PgStations::prepare_routing_publication(self, parent, version).await
        }

        async fn hold_routing_publication(
            &self,
            parent: &str,
            version: i32,
            draft_event: uuid::Uuid,
            stamp: &boss_core::publisher::EventStamp,
        ) -> Result<uuid::Uuid, StationError> {
            PgStations::hold_routing_publication(self, parent, version, draft_event, stamp).await
        }

        async fn publish_routing(
            &self,
            parent: &str,
            version: i32,
            draft_event: uuid::Uuid,
            stamp: &boss_core::publisher::EventStamp,
        ) -> Result<uuid::Uuid, StationError> {
            PgStations::publish_routing(self, parent, version, draft_event, stamp).await
        }

        async fn release_routing_publication(
            &self,
            parent: &str,
            version: i32,
            draft_event: uuid::Uuid,
            approval: uuid::Uuid,
            approvers: &[String],
            stamp: &boss_core::publisher::EventStamp,
        ) -> Result<crate::station_route_release::RoutingRelease, StationError> {
            PgStations::release_routing_publication(
                self,
                parent,
                version,
                draft_event,
                approval,
                approvers,
                stamp,
            )
            .await
        }

        async fn live_routing(
            &self,
            parent: &str,
        ) -> Result<Option<(uuid::Uuid, StationRouteSet)>, StationError> {
            PgStations::live_routing(self, parent).await
        }

        async fn admission_problem(
            &self,
            spec: &StationSpec,
        ) -> Result<Option<crate::station_lint::StationLintError>, StationError> {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
            refused_problem(judge_admission_in(&mut conn, spec).await)
        }

        async fn registered_automatons(
            &self,
            spec: &StationSpec,
        ) -> Result<Vec<String>, StationError> {
            if spec.automaton.is_none() {
                return Ok(Vec::new());
            }
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
            registered_automatons_in(&mut tx, spec).await
        }
        async fn get_active(&self, name: &str) -> Result<StationSpec, StationError> {
            let row: Option<Row> =
                sqlx::query_as(&format!("{SELECT} WHERE name = $1 AND status = 'active'"))
                    .bind(name)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|e| StationError::Storage(e.to_string()))?;
            row.map(row_to_spec)
                .transpose()?
                .ok_or_else(|| StationError::NotFound(format!("no active station: {name}")))
        }

        async fn get_version(&self, name: &str, version: i32) -> Result<StationSpec, StationError> {
            let row: Option<Row> =
                sqlx::query_as(&format!("{SELECT} WHERE name = $1 AND version = $2"))
                    .bind(name)
                    .bind(version)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|e| StationError::Storage(e.to_string()))?;
            row.map(row_to_spec)
                .transpose()?
                .ok_or_else(|| StationError::NotFound(format!("{name}@v{version}")))
        }

        async fn list_active(&self) -> Result<Vec<StationSpec>, StationError> {
            active_rows_in(&self.pool).await
        }

        async fn list_versions(&self, name: &str) -> Result<Vec<StationSpec>, StationError> {
            let rows: Vec<Row> =
                sqlx::query_as(&format!("{SELECT} WHERE name = $1 ORDER BY version"))
                    .bind(name)
                    .fetch_all(&self.pool)
                    .await
                    .map_err(|e| StationError::Storage(e.to_string()))?;
            rows.into_iter().map(row_to_spec).collect()
        }

        async fn lineage_names(&self) -> Result<Vec<String>, StationError> {
            sqlx::query_scalar(
                "SELECT name FROM stations GROUP BY name ORDER BY name COLLATE \"C\"",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))
        }

        async fn create_draft(
            &self,
            mut spec: StationSpec,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
        ) -> Result<StationSpec, StationError> {
            let window = window_column(&spec)?;
            let mut tx = self
                .pool
                .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;

            let newest = crate::declared_version::lock_and_read_newest(
                &mut tx, "stations", "name", &spec.name,
            )
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;
            spec.version = newest + 1;
            spec.status = WorkflowStatus::Draft;
            spec.created_at = now;

            sqlx::query(
                "INSERT INTO stations
                    (name, version, status, title, kind, predicate, discipline,
                     terminal_window_days, capability, rollup_parent,
                     lens, created_at, floor, automaton, bays, edges,
                     id, parent, mode, capacity, allocation, line, placement,
                     borrow_limit, feed_limit, feeds, flow, still_bound, admits_with, trust_boundary,
                     host_budgets, empty_recheck_minutes, draft_author, gate_move_after_minutes)
                 VALUES ($1, $2, 'draft', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                         $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30,
                         $31, $32, $33)",
            )
            .bind(&spec.name)
            .bind(spec.version)
            .bind(&spec.title)
            .bind(spec.kind.as_str())
            .bind(serde_json::to_value(&spec.predicate).unwrap_or_default())
            .bind(serde_json::to_value(&spec.discipline).unwrap_or_default())
            .bind(window)
            .bind(
                spec.capability
                    .as_ref()
                    .map(|c| serde_json::to_value(c).unwrap_or_default()),
            )
            .bind(&spec.rollup_parent)
            .bind(
                spec.lens
                    .as_ref()
                    .map(|l| serde_json::to_value(l).unwrap_or_default()),
            )
            .bind(spec.created_at)
            .bind(
                spec.floor
                    .as_ref()
                    .map(|f| serde_json::json!({"row": f.row, "col": f.col})),
            )
            .bind(&spec.automaton)
            .bind(spec.bays)
            .bind(&spec.edges)
            .bind(&spec.id)
            .bind(&spec.parent)
            .bind(spec.mode.map(|m| m.as_str()))
            .bind(spec.capacity)
            .bind(allocation_column(&spec))
            .bind(&spec.line)
            .bind(placement_column(&spec))
            .bind(serde_json::to_value(&spec.borrow_limit).unwrap_or_default())
            .bind(spec.feed_limit)
            .bind(&spec.feeds)
            .bind(flow_column(&spec))
            .bind(still_bound_column(&spec))
            .bind(&spec.admits_with)
            .bind(spec.trust_boundary.map(sqlx::types::Json))
            .bind(sqlx::types::Json(&spec.host_budgets))
            .bind(spec.empty_recheck_minutes.and_then(|m| i32::try_from(m).ok()))
            .bind(actor.to_string())
            .bind(spec.gate_move_after_minutes.and_then(|m| i32::try_from(m).ok()))
            .execute(&mut *tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;

            let event = crate::events::station_registry_event(
                crate::events::STATION_DRAFT_SAVED,
                actor,
                &spec,
            );
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(StationError::Storage)?;

            tx.commit()
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
            Ok(spec)
        }

        async fn publish_draft_judged(
            &self,
            name: &str,
            version: i32,
            actor: &boss_core::actor::ActorId,
            _now: DateTime<Utc>,
            judge: &TreeChangeJudge<'_>,
        ) -> Result<StationSpec, StationError> {
            let mut tx = self
                .pool
                .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
            // Take the same lineage lock as draft creation and bundle
            // publication before selecting a row. READ COMMITTED sees
            // the version a writer committed while we were waiting.
            let newest =
                crate::declared_version::lock_and_read_newest(&mut tx, "stations", "name", name)
                    .await
                    .map_err(|e| StationError::Storage(e.to_string()))?;
            require_latest_draft(name, version, newest)?;

            // Read the full draft row inside the tx — the published
            // event's payload is the promoted spec, and it must
            // describe the row THIS transaction flips (a post-commit
            // re-fetch could race a concurrent writer and record a
            // spec the flip never produced).
            let draft: Option<Row> = sqlx::query_as(&format!(
                "{SELECT} WHERE name = $1 AND version = $2 AND status = 'draft'"
            ))
            .bind(name)
            .bind(version)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;
            let mut promoted = draft
                .map(row_to_spec)
                .transpose()?
                .ok_or_else(|| StationError::NotFound(format!("no draft to publish: {name}")))?;
            let author: Option<String> = sqlx::query_scalar(
                "SELECT draft_author FROM stations WHERE name = $1 AND version = $2",
            )
            .bind(name)
            .bind(version)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;
            require_draft_author(name, version, author.as_deref(), actor)?;

            // The viability gate, inside the transaction, against the
            // row the flip below actually promotes. `?` here rolls the
            // tx back untouched — an unviable draft never occupies the
            // ACTIVE slot even for the length of a transaction. Its
            // edges are judged against the active rows this transaction
            // reads (backlog 5b80b9f4), and its automaton against the
            // automations registry the same transaction reads (backlog
            // d0cf2cdc).
            //
            // Read under the lock every declared station write takes, and
            // after the lineage's, their one order (backlog 713cf842): no
            // station write lands between this judgment and the commit, so
            // the tree `judge` is shown is the tree this row lands in.
            let pools = lock_the_tree_in(&mut tx).await?;
            let active = active_rows_in(&mut *tx).await?;
            let ever_live: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM stations WHERE name = $1 AND status <> 'draft')",
            )
            .bind(name)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;
            // Another name's retired row holding this draft's id.
            let retired_as: Option<String> = sqlx::query_scalar(
                "SELECT min(name COLLATE \"C\") FROM stations
                 WHERE id = $1 AND name <> $2 AND status = 'retired'",
            )
            .bind(&promoted.id)
            .bind(name)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;
            let incumbent = checked_station_publish_incumbent(
                &promoted,
                &active,
                ever_live,
                retired_as.as_deref(),
            )?;
            let registered = registered_automatons_in(&mut tx, &promoted).await?;
            gate_publish(&promoted, &active, &registered).map_err(StationError::Unviable)?;
            judge_admission_in(&mut tx, &promoted).await?;
            judge_promotion(&promoted, &active, &pools, judge)?;
            refuse_protocol_without_returned_outcomes(&mut tx, &promoted, &active).await?;
            refuse_child_its_parent_does_not_route(&mut tx, &promoted, &active).await?;

            // A retirement can change the active slot without adding a
            // version. Require the rows affected to match the incumbent
            // we compared before promoting the draft.
            let retired = sqlx::query(
                "UPDATE stations SET status = 'retired'
                 WHERE name = $1 AND status = 'active'
                 AND ($2::int IS NULL OR version = $2)",
            )
            .bind(name)
            .bind(incumbent)
            .execute(&mut *tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;
            if retired.rows_affected() != u64::from(incumbent.is_some()) {
                return Err(StationError::Conflict(format!(
                    "cannot publish station {name} v{}: the active version changed",
                    promoted.version
                )));
            }

            sqlx::query(
                "UPDATE stations SET status = 'active'
                 WHERE name = $1 AND version = $2 AND status = 'draft'",
            )
            .bind(name)
            .bind(promoted.version)
            .execute(&mut *tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))
            .and_then(|result| {
                if result.rows_affected() == 1 {
                    Ok(())
                } else {
                    Err(StationError::Conflict(format!(
                        "station {name} v{} is no longer a draft",
                        promoted.version
                    )))
                }
            })?;
            promoted.status = WorkflowStatus::Active;

            let event = crate::events::station_registry_event(
                crate::events::STATION_PUBLISHED,
                actor,
                &promoted,
            );
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(StationError::Storage)?;

            tx.commit()
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;

            Ok(promoted)
        }

        async fn retire_judged(
            &self,
            name: &str,
            actor: &boss_core::actor::ActorId,
            _now: DateTime<Utc>,
            judge: &TreeChangeJudge<'_>,
        ) -> Result<(), StationError> {
            // Routing publication reads active stations before appending
            // its event. Retirement reads those events before writing
            // the station. SERIALIZABLE on both sides makes the two
            // transactions conflict if either missed the other's write.
            let mut tx = self
                .pool
                .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;

            // The locks come before the transaction's first read: LOCK
            // TABLE takes no snapshot, so the one this transaction keeps
            // sees every write the locks waited for (backlog 2e49ef93).
            let pools = lock_the_tree_in(&mut tx).await?;
            // Read the active row first — the event payload is the
            // retired spec, and the idempotent no-op path (nothing
            // active) must record nothing. At most one row can be
            // active per name (partial unique index).
            let active = active_rows_in(&mut *tx).await?;
            let Some(mut spec) = active.iter().find(|row| row.name == name).cloned() else {
                // Idempotent — nothing to do, so nothing to record.
                return Ok(());
            };
            judge_retirement(name, &active, &pools, judge)?;
            if let Some(station) = spec.id.as_deref() {
                refuse_retirement_with_live_routes(&mut tx, name, station).await?;
            }

            sqlx::query(
                "UPDATE stations SET status = 'retired'
                 WHERE name = $1 AND status = 'active'",
            )
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;
            spec.status = WorkflowStatus::Retired;

            let event =
                crate::events::station_registry_event(crate::events::STATION_RETIRED, actor, &spec);
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(StationError::Storage)?;

            tx.commit()
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
            Ok(())
        }

        async fn publish_declared(
            &self,
            spec: StationSpec,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
        ) -> Result<StationSpec, StationError> {
            self.publish_declared_judged(spec, actor, now, &|_| Ok(()))
                .await
        }

        async fn publish_declared_judged(
            &self,
            spec: StationSpec,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
            judge: &TreeJudge<'_>,
        ) -> Result<StationSpec, StationError> {
            self.write_declared(spec, None, actor, now, judge).await
        }

        async fn rename_declared_judged(
            &self,
            spec: StationSpec,
            from: &str,
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
            judge: &TreeJudge<'_>,
        ) -> Result<StationSpec, StationError> {
            self.write_declared(spec, Some(from), actor, now, judge)
                .await
        }

        async fn publish_linked_pair_judged(
            &self,
            changes: [LinkedStationVersion; 2],
            actor: &boss_core::actor::ActorId,
            now: DateTime<Utc>,
            judge: &TreeJudge<'_>,
        ) -> Result<[StationSpec; 2], StationError> {
            validate_linked_pair(&changes)?;
            let mut tx = self
                .pool
                .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;

            // Use the single-row writer's lineage-before-table order,
            // even when the caller supplies the pair in reverse order.
            let mut order = [0, 1];
            order.sort_by(|&a, &b| row_order(&changes[a].declaration, &changes[b].declaration));
            let mut newest = [0, 0];
            for i in order {
                newest[i] = crate::declared_version::lock_and_read_newest(
                    &mut tx,
                    "stations",
                    "name",
                    &changes[i].declaration.name,
                )
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
            }
            sqlx::query("LOCK TABLE stations IN SHARE ROW EXCLUSIVE MODE")
                .execute(&mut *tx)
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
            let active = active_rows_in(&mut *tx).await?;
            let published = match plan_linked_pair(&active, newest, changes, now, judge)? {
                LinkedPublication::Replay(rows) => return Ok(rows),
                LinkedPublication::Write(rows) => rows,
            };
            for spec in &published {
                judge_admission_in(&mut tx, spec).await?;
                refuse_protocol_without_returned_outcomes(&mut tx, spec, &active).await?;
                refuse_child_its_parent_does_not_route(&mut tx, spec, &active).await?;
            }
            for spec in &published {
                replace_declared_in(&mut tx, spec, window_column(spec)?, actor).await?;
            }
            tx.commit()
                .await
                .map_err(|e| StationError::Storage(e.to_string()))?;
            Ok(published)
        }
    }

    async fn replace_declared_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        spec: &StationSpec,
        window: Option<i32>,
        actor: &boss_core::actor::ActorId,
    ) -> Result<(), StationError> {
        // RETIRE FIRST, THEN INSERT: `stations_one_active_per_name`
        // is a plain partial unique index, enforced per statement,
        // so the order is load-bearing (130 and 133 each reddened
        // a train by getting it the other way round).
        sqlx::query(
            "UPDATE stations SET status = 'retired'
                 WHERE name = $1 AND status = 'active'",
        )
        .bind(&spec.name)
        .execute(&mut **tx)
        .await
        .map_err(|e| StationError::Storage(e.to_string()))?;

        sqlx::query(
                "INSERT INTO stations
                    (name, version, status, title, kind, predicate, discipline,
                     terminal_window_days, capability, rollup_parent,
                     lens, created_at, floor, automaton, bays, edges,
                     id, parent, mode, capacity, allocation, line, placement,
                     borrow_limit, feed_limit, feeds, flow, still_bound, admits_with, trust_boundary,
                     host_budgets, empty_recheck_minutes, gate_move_after_minutes)
                 VALUES ($1, $2, 'active', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                         $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30,
                         $31, $32)",
            )
            .bind(&spec.name)
            .bind(spec.version)
            .bind(&spec.title)
            .bind(spec.kind.as_str())
            .bind(serde_json::to_value(&spec.predicate).unwrap_or_default())
            .bind(serde_json::to_value(&spec.discipline).unwrap_or_default())
            .bind(window)
            .bind(
                spec.capability
                    .as_ref()
                    .map(|c| serde_json::to_value(c).unwrap_or_default()),
            )
            .bind(&spec.rollup_parent)
            .bind(
                spec.lens
                    .as_ref()
                    .map(|l| serde_json::to_value(l).unwrap_or_default()),
            )
            .bind(spec.created_at)
            .bind(
                spec.floor
                    .as_ref()
                    .map(|f| serde_json::json!({"row": f.row, "col": f.col})),
            )
            .bind(&spec.automaton)
            .bind(spec.bays)
            .bind(&spec.edges)
            .bind(&spec.id)
            .bind(&spec.parent)
            .bind(spec.mode.map(|m| m.as_str()))
            .bind(spec.capacity)
            .bind(allocation_column(spec))
            .bind(&spec.line)
            .bind(placement_column(spec))
            .bind(serde_json::to_value(&spec.borrow_limit).unwrap_or_default())
            .bind(spec.feed_limit)
            .bind(&spec.feeds)
            .bind(flow_column(spec))
            .bind(still_bound_column(spec))
            .bind(&spec.admits_with)
            .bind(spec.trust_boundary.map(sqlx::types::Json))
            .bind(sqlx::types::Json(&spec.host_budgets))
            .bind(spec.empty_recheck_minutes.and_then(|m| i32::try_from(m).ok()))
            .bind(spec.gate_move_after_minutes.and_then(|m| i32::try_from(m).ok()))
            .execute(&mut **tx)
            .await
            .map_err(|e| StationError::Storage(e.to_string()))?;

        let event =
            crate::events::station_registry_event(crate::events::STATION_PUBLISHED, actor, spec);
        boss_events::outbox::record_event_in_tx(tx, &event)
            .await
            .map_err(StationError::Storage)
    }
}

#[cfg(feature = "postgres")]
pub use pg::PgStations;
#[cfg(feature = "postgres")]
pub(crate) use pg::active_rows_in as active_station_rows_in;
#[cfg(feature = "postgres")]
pub(crate) use pg::{
    live_routing_in, lock_active_by_id, lock_routing_for_return, lost_since_an_earlier_protocol,
    released_destinations_in,
};

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn routing_draft_port_refuses_an_adapter_without_durable_drafts() {
        let adapter = InMemoryStations::new();
        let registry: &dyn StationRegistry = &adapter;
        let draft = crate::station_routes::StationRouteSet {
            parent: "engineering".into(),
            version: 1,
            rules: Vec::new(),
        };
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::Automation("test".into()),
        );

        assert!(matches!(
            registry.stage_routing_draft(&draft, &stamp).await,
            Err(StationError::Storage(_))
        ));
        assert!(matches!(
            registry
                .get_routing_draft(&draft.parent, draft.version)
                .await,
            Err(StationError::Storage(_))
        ));
    }

    fn sample(name: &str) -> StationSpec {
        StationSpec::draft(
            name,
            format!("Test {name}"),
            StationKind::Group,
            StationPredicate {
                kind: Some("ship-a-change".into()),
                ..Default::default()
            },
            Utc::now(),
        )
    }

    /// The `batch` kind is gone from the stored row's parse (item
    /// 0a78f8f8 — the lint refuses it at every publish, pinned in
    /// station_lint), and an equipment row reads back whole with the two
    /// columns that make one.
    #[test]
    fn batch_is_no_station_kind_and_equipment_is_one() {
        assert!("batch".parse::<StationKind>().is_err());
        assert_eq!(
            "equipment".parse::<StationKind>(),
            Ok(StationKind::Equipment)
        );
        let mut row = serde_json::to_value(sample("dock")).unwrap();
        row["kind"] = serde_json::json!("equipment");
        row["automaton"] = serde_json::json!("automation:train-conductor");
        row["bays"] = serde_json::json!(1);
        let equipment: StationSpec = serde_json::from_value(row).unwrap();
        assert_eq!(equipment.kind, StationKind::Equipment);
        assert_eq!(
            equipment.automaton.as_deref(),
            Some("automation:train-conductor")
        );
        assert_eq!(equipment.bays, Some(1));
        let generic = serde_json::to_value(sample("generic")).unwrap();
        assert!(
            generic.get("automaton").is_none() && generic.get("bays").is_none(),
            "a generic row's wire shape is unchanged: {generic}"
        );
    }

    /// The record keeps what it recorded, byte for byte. A publication
    /// or a move-diagnosis receipt from before the kind was deleted
    /// reads, and re-serializes to the same canonical bytes — so the
    /// receipt's hash still verifies — as `RetiredBatch`, spelled
    /// `batch` and nothing else.
    #[test]
    fn a_recorded_batch_station_round_trips_byte_for_byte() {
        let mut payload = serde_json::to_value(sample("loading-dock")).unwrap();
        payload["kind"] = serde_json::json!("batch");
        let read: StationSpec = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(read.kind, StationKind::RetiredBatch);
        assert_eq!(read.kind.as_str(), "batch");
        let again = serde_json::to_value(&read).unwrap();
        assert_eq!(
            boss_core::job::canonical_json_bytes(&again),
            boss_core::job::canonical_json_bytes(&payload),
            "a recorded batch station re-serializes to the bytes it was hashed as"
        );
    }

    /// Shared write-path actor: every registry write records an
    /// event, and the event needs a who. Tests are exempt from the
    /// no-wallclock lint, so `Utc::now()` rides along at call sites.
    fn test_actor() -> boss_core::actor::ActorId {
        boss_core::actor::ActorId::Human("emp-test".into())
    }

    #[test]
    fn admission_protocol_survives_station_wire_roundtrip() {
        let legacy = serde_json::to_value(sample("dock")).unwrap();
        assert!(legacy.get("admits_with").is_none());
        let read: StationSpec = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(read).unwrap(), legacy);

        let mut declared = legacy;
        declared["admits_with"] = serde_json::json!("load-a-car");
        let read: StationSpec = serde_json::from_value(declared.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(read).unwrap()["admits_with"],
            declared["admits_with"]
        );
    }

    #[tokio::test]
    async fn admission_protocol_publication_checks_the_active_owner() {
        let workflows = Arc::new(crate::registry::InMemoryWorkflows::new());
        let mut workflow = crate::registry::WorkflowSpec::platform_seed(
            "station-admit",
            "Admit at the dock",
            "test",
            vec![],
            vec![],
        );
        workflow.metadata = serde_json::json!({"owner": "dock-id"});
        workflows.seed(workflow.clone()).unwrap();
        workflow.version = 2;
        workflow.status = WorkflowStatus::Draft;
        workflow.metadata = serde_json::json!({"owner": "elsewhere"});
        workflows.seed(workflow).unwrap();
        let reg = InMemoryStations::new().with_admission_workflows(workflows);
        let actor = test_actor();
        let now = Utc::now();
        let row = StationSpec {
            id: Some("dock-id".into()),
            mode: Some(StationMode::Standing),
            admits_with: Some("station-admit".into()),
            ..sample("dock-renamed")
        };
        reg.create_draft(row.clone(), &actor, now).await.unwrap();
        let active = reg.publish(&row.name, &actor, now).await.unwrap();
        assert_eq!(active.admits_with, row.admits_with);
        assert_eq!(reg.get_active(&row.name).await.unwrap(), active);

        let foreign = StationSpec {
            id: Some("elsewhere".into()),
            version: 2,
            ..row.clone()
        };
        let refused = reg.publish_declared(foreign, &actor, now).await;
        assert!(matches!(refused, Err(StationError::Unviable(p)) if p[0].field == "admits_with"));
        assert_eq!(reg.get_active(&row.name).await.unwrap(), active);

        let missing = StationSpec {
            admits_with: Some("missing".into()),
            ..row.clone()
        };
        reg.create_draft(missing, &actor, now).await.unwrap();
        let refused = reg.publish(&row.name, &actor, now).await;
        assert!(matches!(refused, Err(StationError::Unviable(p)) if p[0].field == "admits_with"));
        assert_eq!(reg.get_active(&row.name).await.unwrap(), active);
    }

    #[tokio::test]
    async fn create_draft_assigns_next_version() {
        let reg = InMemoryStations::new();
        let v1 = reg
            .create_draft(sample("loading-dock"), &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(v1.version, 1);
        assert_eq!(v1.status, WorkflowStatus::Draft);
        let v2 = reg
            .create_draft(sample("loading-dock"), &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(v2.version, 2);
    }

    #[tokio::test]
    async fn publish_retires_previous_active() {
        let reg = InMemoryStations::new();
        reg.create_draft(sample("dock"), &test_actor(), Utc::now())
            .await
            .unwrap();
        let active = reg
            .publish("dock", &test_actor(), Utc::now())
            .await
            .unwrap();
        assert_eq!(active.status, WorkflowStatus::Active);

        reg.create_draft(sample("dock"), &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.publish("dock", &test_actor(), Utc::now())
            .await
            .unwrap();

        let v1 = reg.get_version("dock", 1).await.unwrap();
        assert_eq!(v1.status, WorkflowStatus::Retired);
        let cur = reg.get_active("dock").await.unwrap();
        assert_eq!(cur.version, 2);
    }

    #[tokio::test]
    async fn retire_is_idempotent() {
        let reg = InMemoryStations::new();
        reg.retire("never-existed", &test_actor(), Utc::now())
            .await
            .unwrap();
        reg.retire("never-existed", &test_actor(), Utc::now())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn list_active_is_name_ordered() {
        let reg = InMemoryStations::new();
        let mut b = sample("b-station");
        b.status = WorkflowStatus::Active;
        reg.seed(b).unwrap();
        let mut a = sample("a-station");
        a.status = WorkflowStatus::Active;
        reg.seed(a).unwrap();
        let mut d = sample("d-draft");
        d.status = WorkflowStatus::Draft;
        reg.seed(d).unwrap();

        let names: Vec<String> = reg
            .list_active()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(
            names,
            vec!["a-station".to_string(), "b-station".to_string()]
        );
    }

    // -----------------------------------------------------------
    // Upstream — retired (backlog d2cb38af, design deba3000).
    // -----------------------------------------------------------

    #[test]
    fn a_spec_that_still_carries_an_upstream_parses_and_never_writes_it_back() {
        // The walk upstream is the parent station's page, derived from
        // the tree (deba3000), so a station row no longer declares one.
        // Every `jobs.station.published` payload and every older CLI's
        // body written before backlog d2cb38af still carries the key,
        // and audit_log is the system of record: such a spec keeps
        // decoding, and the key it carried is read past, never echoed.
        let json = serde_json::json!({
            "name": "old-station",
            "version": 1,
            "status": "active",
            "title": "Older than the retirement",
            "kind": "group",
            "predicate": {},
            "upstream": { "label": "FEEDBACK", "href": "/system/feedback" },
            "created_at": "2026-08-01T00:00:00Z",
        });
        let spec: StationSpec = serde_json::from_value(json).unwrap();
        let back = serde_json::to_value(&spec).unwrap();
        assert!(back.get("upstream").is_none(), "{back}");
    }

    // -----------------------------------------------------------
    // Lens — the page context a surface needs to render this station.
    // -----------------------------------------------------------

    #[test]
    fn a_station_declares_no_lens_by_default() {
        // Most stations are queues nobody renders a whole page for.
        assert_eq!(sample("dock").lens, None);
    }

    #[test]
    fn lens_round_trips_with_its_declared_panels() {
        let mut spec = sample("design-review");
        spec.lens = Some(StationLens {
            eyebrow: Some("System Model · Design review".into()),
            title: "Design review".into(),
            subtitle: Some("Design docs waiting on a decision".into()),
            panels: vec!["queue".into(), "flow-strip".into()],
            with_steps: false,
        });
        let json = serde_json::to_value(&spec).unwrap();
        assert_eq!(json["lens"]["title"], "Design review");
        assert_eq!(json["lens"]["panels"][0], "queue");
        let back: StationSpec = serde_json::from_value(json).unwrap();
        assert_eq!(back.lens, spec.lens);
    }

    #[test]
    fn a_lens_is_a_title_plus_whatever_panels_the_row_names() {
        // Only `title` is required: a lens with no panels is a page
        // that renders the queue and nothing else, which is the
        // common case and must not need three nulls to say so.
        let lens: StationLens = serde_json::from_value(serde_json::json!({
            "title": "Loading dock",
        }))
        .unwrap();
        assert_eq!(lens.title, "Loading dock");
        assert_eq!(lens.eyebrow, None);
        assert_eq!(lens.subtitle, None);
        assert!(lens.panels.is_empty());
    }

    #[test]
    fn a_row_written_before_the_lens_column_existed_still_parses() {
        let json = serde_json::json!({
            "name": "old-station",
            "version": 1,
            "status": "active",
            "title": "Older than the field",
            "kind": "group",
            "predicate": {},
            "created_at": "2026-08-01T00:00:00Z",
        });
        let spec: StationSpec = serde_json::from_value(json).unwrap();
        assert_eq!(spec.lens, None);
    }

    #[test]
    fn binding_self_carries_the_lens_through() {
        // The read edge renders the envelope from the BOUND row, so a
        // per-actor station would lose its whole page context here.
        let mut spec = sample("my-watchlist");
        spec.lens = Some(StationLens {
            eyebrow: None,
            title: "My watchlist".into(),
            subtitle: None,
            panels: vec![],
            with_steps: false,
        });
        let bound = spec.bind_self(Some("emp-r")).expect("binds");
        assert_eq!(bound.lens, spec.lens);
    }

    #[tokio::test]
    async fn capability_allows_role() {
        let cap = StationCapability {
            roles: vec!["head-brewer".into(), "brewer".into()],
            ..Default::default()
        };
        assert!(cap.allows_role("brewer"));
        assert!(!cap.allows_role("bookkeeper"));
        // Declared-but-empty gates nobody out.
        assert!(StationCapability::default().allows_role("anyone"));
    }

    /// The role half over BOTH vocabularies (backlog 4b103f0f): a
    /// claimant is admitted when ANY role the record holds for it is
    /// named — the platform role its request asserts, or the Class
    /// code its agents row declares. One spelling is the person's
    /// case, and `allows_role` is that case by definition.
    #[tokio::test]
    async fn capability_admits_any_role_the_record_holds() {
        let cap = StationCapability {
            roles: vec!["engineering-agent".into()],
            ..Default::default()
        };
        // The asserted role alone is not admitted; the row's is.
        assert!(!cap.admits_roles(&["platform-admin"]));
        assert!(cap.admits_roles(&["platform-admin", "engineering-agent"]));
        // Neither spelling named is still a refusal.
        assert!(!cap.admits_roles(&["platform-admin", "bookkeeper"]));
        // Declared-but-empty gates nobody out, and no spelling at all
        // (an anonymous claim) is refused by a declared list.
        assert!(StationCapability::default().admits_roles(&[]));
        assert!(!cap.admits_roles(&[]));
        // One spelling IS `allows_role`.
        assert_eq!(
            cap.admits_roles(&["engineering-agent"]),
            cap.allows_role("engineering-agent")
        );
    }

    /// The model half of a capability (design c87fb59b car 3): an agent
    /// serves a station whose `models` name one it runs; a person
    /// (no models) is gated by `roles` alone; a station with no models
    /// declared gates no agent out. The wire shape of a roles-only
    /// capability is unchanged — every row the registry already holds
    /// reads back byte-for-byte.
    #[tokio::test]
    async fn capability_allows_model() {
        let cap = StationCapability {
            roles: vec!["platform-admin".into()],
            models: vec!["opus-5[1m]".into()],
        };
        assert!(cap.allows_model(&["opus-5[1m]".to_string()]));
        assert!(cap.allows_model(&["haiku-4-5".to_string(), "opus-5[1m]".to_string()]));
        assert!(!cap.allows_model(&["haiku-4-5".to_string()]));
        assert!(
            cap.allows_model(&[]),
            "a claimant with no model is not an agent; roles decide"
        );
        assert!(StationCapability::default().allows_model(&["haiku-4-5".to_string()]));

        let roles_only = StationCapability {
            roles: vec!["bookkeeper".into()],
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&roles_only).unwrap(),
            serde_json::json!({ "roles": ["bookkeeper"] })
        );
        let read: StationCapability =
            serde_json::from_value(serde_json::json!({ "roles": ["bookkeeper"] })).unwrap();
        assert_eq!(read, roles_only);
        assert_eq!(
            serde_json::to_value(&cap).unwrap(),
            serde_json::json!({ "roles": ["platform-admin"], "models": ["opus-5[1m]"] })
        );
    }

    // -----------------------------------------------------------
    // Registry events — every write records an outbox event with
    // the row (the workflow-registry posture). The InMemory adapter
    // collects what the Pg adapter records inside the row
    // transaction; `recorded_events()` is the test window.
    // -----------------------------------------------------------

    #[tokio::test]
    async fn create_draft_records_draft_saved() {
        let reg = InMemoryStations::new();
        let draft = reg
            .create_draft(sample("loading-dock"), &test_actor(), Utc::now())
            .await
            .unwrap();

        let events = reg.recorded_events();
        assert_eq!(events.len(), 1, "one write, one event");
        assert_eq!(events[0].kind, crate::events::STATION_DRAFT_SAVED);
        assert_eq!(events[0].payload["name"], "loading-dock");
        assert_eq!(events[0].payload["version"], draft.version);
        assert_eq!(events[0].payload["status"], "draft");
    }

    #[tokio::test]
    async fn publish_records_exactly_one_published_event() {
        let reg = InMemoryStations::new();
        let actor = test_actor();
        reg.create_draft(sample("loading-dock"), &actor, Utc::now())
            .await
            .unwrap();
        let published = reg
            .publish("loading-dock", &actor, Utc::now())
            .await
            .unwrap();

        let events: Vec<_> = reg
            .recorded_events()
            .into_iter()
            .filter(|e| e.kind == crate::events::STATION_PUBLISHED)
            .collect();
        assert_eq!(
            events.len(),
            1,
            "publish must record exactly one jobs.station.published"
        );
        let payload = &events[0].payload;
        // The actor rides as `_actor` in EventStamp's exact shape —
        // a Human serializes as the bare employee id.
        assert_eq!(payload["_actor"], "emp-test");
        // The payload IS the promoted spec.
        assert_eq!(payload["name"], "loading-dock");
        assert_eq!(payload["version"], published.version);
        assert_eq!(payload["status"], "active");
    }

    #[tokio::test]
    async fn retire_records_once_and_stays_silent_when_already_retired() {
        let reg = InMemoryStations::new();
        let actor = test_actor();
        reg.create_draft(sample("loading-dock"), &actor, Utc::now())
            .await
            .unwrap();
        reg.publish("loading-dock", &actor, Utc::now())
            .await
            .unwrap();

        reg.retire("loading-dock", &actor, Utc::now())
            .await
            .unwrap();
        // Second retire is the idempotent no-op path: nothing
        // active, so no event — the log records what happened, and
        // nothing happened.
        reg.retire("loading-dock", &actor, Utc::now())
            .await
            .unwrap();

        let retired: Vec<_> = reg
            .recorded_events()
            .into_iter()
            .filter(|e| e.kind == crate::events::STATION_RETIRED)
            .collect();
        assert_eq!(
            retired.len(),
            1,
            "idempotent retire must not record a second event"
        );
        assert_eq!(retired[0].payload["name"], "loading-dock");
        assert_eq!(retired[0].payload["status"], "retired");
    }

    #[test]
    fn a_declared_floor_survives_the_station_record() {
        let mut declared = serde_json::to_value(sample("department-floor")).unwrap();
        declared["floor"] = serde_json::json!({"row": 2, "col": 3});
        let station: StationSpec = serde_json::from_value(declared).unwrap();
        let recorded = serde_json::to_value(station).unwrap();
        assert_eq!(recorded["floor"], serde_json::json!({"row": 2, "col": 3}));
    }

    #[test]
    fn floor_coordinates_are_bounded_cells_and_legacy_rows_still_parse() {
        let mut declared = serde_json::to_value(sample("floor-cells")).unwrap();
        declared["floor"] = serde_json::json!({"row": 65536, "col": 0});
        assert!(serde_json::from_value::<StationSpec>(declared).is_err());
        let legacy = serde_json::to_value(sample("legacy-floor")).unwrap();
        let station: StationSpec = serde_json::from_value(legacy).unwrap();
        assert_eq!(station.floor, None);
    }

    /// Pass item 4 of design ccfe87ff (backlog 1bb8c479): a station may
    /// name the stations a packet goes to next. A row that declares none
    /// carries no `edges` key at all, so every stored row, published
    /// event and move-diagnosis receipt that copied one serializes
    /// exactly as it did before the field existed — and reads back with
    /// none.
    #[test]
    fn declared_edges_survive_the_record_and_a_row_without_them_reads_as_before() {
        let legacy = serde_json::to_value(sample("legacy-edges")).unwrap();
        assert!(
            legacy.get("edges").is_none(),
            "a row with no edges serializes as before: {legacy}"
        );
        let station: StationSpec = serde_json::from_value(legacy).unwrap();
        assert!(station.edges.is_empty());
        let mut declared = serde_json::to_value(sample("with-edges")).unwrap();
        declared["edges"] = serde_json::json!(["loading-dock", "repair"]);
        let station: StationSpec = serde_json::from_value(declared).unwrap();
        assert_eq!(station.edges, vec!["loading-dock", "repair"]);
        assert_eq!(
            serde_json::to_value(station).unwrap()["edges"],
            serde_json::json!(["loading-dock", "repair"])
        );
    }

    /// Backlog d0cf2cdc: an equipment station's automaton is judged
    /// against the registered ids by EXACT id, once per row; an
    /// automaton the row-alone lint already refuses (not spelled as an
    /// automation id, or on a row that is not equipment) is that lint's
    /// to name, never named twice.
    #[test]
    fn an_equipment_automaton_is_judged_against_the_registered_ids() {
        let equipment = |name: &str, automaton: &str| StationSpec {
            kind: StationKind::Equipment,
            automaton: Some(automaton.into()),
            bays: Some(1),
            ..sample(name)
        };
        let registered = vec!["automation:gate-runner".to_string()];
        let rows = vec![
            equipment("gates", "automation:gate-runner"),
            equipment("kettle", "automation:anything"),
            // A family member of a registered signer is no row of its own.
            equipment("vat", "automation:gate-runner:host"),
            equipment("misspelt", "emp-david"),
            StationSpec {
                automaton: Some("automation:anything".into()),
                ..sample("generic")
            },
        ];
        let problems = validate_station_automatons(&rows, &registered);
        assert_eq!(
            problems
                .iter()
                .map(|p| (p.station.as_str(), p.field.as_str()))
                .collect::<Vec<_>>(),
            vec![("kettle", "automaton"), ("vat", "automaton")]
        );
        assert!(problems[0].to_string().contains("`automation:anything`"));

        let mut spec = equipment("kettle", "automation:anything");
        assert!(gate_publish(&spec, &[], &[]).is_err());
        spec.automaton = Some("automation:gate-runner".into());
        assert_eq!(gate_publish(&spec, &[], &registered), Ok(()));
    }

    /// Backlog e3a927c3: a placement is `{x, y, w, h}` on the wire and in
    /// the record, and a row with none carries no `placement` key at all,
    /// so every row before the field serializes exactly as it did.
    #[test]
    fn a_placement_survives_the_record_and_a_row_without_one_reads_as_before() {
        let legacy = serde_json::to_value(sample("legacy-placement")).unwrap();
        assert!(legacy.get("placement").is_none(), "{legacy}");
        let mut declared = legacy.clone();
        declared["placement"] = serde_json::json!({"x": 300, "y": 270, "w": 230, "h": 300});
        let station: StationSpec = serde_json::from_value(declared).unwrap();
        assert_eq!(
            station.placement,
            Some(StationPlacement {
                x: 300,
                y: 270,
                w: 230,
                h: 300
            })
        );
        assert_eq!(
            serde_json::to_value(station).unwrap()["placement"],
            serde_json::json!({"x": 300, "y": 270, "w": 230, "h": 300})
        );
        let mut misspelt = legacy;
        misspelt["placement"] = serde_json::json!({"x": 1, "y": 1, "width": 2, "h": 2});
        assert!(serde_json::from_value::<StationSpec>(misspelt).is_err());
    }

    /// A standing station of the tree, active, declaring `feed_limit` and
    /// feeding `feeds`.
    fn feeding(name: &str, feed_limit: Option<i32>, feeds: &[&str]) -> StationSpec {
        StationSpec {
            status: WorkflowStatus::Active,
            id: Some(format!("id-{name}")),
            parent: Some("id-root".into()),
            mode: Some(StationMode::Standing),
            feed_limit,
            feeds: feeds.iter().map(ToString::to_string).collect(),
            ..sample(name)
        }
    }

    /// Backlog 277df300: both fields are on the wire and in the record as
    /// declared, and a row with neither carries neither key, so every row
    /// before them serializes exactly as it did.
    #[test]
    fn a_feed_survives_the_record_and_a_row_without_one_reads_as_before() {
        let legacy = serde_json::to_value(sample("legacy-feed")).unwrap();
        assert!(legacy.get("feed_limit").is_none(), "{legacy}");
        assert!(legacy.get("feeds").is_none(), "{legacy}");
        let read: StationSpec = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!((read.feed_limit, read.feeds.len()), (None, 0));
        let mut declared = legacy;
        declared["feed_limit"] = serde_json::json!(6);
        declared["feeds"] = serde_json::json!(["gates", "deploy"]);
        let station: StationSpec = serde_json::from_value(declared).unwrap();
        let wire = serde_json::to_value(station).unwrap();
        assert_eq!(wire["feed_limit"], serde_json::json!(6));
        assert_eq!(wire["feeds"], serde_json::json!(["gates", "deploy"]));
    }

    /// Backlog 11fb5155: the marks are on the wire and in the record as
    /// declared, an absent key stays absent, and a row with no marks
    /// carries no key, so every row before them serializes as it did.
    #[test]
    fn crossing_marks_survive_the_record_and_a_row_without_them_reads_as_before() {
        let legacy = serde_json::to_value(sample("legacy-flow")).unwrap();
        assert!(legacy.get("flow").is_none(), "{legacy}");
        let read: StationSpec = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(read.flow, None);
        let marks = serde_json::json!({
            "arrived": {"kind": "car", "step": "gate"},
            "departed": {"kind": "train", "step": "collect", "each": "aboard",
                         "closed_outcome_in": ["arrived", "split"]},
        });
        let mut declared = legacy;
        declared["flow"] = marks.clone();
        let station: StationSpec = serde_json::from_value(declared).unwrap();
        assert_eq!(serde_json::to_value(&station).unwrap()["flow"], marks);
        assert_eq!(
            station.flow.unwrap().counted_from(),
            "arrived: each car whose `gate` completed; departed: each `aboard` entry of a train \
             whose `collect` completed, on an open packet or one closed arrived or split"
        );
    }

    /// Backlog f54fa212: a row's stillness bound is on the wire and in the
    /// record as declared, an absent one stays absent, and a row with none
    /// carries no key, so every row before it serializes as it did.
    #[test]
    fn a_still_bound_survives_the_record_and_a_row_without_one_reads_as_before() {
        let legacy = serde_json::to_value(sample("legacy-still")).unwrap();
        assert!(legacy.get("still_bound").is_none(), "{legacy}");
        let bound = serde_json::json!({"waiting_hours": 72, "quiet_hours": 12});
        let mut declared = legacy;
        declared["still_bound"] = bound.clone();
        let station: StationSpec = serde_json::from_value(declared.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(&station).unwrap()["still_bound"],
            bound
        );
        declared["still_bound"] = serde_json::json!({"waiting_days": 3});
        assert!(serde_json::from_value::<StationSpec>(declared).is_err());
    }

    /// Design ecc45bb1 Q1, item 2ae53ee2: a station serves the interval an
    /// empty pull waits before its puller asks again. A declared interval
    /// survives the record as declared; a row with none carries no key, so
    /// every row before it serializes and hashes as it did.
    #[test]
    fn an_empty_recheck_survives_the_record_and_a_row_without_one_reads_as_before() {
        let legacy = serde_json::to_value(sample("legacy-recheck")).unwrap();
        assert!(legacy.get("empty_recheck_minutes").is_none(), "{legacy}");
        let mut declared = legacy;
        declared["empty_recheck_minutes"] = serde_json::json!(5);
        let station: StationSpec = serde_json::from_value(declared).unwrap();
        assert_eq!(station.empty_recheck_minutes, Some(5));
        assert_eq!(
            serde_json::to_value(&station).unwrap()["empty_recheck_minutes"],
            serde_json::json!(5)
        );
    }

    /// Design ba7d80d1, backlog 7fe00359: how long a gate request waits on a
    /// full host before it may move is the row's. A declared bound survives
    /// the record as declared; a row with none carries no key, so every row
    /// before it serializes and hashes as it did.
    #[test]
    fn a_gate_move_bound_survives_the_record_and_a_row_without_one_reads_as_before() {
        let legacy = serde_json::to_value(sample("legacy-move")).unwrap();
        assert!(legacy.get("gate_move_after_minutes").is_none(), "{legacy}");
        let mut declared = legacy;
        declared["gate_move_after_minutes"] = serde_json::json!(20);
        let station: StationSpec = serde_json::from_value(declared).unwrap();
        assert_eq!(
            serde_json::to_value(&station).unwrap()["gate_move_after_minutes"],
            serde_json::json!(20)
        );
    }

    /// Backlog 277df300: a feed names an active station that declares a
    /// limit. An unknown name, a retired one and one with no limit are each
    /// refused naming both stations, at the seed's question and at the live
    /// door's, and only the row being published answers for its feeds.
    #[test]
    fn a_feed_names_an_active_station_that_declares_a_limit() {
        let build = feeding("build", None, &["gates"]);
        let gates = feeding("gates", Some(6), &[]);
        let rows = vec![gates.clone(), build.clone()];
        assert_eq!(validate_station_feeds(&rows, &rows), Vec::new());
        assert_eq!(gate_publish(&build, &rows, &[]), Ok(()));

        let retired = StationSpec {
            status: WorkflowStatus::Retired,
            ..gates.clone()
        };
        let unlimited = StationSpec {
            feed_limit: None,
            ..gates.clone()
        };
        for (among, says) in [
            (vec![build.clone()], "no active station row declares"),
            (
                vec![retired, build.clone()],
                "no active station row declares",
            ),
            (vec![unlimited.clone(), build.clone()], "no `feed_limit`"),
        ] {
            let problems = validate_station_feeds(&among, &among);
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert_eq!(
                (problems[0].station.as_str(), problems[0].field.as_str()),
                ("build", "feeds")
            );
            assert!(
                problems[0].reason.contains("`gates`") && problems[0].reason.contains(says),
                "{problems:?}"
            );
            assert_eq!(
                gate_publish(&build, &among, &[]),
                Err(problems),
                "the live door asks the same question"
            );
        }

        // Dropping the limit is how a limit is turned off, so the row that
        // drops it publishes while another still names it: a station with
        // no limit stops no one.
        assert_eq!(gate_publish(&unlimited, &rows, &[]), Ok(()));
    }

    /// Backlog 277df300: a station that feeds itself through any chain
    /// would wait on its own work. Each station on the cycle is named, with
    /// the way round; a chain that ends, or two ways into one constraint,
    /// is no cycle; and the walk ends whatever the rows say.
    #[test]
    fn a_feed_that_leads_back_to_its_own_station_is_refused() {
        let chain = vec![
            feeding("draft", None, &["build", "gates"]),
            feeding("build", Some(4), &["gates"]),
            feeding("gates", Some(6), &[]),
        ];
        assert_eq!(validate_station_feeds(&chain, &chain), Vec::new());

        let itself = feeding("gates", Some(6), &["gates"]);
        let problems =
            validate_station_feeds(std::slice::from_ref(&itself), std::slice::from_ref(&itself));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].reason.contains("`gates` -> `gates`"),
            "{problems:?}"
        );

        let round = vec![
            feeding("build", Some(4), &["gates"]),
            feeding("gates", Some(6), &["dock"]),
            feeding("dock", Some(2), &["build"]),
            // Leads into the cycle and is not on it.
            feeding("draft", None, &["build"]),
        ];
        let problems = validate_station_feeds(&round, &round);
        assert_eq!(
            problems
                .iter()
                .map(|p| p.station.as_str())
                .collect::<Vec<_>>(),
            vec!["build", "gates", "dock"]
        );
        assert!(
            problems[0]
                .reason
                .contains("`build` -> `gates` -> `dock` -> `build`"),
            "{problems:?}"
        );

        // The live door judges the row as the promotion would leave it: the
        // edit that closes the circle is refused though no live row has one.
        let live = vec![
            feeding("build", Some(4), &["gates"]),
            feeding("gates", Some(6), &[]),
        ];
        let closes = feeding("gates", Some(6), &["build"]);
        let refused = gate_publish(&closes, &live, &[]).unwrap_err();
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(
            refused[0].reason.contains("`gates` -> `build` -> `gates`"),
            "{refused:?}"
        );
    }

    /// Backlog e3a927c3: two siblings drawn over each other is refused at
    /// the seed and at the live publish door, naming both; boxes that only
    /// touch along an edge, boxes on different parents' floors, a retired
    /// sibling, the row's own earlier version and a sibling with no
    /// placement are not overlaps.
    #[test]
    fn a_placement_over_an_active_siblings_is_refused_naming_both() {
        let at = |name: &str, parent: &str, x, y, w, h| StationSpec {
            status: WorkflowStatus::Active,
            id: Some(format!("id-{name}")),
            parent: Some(parent.into()),
            mode: Some(StationMode::Standing),
            placement: Some(StationPlacement { x, y, w, h }),
            ..sample(name)
        };
        let rows = vec![
            at("build", "eng", 300, 270, 230, 300),
            at("gates", "eng", 590, 120, 230, 170),
            // Touches build's right edge and gates' left edge: no overlap.
            at("lane", "eng", 530, 120, 60, 100),
            // Over build, but on another floor.
            at("deploy", "ops", 300, 270, 230, 300),
            StationSpec {
                placement: None,
                ..at("garage", "eng", 0, 0, 1, 1)
            },
        ];
        assert_eq!(validate_station_placements(&rows, &rows), Vec::new());

        let over_build = at("design", "eng", 500, 500, 230, 190);
        let problems = validate_station_placements(std::slice::from_ref(&over_build), &rows);
        assert_eq!(
            problems
                .iter()
                .map(|p| (p.station.as_str(), p.field.as_str()))
                .collect::<Vec<_>>(),
            vec![("design", "placement")]
        );
        assert!(problems[0].reason.contains("`build`"), "{problems:?}");
        assert!(gate_publish(&over_build, &rows, &[]).is_err());

        // The seed judges the bundle against itself: both rows are named.
        let mut bundle = rows.clone();
        bundle.push(over_build.clone());
        let named: Vec<String> = validate_station_placements(&bundle, &bundle)
            .into_iter()
            .map(|p| p.station)
            .collect();
        assert_eq!(named, vec!["build", "design"]);

        // A retired sibling is no station on the floor.
        let retired: Vec<StationSpec> = rows
            .iter()
            .cloned()
            .map(|mut s| {
                if s.name == "build" {
                    s.status = WorkflowStatus::Retired;
                }
                s
            })
            .collect();
        assert_eq!(gate_publish(&over_build, &retired, &[]), Ok(()));

        // Moving a station over its own earlier box is no overlap.
        let moved = at("build", "eng", 310, 280, 230, 300);
        assert_eq!(gate_publish(&moved, &rows, &[]), Ok(()));
    }

    /// Backlog a215ade3: a new version of a station keeps the id of the
    /// active row it replaces. Live routing rules and child rows name a
    /// station by its id, so a version that changes or drops it leaves
    /// them naming a station no active row is — the dangling route the
    /// retirement guard refuses, reached with no retirement. Refused at
    /// the live door (and its dry run) naming both ids; a first id on a
    /// row that had none, the same id, a retired predecessor and another
    /// name's id are not this rule's.
    #[test]
    fn a_new_version_keeps_its_predecessors_id() {
        const OLD: &str = "00000000-0000-4000-8000-0000000000a1";
        const NEW: &str = "00000000-0000-4000-8000-0000000000b2";
        let with_id = |name: &str, id: Option<&str>| StationSpec {
            status: WorkflowStatus::Active,
            id: id.map(String::from),
            mode: id.map(|_| StationMode::Standing),
            ..sample(name)
        };
        let live = vec![with_id("gates", Some(OLD)), with_id("dock", None)];

        let changed = with_id("gates", Some(NEW));
        let problems = validate_station_ids_kept(std::slice::from_ref(&changed), &live);
        assert_eq!(
            problems
                .iter()
                .map(|p| (p.station.as_str(), p.field.as_str()))
                .collect::<Vec<_>>(),
            vec![("gates", "id")]
        );
        assert!(
            problems[0].reason.contains(OLD) && problems[0].reason.contains(NEW),
            "names both ids: {problems:?}"
        );
        assert_eq!(gate_publish(&changed, &live, &[]), Err(problems));

        let dropped = with_id("gates", None);
        let refused = gate_publish(&dropped, &live, &[]).unwrap_err();
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].field, "id");
        assert!(
            refused[0].reason.contains(OLD) && refused[0].reason.contains("declares none"),
            "{refused:?}"
        );

        // Kept, first given, and a retired predecessor: each publishes.
        assert_eq!(
            gate_publish(&with_id("gates", Some(OLD)), &live, &[]),
            Ok(())
        );
        assert_eq!(
            gate_publish(&with_id("dock", Some(NEW)), &live, &[]),
            Ok(())
        );
        let retired: Vec<StationSpec> = live
            .iter()
            .cloned()
            .map(|s| StationSpec {
                status: WorkflowStatus::Retired,
                ..s
            })
            .collect();
        assert_eq!(gate_publish(&changed, &retired, &[]), Ok(()));
        // A new name is a new lineage: no predecessor to keep.
        assert_eq!(
            gate_publish(&with_id("lane", Some(NEW)), &live, &[]),
            Ok(())
        );
    }
}
