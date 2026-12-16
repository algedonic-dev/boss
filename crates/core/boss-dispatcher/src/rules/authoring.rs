//! Authoring writes for the `dispatcher_rules` registry — the control-plane
//! behind the rule-authoring UX.
//!
//! Mirrors the step_plugins versioned-registry semantics: append-only
//! `(name, version)`, exactly one active per name (the partial unique
//! index), draft → active via [`publish`] which retires the prior active in
//! the same transaction. The read/runtime path is `load_active_rules`
//! (registry.rs); these are the writes.
//!
//! A published change takes effect WITHOUT a restart: `boss_dispatcher`'s
//! main loop watches the registry fingerprint (`rules_changed`), reloads,
//! and rebinds its runners. (This paragraph used to say hot-reload was "a
//! planned follow-up"; it shipped, and the stale sentence read as an
//! argument for restarting the dispatcher after every rule edit.) If the
//! reloaded registry fails to parse, the loop keeps the registry it is
//! already running and logs — a bad edit degrades to "no change", never to
//! "no rules".
//!
//! [`validate`] reuses the runtime `Rule::from_raw`, so a draft that
//! validates here loads cleanly there. It runs on BOTH writes: on
//! [`create_draft`] against the caller's body, and on [`publish`] against
//! the stored row being promoted. The second is not redundant with the
//! first — rows reach this table by paths that never touch `create_draft`
//! (the SQL seeds in `41-dispatcher.sql` and friends), and a draft
//! validated under one build can be published under a later one. Publish
//! is the edge that puts a row into service, so publish is where the
//! question has to be asked.
//!
//! The HTTP doors also check handler names against the live inventory
//! supplied by the dispatcher. Offline seed readers have no runtime
//! inventory and use the structural validator.
//!
//! What [`validate`] checks that `Rule::from_raw` does not: a `delay`.
//! The runtime stores one and never acts on it, so the validator refuses
//! every rule declaring one (backlog 84a010cb) rather than publish a
//! timing claim the dispatcher would break on the first matching event —
//! a malformed or unsupported one with its reason (`delayed.rs`), a
//! supported one as not executed yet.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use super::registry::{Cadence, RawDoStep, RawRule, RawSchedule, RegistryError, Rule};

/// One stored `dispatcher_rules` row: the rule content + its lifecycle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleVersion {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_lane: Option<String>,
    pub version: i32,
    pub status: String,
    /// `None` for a schedule-triggered rule (mutually exclusive with
    /// `schedule`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_event: Option<String>,
    /// `None` for an event-triggered rule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<RawSchedule>,
    pub when: Option<String>,
    // Serialize as `do` to match the cascade-viz feed (RawRule) + the SPA's
    // DispatcherRuleDo type — one rule-content shape across the API.
    #[serde(rename = "do")]
    pub do_steps: Vec<RawDoStep>,
    pub delay: Option<String>,
    /// The standing station this rule runs for (design 3d91184f D1);
    /// `None` stands at the root. Only the reviewed seed path writes it
    /// until the draft door checks one against the tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub station: Option<String>,
    /// Who declared this row (backlog 458971ef): `None` for the
    /// product's authored directory — the seed, a migration, the
    /// SPA's editor — and `tenant:<tenant_id>` for a rule a tenant
    /// declared through `boss tenant publish`. The boot seed retires
    /// only `None`-sourced rules no file names; see `seed.rs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The SIGNED caller of each authoring act (backlog 847af5c7): who
    /// drafted this row, who made it live, who took it out of service —
    /// read by the door from `x-boss-user`, never from the body. `None`
    /// is a row no door wrote that column of: the boot seed, a
    /// migration, a row older than the column. Served as `null` rather
    /// than omitted, so "unrecorded" is visible to the reader.
    pub created_by: Option<String>,
    pub published_by: Option<String>,
    pub retired_by: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl RuleVersion {
    /// This stored row as the authoring shape [`validate`] reads.
    ///
    /// Pure and total, so the publish gate can ask "would this row load?"
    /// about a row that is already in the table — not just about a body a
    /// caller handed us. `version` is `u32` on the wire and `i32` in the
    /// column; a negative version cannot exist (versions are assigned by
    /// `MAX(version)+1` starting at 1) and is clamped rather than wrapped,
    /// because silently turning -1 into 4294967295 is the kind of quiet
    /// nonsense this whole gate exists to refuse.
    pub fn to_raw(&self) -> RawRule {
        RawRule {
            delivery_lane: self.delivery_lane.clone(),
            name: self.name.clone(),
            on_event: self.on_event.clone(),
            schedule: self.schedule.clone(),
            when: self.when.clone(),
            do_steps: self.do_steps.clone(),
            delay: self.delay.clone(),
            version: self.version.max(0) as u32,
            station: self.station.clone(),
            // Authoring metadata, not a column: see `RawRule::why`.
            why: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AuthoringError {
    #[error("not found: {0}")]
    NotFound(String),
    /// The row is well-formed storage but would not load as a `Rule` —
    /// a `when` or arg expression that will not parse, an unparseable
    /// topic pattern, a broken on_event/schedule XOR, or a handler no
    /// longer registered. Distinct from `Invalid` (a caller's bad body)
    /// because this one is about a row already in the table, and it
    /// leaves as 422 rather than 400.
    #[error("rule would not load: {0}")]
    Unviable(String),
    #[error("invalid rule: {0}")]
    Invalid(String),
    /// An HTTP rule write that would cut an edge into a passkey-protected
    /// protocol (backlog a4b57aca; see `refuse_a_removed_passkey_edge`).
    #[error("refused: {0}")]
    PasskeyEdge(String),
    #[error("storage: {0}")]
    Storage(String),
}

fn store<E: std::fmt::Display>(e: E) -> AuthoringError {
    AuthoringError::Storage(e.to_string())
}

const SELECT_COLS: &str = "name, delivery_lane, version, status, on_event, when_expr, do_steps, delay, \
     schedule_cadence, schedule_anchor, schedule_calendar, station, source, created_by, \
     published_by, retired_by, created_at";

/// The family every rule signs under: a rule's writes carry
/// `automation:rule:<name>`, and the dispatcher's registry row answers
/// for them through its `signs_for`
/// (`infra/platform/automations/dispatcher.toml`, pinned equal below).
pub const RULE_FAMILY: &str = "automation:rule:";

/// Parse a draft through the SAME `Rule::from_raw` the runtime uses, so an
/// authoring error (bad topic / `when` / arg expr) surfaces before persist.
/// Pure — no I/O.
///
/// The NAME is asked first, through the role resolver's own predicate
/// (backlog 1a172f43): a name whose actor
/// [`boss_core::role_of_record::is_family_member`] does not recognise
/// would resolve UNREGISTERED and see its writes refused once the
/// resolver enforces, so it is refused at authoring rather than in
/// production. Not re-spelled here — one definition, in boss-core.
pub fn validate(raw: &RawRule) -> Result<(), RegistryError> {
    let signs_as = format!("{RULE_FAMILY}{}", raw.name);
    if !boss_core::role_of_record::is_family_member(RULE_FAMILY, &signs_as) {
        return Err(RegistryError::NotAFamilyMember {
            rule: raw.name.clone(),
            family: RULE_FAMILY.to_string(),
        });
    }
    // Fail closed on timing nothing executes (backlog 84a010cb): the
    // matcher drops `delay` and the runner fires at once, so any
    // spelling — well-formed or not — is refused here, the one validator
    // every write edge and `boss tenant check` share, until design
    // f1d66249's durable delayed admission exists to keep the claim.
    // A declaration that contract would refuse anyway is named for
    // what is wrong with it (car 1 of its finish line, delayed.rs);
    // only a supported one is refused as not executed yet.
    if let Some(delay) = &raw.delay {
        if let Err(reason) = super::delayed::DelayedDeclaration::from_raw(raw) {
            return Err(RegistryError::MalformedDelay {
                rule: raw.name.clone(),
                delay: delay.clone(),
                reason,
            });
        }
        return Err(RegistryError::UnsupportedDelay {
            rule: raw.name.clone(),
            delay: delay.clone(),
        });
    }
    Rule::from_raw(raw.clone()).map(|_| ())
}

/// Check the names against the handlers this deployment registered.
pub fn validate_handler_names(
    raw: &RawRule,
    names: &BTreeSet<String>,
) -> Result<(), RegistryError> {
    if let Some(step) = raw
        .do_steps
        .iter()
        .find(|step| !names.contains(&step.handler))
    {
        return Err(RegistryError::UnknownHandler {
            rule: raw.name.clone(),
            handler: step.handler.clone(),
        });
    }
    Ok(())
}

fn row_to_version(row: &sqlx::postgres::PgRow) -> Result<RuleVersion, AuthoringError> {
    let do_json: serde_json::Value = row.try_get("do_steps").map_err(store)?;
    let do_steps: Vec<RawDoStep> = serde_json::from_value(do_json)
        .map_err(|e| AuthoringError::Storage(format!("do_steps: {e}")))?;
    // Reassemble the schedule from its columns (both NULL for an event rule).
    let cadence: Option<String> = row.try_get("schedule_cadence").map_err(store)?;
    let anchor: Option<chrono::NaiveDate> = row.try_get("schedule_anchor").map_err(store)?;
    let calendar: Option<String> = row.try_get("schedule_calendar").map_err(store)?;
    let schedule = match (cadence, anchor) {
        (Some(c), Some(anchor_date)) => {
            let cadence = Cadence::parse(&c).ok_or_else(|| {
                AuthoringError::Storage(format!("unknown schedule_cadence {c:?}"))
            })?;
            Some(RawSchedule {
                cadence,
                anchor_date,
                business_calendar: calendar,
            })
        }
        (None, None) => None,
        _ => {
            return Err(AuthoringError::Storage(
                "schedule_cadence and schedule_anchor must both be set or both NULL".into(),
            ));
        }
    };
    Ok(RuleVersion {
        name: row.try_get("name").map_err(store)?,
        delivery_lane: row.try_get("delivery_lane").map_err(store)?,
        version: row.try_get("version").map_err(store)?,
        status: row.try_get("status").map_err(store)?,
        on_event: row.try_get("on_event").map_err(store)?,
        schedule,
        when: row.try_get("when_expr").map_err(store)?,
        do_steps,
        delay: row.try_get("delay").map_err(store)?,
        station: row.try_get("station").map_err(store)?,
        source: row.try_get("source").map_err(store)?,
        created_by: row.try_get("created_by").map_err(store)?,
        published_by: row.try_get("published_by").map_err(store)?,
        retired_by: row.try_get("retired_by").map_err(store)?,
        created_at: row.try_get("created_at").map_err(store)?,
    })
}

/// All versions of a rule name, oldest first (draft + active + retired).
pub async fn list_versions(pool: &PgPool, name: &str) -> Result<Vec<RuleVersion>, AuthoringError> {
    let sql =
        format!("SELECT {SELECT_COLS} FROM dispatcher_rules WHERE name = $1 ORDER BY version");
    let rows = sqlx::query(&sql)
        .bind(name)
        .fetch_all(pool)
        .await
        .map_err(store)?;
    rows.iter().map(row_to_version).collect()
}

/// A specific version.
pub async fn get_version(
    pool: &PgPool,
    name: &str,
    version: i32,
) -> Result<RuleVersion, AuthoringError> {
    let sql =
        format!("SELECT {SELECT_COLS} FROM dispatcher_rules WHERE name = $1 AND version = $2");
    let row = sqlx::query(&sql)
        .bind(name)
        .bind(version)
        .fetch_optional(pool)
        .await
        .map_err(store)?
        .ok_or_else(|| AuthoringError::NotFound(format!("{name} v{version}")))?;
    row_to_version(&row)
}

/// `name -> source` for every ACTIVE row some source other than the
/// product declared — the join the read surface makes against the
/// rules it serves, so a tenant's rule reads as the tenant's. Product
/// rows (`source IS NULL`) are absent; the reader labels an absent name
/// with [`source_label`].
pub async fn enforced_sources(
    pool: &PgPool,
) -> Result<std::collections::BTreeMap<String, String>, AuthoringError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, source FROM dispatcher_rules \
         WHERE status = 'active' AND source IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .map_err(store)?;
    Ok(rows.into_iter().collect())
}

/// The active version of a rule, or `NotFound` if none is active.
pub async fn get_active(pool: &PgPool, name: &str) -> Result<RuleVersion, AuthoringError> {
    let sql =
        format!("SELECT {SELECT_COLS} FROM dispatcher_rules WHERE name = $1 AND status = 'active'");
    let row = sqlx::query(&sql)
        .bind(name)
        .fetch_optional(pool)
        .await
        .map_err(store)?
        .ok_or_else(|| AuthoringError::NotFound(format!("no active {name}")))?;
    row_to_version(&row)
}

/// The name a source prints as: `None` is the product's authored
/// directory. One spelling, shared by the refusal below and every
/// report that names an owner, so two readers cannot describe the same
/// owner two ways.
pub fn source_label(source: Option<&str>) -> &str {
    source.unwrap_or("product")
}

/// Append a new draft version of `raw.name`, declared by `source`
/// (`None` = the product; see [`RuleVersion::source`]). Validates first
/// (a draft that can't load is rejected with `Invalid`, no row written),
/// status = `draft`.
///
/// THE VERSION IS `max(raw.version, MAX(version) + 1)` (backlog
/// 458971ef). It was `MAX + 1` alone, the body's `version` ignored: a
/// tenant file saying `version = 3` over a live v1 landed a v2 the file
/// never named, and the next `boss tenant publish` — comparing the
/// file's 3 against a registry at 2 — published it again. The seed
/// already lands product rules at the version their FILE declares; the
/// door now does the same, and a body declaring nothing newer (the
/// SPA's editor sends the default, 1) still takes `MAX + 1`, so a
/// version is never walked back.
///
/// A NAME BELONGS TO WHOEVER HOLDS IT LIVE. The table is one
/// namespace with one active row per name, and publish retires the
/// incumbent whatever its source: a tenant drafting
/// `auto-park-on-gate-green` v2 would put its reaction in the product's
/// slot. So a draft whose `source` differs from the name's ACTIVE or
/// DRAFT rows is refused, naming both owners, and writes nothing.
///
/// A RETIRED NAME IS FREE (retired-name-is-free; backlog 70bc5725,
/// 2026-09-18). Ownership is judged on live rows only. Until then the
/// refusal read every row of the name, so a name the product had
/// retired stayed the product's forever — measured on the playground's
/// fresh database, where the historical migrations insert the demo tenant's
/// thirty-one reactors as product rows, the boot seed retires them (no
/// file names them; they moved to the tenant's `seeds/rules.toml`), and
/// `boss tenant publish` was then refused under all thirty-one:
/// the tenant had 0 active rules on every instance. A name whose rows are
/// all retired is nobody's: the new source's draft lands at
/// `max(declared, MAX + 1)` as always — above the retired history,
/// never reusing a version — and the retired rows of the old source
/// stay as history under the name, so `list_versions` shows both.
///
/// `author` is the caller the request was SIGNED as (backlog 847af5c7),
/// stored as `created_by`; the HTTP door reads it from `x-boss-user`
/// after policy admits it, never from the body.
pub async fn create_draft(
    pool: &PgPool,
    raw: &RawRule,
    source: Option<&str>,
    author: &str,
) -> Result<RuleVersion, AuthoringError> {
    validate(raw).map_err(|e| AuthoringError::Invalid(e.to_string()))?;
    let do_json = serde_json::to_value(&raw.do_steps).map_err(store)?;
    let mut tx = pool.begin().await.map_err(store)?;
    let owners: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT DISTINCT source FROM dispatcher_rules WHERE name = $1 AND status <> 'retired'",
    )
    .bind(&raw.name)
    .fetch_all(&mut *tx)
    .await
    .map_err(store)?;
    if let Some(owner) = owners.iter().find(|o| o.as_deref() != source) {
        return Err(AuthoringError::Invalid(format!(
            "rule `{}` is owned by {}; a draft from {} cannot supersede it (one name, one \
             owner — declare the rule under a name of your own)",
            raw.name,
            source_label(owner.as_deref()),
            source_label(source)
        )));
    }
    let next_free: i32 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(version), 0) + 1 FROM dispatcher_rules WHERE name = $1",
    )
    .bind(&raw.name)
    .fetch_one(&mut *tx)
    .await
    .map_err(store)?;
    let next = next_free.max(i32::try_from(raw.version).unwrap_or(i32::MAX));
    // Decompose the schedule into its columns (all NULL for an event rule).
    let sched_cadence = raw.schedule.as_ref().map(|s| s.cadence.token());
    let sched_anchor = raw.schedule.as_ref().map(|s| s.anchor_date);
    let sched_calendar = raw
        .schedule
        .as_ref()
        .and_then(|s| s.business_calendar.clone());
    sqlx::query(
        "INSERT INTO dispatcher_rules \
            (name, version, status, on_event, when_expr, do_steps, delay, \
             schedule_cadence, schedule_anchor, schedule_calendar, source, created_by, delivery_lane, \
             station) \
         VALUES ($1, $2, 'draft', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(&raw.name)
    .bind(next)
    .bind(&raw.on_event)
    .bind(&raw.when)
    .bind(&do_json)
    .bind(&raw.delay)
    .bind(sched_cadence)
    .bind(sched_anchor)
    .bind(sched_calendar)
    .bind(source)
    .bind(author)
    .bind(&raw.delivery_lane)
    .bind(&raw.station)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    tx.commit().await.map_err(store)?;
    get_version(pool, &raw.name, next).await
}

/// Activate the latest draft of `name`, retiring the prior active in the
/// same tx (so the one-active-per-name index never trips mid-flight).
/// `publisher` — the signed caller — is stamped as the promoted row's
/// `published_by` and as the superseded row's `retired_by`, because this
/// act is what retired it.
pub async fn publish(
    pool: &PgPool,
    name: &str,
    publisher: &str,
) -> Result<RuleVersion, AuthoringError> {
    publish_with_lane_policy(pool, name, publisher, None).await
}

/// HTTP cannot enable an independent consumer, even from a pre-existing draft.
/// The checked row is the same transaction's promoted row; caller-supplied
/// source/actor text does not grant the reviewed seed/car path.
pub async fn publish_from_http(
    pool: &PgPool,
    name: &str,
    publisher: &str,
    handler_names: &BTreeSet<String>,
) -> Result<RuleVersion, AuthoringError> {
    publish_with_lane_policy(pool, name, publisher, Some(handler_names)).await
}

async fn publish_with_lane_policy(
    pool: &PgPool,
    name: &str,
    publisher: &str,
    http_handler_names: Option<&BTreeSet<String>>,
) -> Result<RuleVersion, AuthoringError> {
    let mut tx = pool.begin().await.map_err(store)?;
    // Read the WHOLE draft row, not just its version: the gate below has to
    // see the rule content, and it has to see the content of the row this
    // transaction actually promotes — a copy re-read outside the tx could
    // race a concurrent author.
    let sql = format!(
        "SELECT {SELECT_COLS} FROM dispatcher_rules \
         WHERE name = $1 AND status = 'draft' ORDER BY version DESC LIMIT 1"
    );
    let draft = sqlx::query(&sql)
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(store)?;
    let Some(row) = draft else {
        return Err(AuthoringError::NotFound(format!(
            "no draft to publish for {name}"
        )));
    };
    let promoted = row_to_version(&row)?;
    if http_handler_names.is_some() && promoted.delivery_lane.is_some() {
        return Err(AuthoringError::Unviable(
            "delivery_lane is restricted to reviewed seed/car publication, not HTTP authoring"
                .into(),
        ));
    }
    let v = promoted.version;

    // The viability gate. `create_draft` validates what a caller HANDS us,
    // which is not the same question as whether the row is still loadable
    // now: a draft saved against one handler set can be published after a
    // deploy removed or renamed the handler it names. Without this, publish
    // moves such a row into the ACTIVE slot and the failure lands at the
    // dispatcher's next cold start, where a registry that will not parse
    // means the rules runner never starts and EVERY rule stops firing.
    // `?` here rolls the transaction back untouched, so the incumbent keeps
    // serving — a refused publish is not an outage.
    let raw = promoted.to_raw();
    validate(&raw).map_err(|e| AuthoringError::Unviable(e.to_string()))?;
    if let Some(names) = http_handler_names {
        validate_handler_names(&raw, names).map_err(|e| AuthoringError::Unviable(e.to_string()))?;
        refuse_a_removed_passkey_edge(&mut tx, name, Some(&promoted)).await?;
    }

    sqlx::query(
        "UPDATE dispatcher_rules SET status = 'retired', retired_by = $2 \
         WHERE name = $1 AND status = 'active'",
    )
    .bind(name)
    .bind(publisher)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    sqlx::query(
        "UPDATE dispatcher_rules SET status = 'active', published_by = $3 \
         WHERE name = $1 AND version = $2",
    )
    .bind(name)
    .bind(v)
    .bind(publisher)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    tx.commit().await.map_err(store)?;
    get_version(pool, name, v).await
}

/// Retire the active version of `name` (idempotent — no-op if none
/// active), stamping the signed caller as its `retired_by`. The HTTP
/// retire door's write (the boot seed retires through its own SQL), so
/// it refuses to cut an edge into a passkey-protected protocol
/// ([`refuse_a_removed_passkey_edge`]).
pub async fn retire(pool: &PgPool, name: &str, retirer: &str) -> Result<(), AuthoringError> {
    let mut tx = pool.begin().await.map_err(store)?;
    refuse_a_removed_passkey_edge(&mut tx, name, None).await?;
    sqlx::query(
        "UPDATE dispatcher_rules SET status = 'retired', retired_by = $2 \
         WHERE name = $1 AND status = 'active'",
    )
    .bind(name)
    .bind(retirer)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    tx.commit().await.map_err(store)?;
    Ok(())
}

/// THE PASSKEY EDGES MOVE ONLY BY CAR (backlog a4b57aca, review R1 of
/// car 8715776d). A workflow that admits or fulfils packets of a
/// passkey-protected kind is itself protected, and the workflow publish
/// judge (`boss_jobs::publish_passkey`) reads those edges off the live
/// rule registry. These HTTP doors ask registry policy alone, so an
/// actor holding rule-write policy could cut a parent -> protected-child
/// edge live — which is the strip itself: the parent's packets stop
/// passing through the passkey — and then publish the parent unsigned.
///
/// So an HTTP publish or retire that would leave any edge into a
/// protected kind undrawn is refused 409, naming each edge and why its
/// child is protected. A change that keeps every such edge, or removes
/// one another rule still draws, or touches only unprotected kinds,
/// passes. The reviewed road for removing one is a car carrying the
/// rule's file through the boot seed, which does not come through here.
///
/// Judged inside the write's transaction, after an advisory lock every
/// HTTP rule write takes, so two writes each removing one of two
/// redundant edges cannot both pass. It is the same lock a guarded
/// workflow publish holds while it reads this graph
/// (`boss_jobs::registry::passkey_edges_fence`), so an edge ADDED here
/// cannot land between that publish's read and its write either. The workflow rows are each kind's
/// passkey baseline, read by boss-jobs' own reader; a read that fails
/// refuses the write rather than admitting an edge it could not judge.
async fn refuse_a_removed_passkey_edge(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    name: &str,
    replacement: Option<&RuleVersion>,
) -> Result<(), AuthoringError> {
    // The fence a guarded workflow publish holds while it reads this
    // graph (review R3 of car 8715776d), so the two writers serialize.
    boss_jobs::registry::passkey_edges_fence(tx)
        .await
        .map_err(|e| AuthoringError::Storage(e.to_string()))?;
    let sql = format!("SELECT {SELECT_COLS} FROM dispatcher_rules WHERE status = 'active'");
    let active = sqlx::query(&sql)
        .fetch_all(&mut **tx)
        .await
        .map_err(store)?
        .iter()
        .map(row_to_version)
        .collect::<Result<Vec<_>, _>>()?;
    // The read surface's shape (`GET /api/dispatcher/rules` serves each
    // rule as its `RawRule`), so both judges read one edge definition.
    let view = |r: &RuleVersion| serde_json::to_value(r.to_raw()).map_err(store);
    let before = active.iter().map(view).collect::<Result<Vec<_>, _>>()?;
    let after = active
        .iter()
        .filter(|r| r.name != name)
        .chain(replacement)
        .map(view)
        .collect::<Result<Vec<_>, _>>()?;
    let rows = boss_jobs::registry::passkey_baselines(tx)
        .await
        .map_err(|e| {
            AuthoringError::Storage(format!(
                "the workflow rows the passkey edges are judged over would not read ({e}), \
                 so this rule change is refused rather than judged blind"
            ))
        })?;
    let removed = boss_jobs::publish_passkey::removed_protected_edges(&before, &after, &rows);
    if removed.is_empty() {
        return Ok(());
    }
    let named = removed
        .iter()
        .map(|(e, why)| {
            format!(
                "{} -> {} (drawn by {}; {} is passkey-protected: {why})",
                e.parent, e.child, e.via, e.child
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(AuthoringError::PasskeyEdge(format!(
        "this change to dispatcher rule {name} would remove an edge into a passkey-protected \
         protocol: {named}. Such an edge is removed only by a car carrying the rule's file \
         through the dispatcher's boot seed, never through this door — nothing changed"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn version(name: &str, on_event: Option<&str>, handler: &str) -> RuleVersion {
        RuleVersion {
            name: name.into(),
            version: 3,
            status: "draft".into(),
            on_event: on_event.map(str::to_string),
            delivery_lane: None,
            schedule: None,
            when: None,
            do_steps: vec![RawDoStep {
                handler: handler.into(),
                args: Default::default(),
            }],
            delay: None,
            station: None,
            source: None,
            created_by: None,
            published_by: None,
            retired_by: None,
            created_at: chrono::Utc.with_ymd_and_hms(2026, 8, 13, 0, 0, 0).unwrap(),
        }
    }

    /// The round trip the publish gate depends on: a stored row must
    /// reproduce the authoring shape faithfully, or the gate would be
    /// asking about a different rule than the one it promotes.
    #[test]
    fn a_stored_row_converts_back_to_the_shape_the_validator_reads() {
        let v = version("r", Some("jobs.step.done"), "assign_step");
        let raw = v.to_raw();
        assert_eq!(raw.name, "r");
        assert_eq!(raw.on_event.as_deref(), Some("jobs.step.done"));
        assert_eq!(raw.version, 3);
        assert_eq!(raw.do_steps.len(), 1);
        assert_eq!(raw.do_steps[0].handler, "assign_step");
        assert!(raw.schedule.is_none());
    }

    #[test]
    fn a_schedule_rule_keeps_its_trigger_through_the_conversion() {
        let mut v = version("nightly", None, "assign_step");
        v.schedule = Some(RawSchedule {
            cadence: Cadence::parse("daily").unwrap(),
            anchor_date: chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            business_calendar: Some("us-banking".into()),
        });
        let raw = v.to_raw();
        assert!(
            raw.on_event.is_none(),
            "the XOR must survive the round trip"
        );
        let s = raw.schedule.expect("schedule preserved");
        assert_eq!(s.business_calendar.as_deref(), Some("us-banking"));
    }

    /// The gate is `validate(row.to_raw())`. Proving the pieces compose
    /// here means the only thing the DB-backed test has to prove is that
    /// publish CALLS it.
    #[test]
    fn the_gate_accepts_a_loadable_row_and_refuses_an_unparseable_expression() {
        let good = version("good", Some("jobs.step.done"), "assign_step");
        assert!(validate(&good.to_raw()).is_ok());

        let mut bad = version("bad", Some("jobs.step.done"), "assign_step");
        bad.when = Some("this is not (a parseable expression".into());
        let err = validate(&bad.to_raw()).expect_err("a broken `when` must be refused");
        assert!(err.to_string().contains("bad"), "names the rule: {err}");
    }

    #[test]
    fn an_unknown_handler_is_named_by_the_authoring_gate() {
        let bad = version("bad", Some("jobs.step.done"), "handler_that_does_not_exist");
        let names = BTreeSet::from(["tenant.registered".into()]);
        assert!(matches!(
            validate_handler_names(&bad.to_raw(), &names),
            Err(RegistryError::UnknownHandler { rule, handler })
                if rule == "bad" && handler == "handler_that_does_not_exist"
        ));
        let good = version("good", Some("jobs.step.done"), "tenant.registered");
        assert!(validate_handler_names(&good.to_raw(), &names).is_ok());
    }

    /// A `delay` is a timing claim nothing executes (backlog 84a010cb):
    /// `Rule` stores it, `match_event` builds a `MatchedRule` without it,
    /// and the runner dispatches the handlers on the triggering event —
    /// so a "seven days after an unanswered inquiry" rule fired at once.
    /// The decided contract (design f1d66249) is a durable
    /// `delayed-admission` packet, not built yet, and says any car before
    /// it fails CLOSED for unsupported timing. So every spelling is
    /// refused at the one validator the draft, the dry run, the publish,
    /// the boot seed and `boss tenant check` share — a well-formed
    /// duration and a malformed one alike, because neither would run.
    /// The rule shape is the packet's own measured example: the dry run
    /// answered ok for an inquiry rule carrying `delay = "7d"`.
    ///
    /// Car 1 of the finish line (typed declaration, `delayed.rs`) splits
    /// the refusal in two, both fail-closed: a declaration the contract
    /// SUPPORTS is refused as not executed yet (`UnsupportedDelay`), and
    /// one it never will — malformed, zero, periodic — is refused with
    /// its own reason (`MalformedDelay`), so the author is not told to
    /// wait for a car that will still refuse the rule.
    #[test]
    fn a_declared_delay_is_refused_because_nothing_executes_it() {
        let inquiry = |delay: &str| {
            let mut event = version(
                "follow-up-an-unanswered-inquiry",
                Some("jobs.job.opened"),
                "jobs.spawn",
            );
            event.delay = Some(delay.into());
            event
        };
        let names_it = |err: &RegistryError, delay: &str| {
            let msg = err.to_string();
            assert!(
                msg.contains("follow-up-an-unanswered-inquiry"),
                "names the rule: {msg}"
            );
            assert!(
                msg.contains(&format!("{delay:?}")),
                "names the delay: {msg}"
            );
            assert!(msg.contains("84a010cb"), "names where it is tracked: {msg}");
        };
        for delay in ["7d", "604800s", "168h", "5m"] {
            let err = validate(&inquiry(delay).to_raw()).expect_err("a delay must be refused");
            assert!(
                matches!(err, RegistryError::UnsupportedDelay { .. }),
                "well-formed {delay:?} refused as not executed yet: {err}"
            );
            names_it(&err, delay);
        }
        for delay in ["0", "", "seven days", "0d", "-7d", "1.5d"] {
            let err = validate(&inquiry(delay).to_raw()).expect_err("a delay must be refused");
            assert!(
                matches!(err, RegistryError::MalformedDelay { .. }),
                "malformed {delay:?} refused with its reason: {err}"
            );
            names_it(&err, delay);
        }
        for delay in ["7d", "0", "seven days"] {
            let mut scheduled = version("nightly", None, "jobs.spawn");
            scheduled.schedule = Some(RawSchedule {
                cadence: Cadence::parse("daily").unwrap(),
                anchor_date: chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
                business_calendar: None,
            });
            scheduled.delay = Some(delay.into());
            assert!(
                matches!(
                    validate(&scheduled.to_raw()),
                    Err(RegistryError::MalformedDelay {
                        reason: crate::rules::delayed::DelayRefusal::Periodic,
                        ..
                    })
                ),
                "a periodic rule with {delay:?} is refused as periodic"
            );
        }
        // Several effects, or an effect other than jobs.spawn, on a
        // well-formed delay: refused for the shape, not the timing.
        let mut two = inquiry("7d");
        two.do_steps.push(two.do_steps[0].clone());
        assert!(matches!(
            validate(&two.to_raw()),
            Err(RegistryError::MalformedDelay {
                reason: crate::rules::delayed::DelayRefusal::EffectCount { count: 2 },
                ..
            })
        ));
        let mut other = inquiry("7d");
        other.do_steps[0].handler = "assign_step".into();
        assert!(matches!(
            validate(&other.to_raw()),
            Err(RegistryError::MalformedDelay {
                reason: crate::rules::delayed::DelayRefusal::UnsupportedHandler { .. },
                ..
            })
        ));

        // Positive control: the same rule with no delay is an ordinary
        // immediate rule and still validates.
        let immediate = version(
            "follow-up-an-unanswered-inquiry",
            Some("jobs.job.opened"),
            "jobs.spawn",
        );
        assert!(validate(&immediate.to_raw()).is_ok());
    }

    /// Neither trigger set is the XOR violation `from_raw` exists to
    /// catch — the shape a hand-written SQL seed can produce.
    #[test]
    fn a_row_with_no_trigger_at_all_is_refused() {
        let orphan = version("orphan", None, "assign_step");
        assert!(validate(&orphan.to_raw()).is_err());
    }

    /// A rule signs every write as `automation:rule:<name>`, and the
    /// role resolver answers for that actor only if
    /// `boss_core::role_of_record::is_family_member` calls it one
    /// (backlog 1a172f43, from review 844e9883 of car 10016447). A name
    /// the resolver would not recognise is refused HERE, at the draft,
    /// the dry run, the publish and the boot seed alike — not discovered
    /// later as an UNREGISTERED writer whose writes the enforce arm
    /// refuses.
    ///
    /// Pinned as AGREEMENT, not as a second list of legal shapes: for
    /// every name, the door accepts it exactly when the predicate calls
    /// its actor a member, so whatever shape boss-core requires (car
    /// 10016447 narrowed the tail to `:`-separated `[A-Za-z0-9-]`
    /// segments) is the shape this door requires, with no copy to drift.
    /// The names are the predicate's own unit-test shapes.
    #[test]
    fn a_rule_is_named_only_as_a_member_of_the_family_it_signs_under() {
        for name in [
            "auto-park-on-gate-green",
            "x",
            "a-tenant-declared-rule-9",
            "Mixed-Case-9",
            "a:b",
            "",
            "watch_x",
            "a.b",
            "a/b",
            "../../x",
            " x",
            "x ",
            "x\u{202e}",
            "x\n",
            ":x",
            "x:",
            "x::y",
        ] {
            let member = boss_core::role_of_record::is_family_member(
                RULE_FAMILY,
                &format!("{RULE_FAMILY}{name}"),
            );
            let v = version(name, Some("jobs.step.done"), "assign_step");
            match validate(&v.to_raw()) {
                Ok(()) => assert!(member, "{name:?} accepted, but its actor is no member"),
                Err(err) => {
                    assert!(!member, "{name:?} is a member, refused: {err}");
                    assert!(
                        matches!(err, RegistryError::NotAFamilyMember { .. }),
                        "{name:?} refused for its name, not something else: {err}"
                    );
                    assert!(
                        err.to_string().contains(RULE_FAMILY),
                        "the refusal names the family: {err}"
                    );
                }
            }
        }
    }

    /// The packet's own two examples (backlog 1a172f43), against the
    /// predicate as car 10016447 landed it: a tenant rule named
    /// `watch_x` or `a.b` would have signed as an actor the resolver
    /// calls UNREGISTERED. Refused at the draft now, while the shape of
    /// a legal name stays boss-core's alone.
    #[test]
    fn the_names_the_packet_measured_are_refused_at_authoring() {
        for name in ["watch_x", "a.b"] {
            let v = version(name, Some("jobs.step.done"), "assign_step");
            assert!(
                matches!(
                    validate(&v.to_raw()),
                    Err(RegistryError::NotAFamilyMember { .. })
                ),
                "{name:?} must be refused for its name"
            );
        }
    }

    /// The one refusal every spelling of the predicate makes: the prefix
    /// alone names no member, so a rule with no name is refused. Before
    /// 1a172f43 `Rule::from_raw` loaded one.
    #[test]
    fn a_rule_with_no_name_is_refused() {
        let v = version("", Some("jobs.step.done"), "assign_step");
        assert!(matches!(
            validate(&v.to_raw()),
            Err(RegistryError::NotAFamilyMember { .. })
        ));
    }

    /// `RULE_FAMILY` is the dispatcher's registry row's `signs_for`
    /// spelled a second time — the row is data the policy seed reads,
    /// this is the constant the authoring door checks against — so the
    /// two are pinned equal (CLAUDE.md §9a).
    #[test]
    fn the_rule_family_is_the_dispatcher_rows_signs_for() {
        let row: toml::Value = toml::from_str(include_str!(
            "../../../../../infra/platform/automations/dispatcher.toml"
        ))
        .expect("dispatcher.toml parses");
        assert_eq!(
            row["automation"][0]["signs_for"].as_str(),
            Some(RULE_FAMILY)
        );
    }
}
