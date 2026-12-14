//! PostgreSQL storage for lifecycle attestations (design 89530c55, backlog
//! 7bfa8db1 step 1b): the production `AttestationSource`.
//!
//! An attestation is retained only after `accept_attestation` judged it, in
//! the same transaction that writes it, its binding's pinned incarnation and
//! one audit fact. The evidence id is the replay key; the pin is the first
//! accepted attestation's harness incarnation, held as its own row so
//! PostgreSQL refuses a second incarnation for one binding even past the
//! locks below.
//!
//! WHAT IS RETAINED (backlog a4325899 part 1, 2026-12-13). One row per root:
//! a filing replaces its binding's row in its own transaction, so the table
//! grows with the roots observed and never with how often an observer files.
//! One, because `latest` and the pin are the only rows a judgement reads;
//! there is no number to tune and no sweeper to run. Pins are never removed:
//! one per root, they are what keeps a restarted harness from speaking for
//! the old one. Everything older is the log's: each filing's fact carries
//! the whole attestation under an event id derived from the evidence id
//! (`fact_id`), and `retained` reads it there, so a replay is refused and an
//! ownership receipt's evidence is read whole however old either is. (The
//! schema file's comment that both tables are append-only predates this.)
//!
//! Which observer may attest which adapter is the grant registry,
//! `root_lifecycle_observer_grants` (`PgObserverGrants`). A filing reads it
//! inside its own transaction, row-locked, so a revocation is never raced
//! (backlog a4325899, part 3). The registry ships empty and only
//! `PgObserverGrantWriter` writes it (design 38d4db5b Q2), called only by
//! the grant door (`super::http`), which nothing mounts until its ingress
//! lands (review 29f9265c F1), so every attestation is refused until a
//! grant exists.
//!
//! The attestation store's one caller is the intake route
//! (`super::intake`), which nothing mounts as of 2026-12-10; no installed
//! harness adapter or admission caller exists. The store files as the
//! principal an authenticated ingress names, never a principal an
//! attestation or request names, and a new observer principal is approved
//! under the credential boundary before it is installed (89530c55). Of the
//! two conditions a4325899 left to the intake route and harness adapter
//! cars, the route settled alias resolution: it files as the credential
//! door's own `automation:observer:<adapter>` actor, which has no alias, so
//! an observer is matched exactly. The other, a retention bound (part 1), is
//! above.

use super::*;
use crate::station_claim::AuthenticatedSelectionIngress;
use boss_core::publisher::EventStamp;
use sqlx::{PgConnection, PgPool, types::Json};

/// One fact per retained attestation, carrying the whole attestation.
pub const ATTESTED_KIND: &str = "jobs.root_invocation.attested";

/// The event id of the fact for `evidence`, so the log answers by evidence
/// id through the unique event-id index it already has. Derived, never the
/// evidence id itself: an observer chooses that, and must not be able to
/// take an id some other fact will need.
fn fact_id(evidence: Uuid) -> Uuid {
    const ATTESTED_FACT: Uuid = Uuid::from_u128(0x3d1c_7a52_9b0e_4c86_a5f4_62e8_17d9_c03b);
    Uuid::new_v5(&ATTESTED_FACT, evidence.as_bytes())
}

/// The most grant rows a read accepts. Observers are a handful of
/// BOSS-managed principals; a registry past this is refused whole, never
/// truncated, because a dropped row could be the one isolating an actor.
pub const MAX_OBSERVER_GRANTS: usize = 64;

pub struct PgAttestationStore {
    pool: PgPool,
    /// The authenticated principal this store files as.
    filer: String,
}

impl PgAttestationStore {
    /// Bind this store to the one principal the intake authenticated. Reads
    /// need no binding; every retention is filed as that principal and is
    /// refused unless the attestation names it as its observer.
    pub fn for_authenticated_ingress(
        pool: PgPool,
        ingress: &AuthenticatedSelectionIngress,
    ) -> Self {
        Self::with_filer(pool, ingress.actor_id())
    }

    /// Bind this store to the lifecycle observer the observer credential
    /// door authenticated (`crate::observer_credential`): it files as that
    /// adapter's observer actor, exactly as the door spelt it. The
    /// attestation intake (`super::intake`) is its caller.
    pub fn for_authenticated_observer(
        pool: PgPool,
        observer: &crate::observer_credential::AuthenticatedObserver,
    ) -> Self {
        Self::with_filer(pool, &observer.actor.to_string())
    }

    fn with_filer(pool: PgPool, filer: &str) -> Self {
        Self {
            pool,
            filer: filer.to_owned(),
        }
    }

    /// Judge and retain one attestation. `stamp` must be signed by the
    /// filer, and its time is the judgement's `now`, so the freshness judged
    /// is the freshness the fact records.
    ///
    /// Every error but `CommitUnknown` guarantees nothing was written. A
    /// lost COMMIT acknowledgment is `CommitUnknown(evidence id)`: a retry
    /// answers `ObservationReplayed` if the first write landed, so the filer
    /// reconciles with `retained(evidence)` rather than by retrying.
    pub async fn retain(
        &self,
        attested: &Attestation,
        max_age: Duration,
        stamp: &EventStamp,
    ) -> Result<(), OwnershipError> {
        let filed_by: ActorId = self
            .filer
            .parse()
            .map_err(|_| OwnershipError::ObserverUnauthorized)?;
        if stamp.actor() != &filed_by {
            return Err(OwnershipError::ActorMismatch);
        }
        let binding = &attested.observation.binding;
        // Validate before any lock key is built from these fields.
        super::super::validate_binding(binding)?;
        let evidence = attested.observation.evidence;
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(storage)?;
        // Bound lock waits like the native selection store. In particular,
        // a pending grant write must not hold the filing's advisory locks
        // indefinitely while the grant read waits (a4325899 F3).
        sqlx::query("SET LOCAL lock_timeout = '2s'")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        // The same order everywhere: evidence, THEN binding. The evidence
        // lock names a concurrent replay ObservationReplayed instead of a
        // key violation; the binding lock serializes the pin read and the
        // regression read with the write they judge.
        for key in [
            format!("root-lifecycle:evidence:{evidence}"),
            format!(
                "root-lifecycle:binding:{}:{}:{}:{}",
                binding.actor, binding.work_session, binding.invocation, binding.adapter
            ),
        ] {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(key)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
        let grants = grants_in(&mut tx, true).await?;
        let retained = retained_in(&mut tx, evidence).await?;
        let pinned = pinned_in(&mut tx, binding).await?;
        accept_attestation(
            &grants,
            &filed_by,
            binding,
            pinned,
            attested,
            retained.as_ref(),
            stamp.timestamp,
            max_age,
        )?;
        // Retention order is observation order: older news filed after a
        // newer observation never becomes `latest`, and an equal instant is
        // no later, so it cannot reorder the two either.
        if let Some(newest) = latest_in(&mut tx, binding).await?
            && attested.observation.observed_at <= newest.observation.observed_at
        {
            return Err(OwnershipError::ObservationRegressed);
        }
        if pinned.is_none() {
            sqlx::query(
                "INSERT INTO root_lifecycle_attestation_pins \
                 (actor, work_session, invocation, adapter, harness_incarnation) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(binding.actor.to_string())
            .bind(binding.work_session.inner().as_uuid())
            .bind(binding.invocation)
            .bind(&binding.adapter)
            .bind(attested.harness_incarnation)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        }
        // THE RETENTION BOUND: the older row goes as the newer one arrives,
        // under the binding lock and in one commit, so a reader sees one or
        // the other and a filing that does not commit removes nothing.
        sqlx::query(
            "DELETE FROM root_lifecycle_attestations \
             WHERE actor = $1 AND work_session = $2 AND invocation = $3 AND adapter = $4",
        )
        .bind(binding.actor.to_string())
        .bind(binding.work_session.inner().as_uuid())
        .bind(binding.invocation)
        .bind(&binding.adapter)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        sqlx::query(
            "INSERT INTO root_lifecycle_attestations \
             (evidence, actor, work_session, invocation, adapter, harness_incarnation, attestation) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(evidence)
        .bind(binding.actor.to_string())
        .bind(binding.work_session.inner().as_uuid())
        .bind(binding.invocation)
        .bind(&binding.adapter)
        .bind(attested.harness_incarnation)
        .bind(Json(attested))
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        let mut fact = stamp.event(
            ATTESTED_KIND,
            serde_json::json!({ "attestation": attested }),
        );
        fact.id = fact_id(evidence);
        boss_events::outbox::record_event_in_tx(&mut tx, &fact)
            .await
            .map_err(storage)?;
        // From the first COMMIT poll onwards, a transport error cannot prove
        // rollback; neither can a deferred constraint failing at COMMIT be
        // told apart from one by the error alone.
        tx.commit().await.map_err(|error| {
            tracing::warn!(%error, %evidence, "lifecycle attestation commit outcome unknown; reconcile the retained evidence");
            OwnershipError::CommitUnknown(evidence)
        })?;
        Ok(())
    }

    /// The attestation ever retained under this evidence id, if any, whether
    /// or not a newer one has replaced its row: how a filer whose commit
    /// outcome was unknown learns whether its write landed, and how the
    /// evidence an ownership receipt names is read whole.
    pub async fn retained(&self, evidence: Uuid) -> Result<Option<Attestation>, OwnershipError> {
        let mut conn = self.pool.acquire().await.map_err(storage)?;
        retained_in(&mut conn, evidence).await
    }
}

/// The observer grant registry, `root_lifecycle_observer_grants`, read as
/// it stands at each call: the production `ObserverGrants`. It ships empty
/// and only `PgObserverGrantWriter` writes it, through the grant door
/// (`super::http`, mounted with its ingress on 2026-12-10), so until the
/// owner's passkey approves a `grant-lifecycle-observer` request and the
/// runner files it, every attestation is unauthorized.
pub struct PgObserverGrants {
    pool: PgPool,
}

impl PgObserverGrants {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl ObserverGrants for PgObserverGrants {
    async fn current(&self) -> Result<Vec<ObserverGrant>, OwnershipError> {
        let mut conn = self.pool.acquire().await.map_err(storage)?;
        grants_in(&mut conn, false).await
    }
}

/// One fact per recorded observer grant, carrying the grant.
pub const GRANTED_KIND: &str = "jobs.root_invocation.observer_granted";

/// What a grant write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantOutcome {
    /// The row, the spent approval and the fact were written in one
    /// transaction, on the passkey of `approved_by` (the verified grantor).
    Granted { approved_by: Vec<ActorId> },
    /// The identical grant already stood; nothing was written and the
    /// approval was not spent.
    AlreadyGranted,
    /// The named packet is not the owner's passkey approval of exactly this
    /// grant; the sentence says why. Nothing was written.
    NotApproved(String),
    /// The approval already granted `on` (the observer it granted), and an
    /// approval grants once. Nothing was written.
    Spent { on: String },
}

/// The grant registry's writer (design 38d4db5b Q2): a grant row of
/// `root_lifecycle_observer_grants`, its spent approval and its
/// `GRANTED_KIND` fact, in one transaction, after [`judge_grant`].
///
/// THE GRANTOR IS THE APPROVAL (2026-12-10). Q2 bound grants to a request
/// David approves with his passkey, and that stamp is the one identity the
/// record verifies at a jobs-API write; the caller's `x-boss-user` is
/// asserted by any machine-token holder (review 29f9265c F1). So the
/// writer reads the named `ops-request` in its own transaction, its
/// job row held `FOR SHARE` and its `approve` step `FOR UPDATE`
/// (`crate::passkey_approval::read_in`),
/// judges it with [`super::grant_approval::judge`], and judges every
/// approver it names as a grantor with [`judge_grant`] — and the filing
/// seat (`stamp`'s actor) too, which only narrows. The approval is SPENT in
/// `root_lifecycle_observer_grant_approvals`, keyed by the request's id, so
/// it grants once, even after the row it wrote is gone (the
/// `automation_tier_approvals` shape). Every grant needs one, not only the
/// first: no other platform-admin identity is verified at the jobs API.
///
/// Its one caller is the grant door, `POST /api/jobs/observer-grants`
/// (`super::http`), which owns the platform-admin check and reads the
/// adapter's executors (`super::EveryRegisteredAgent`); nothing mounts that
/// door yet (review 29f9265c F1). Still owed as of 2026-12-10: the ops verb
/// `grant-lifecycle-observer` in `infra/ops/verbs/` with a pin tying it to
/// [`super::grant_approval::GRANT_VERB`], then the mount with its own
/// review, and the `boss observer grant` CLI verb. It grants; it never
/// widens or narrows a row that already stands, and it revokes nothing.
pub struct PgObserverGrantWriter {
    pool: PgPool,
}

impl PgObserverGrantWriter {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Grant `adapter`'s observer on `approval`, filed as `stamp`'s actor.
    /// `approvers` are the employees whose passkey may approve
    /// (`crate::publish_passkey::approvers()` at the door); `executors` are
    /// the adapter's registered executors as the owning door read them (see
    /// [`judge_grant`]).
    ///
    /// Every error and every outcome but `Granted` and `CommitUnknown`
    /// guarantees nothing was written. The identical grant already standing
    /// is `AlreadyGranted`, with no second fact and the approval unspent; a
    /// row for the same observer naming anything else is `Invalid` and left
    /// as it is. A lost COMMIT acknowledgment is `CommitUnknown(<the fact's
    /// event id>)`: a retry with the same approval answers `AlreadyGranted`
    /// if the first write landed.
    pub async fn grant(
        &self,
        adapter: &str,
        approval: Uuid,
        approvers: &[String],
        executors: &[ActorId],
        stamp: &EventStamp,
    ) -> Result<GrantOutcome, OwnershipError> {
        // The filing seat first: it also refuses an adapter no credential
        // could present, before any read.
        let grant = judge_grant(stamp.actor(), adapter, executors)?;
        let observer = grant.observer.to_string();
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(storage)?;
        // One writer at a time: the bound below counts rows a concurrent
        // grant could otherwise add between this count and this insert.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind("root-lifecycle:grants")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        // The approval, its job row and approve step held to the commit: an
        // edit or a void of the stamp and a cancellation of the request wait
        // on this grant, or this grant waits on them and sees them (review
        // 78c70f85 F1), so what is judged is what is written. A refusal
        // returns before any write; the dropped transaction rolls back.
        let Some(packet) = crate::passkey_approval::read_in(&mut tx, approval)
            .await
            .map_err(storage)?
        else {
            return Ok(GrantOutcome::NotApproved(format!(
                "approval {approval} names no packet"
            )));
        };
        let approved_by = match super::grant_approval::judge(&packet, adapter, approvers) {
            Ok(by) => by,
            Err(why) => return Ok(GrantOutcome::NotApproved(why)),
        };
        // The approvers are the verified grantor (Q2): each is judged as
        // one, so an approver who executes this adapter grants nothing.
        for by in &approved_by {
            judge_grant(by, adapter, executors)?;
        }
        let standing: Option<Vec<String>> = sqlx::query_scalar(
            "SELECT adapters FROM root_lifecycle_observer_grants WHERE observer = $1 FOR UPDATE",
        )
        .bind(&observer)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        if let Some(adapters) = standing {
            return if adapters == grant.adapters {
                Ok(GrantOutcome::AlreadyGranted)
            } else {
                tracing::warn!(%observer, "an observer grant row already names other adapters; not overwritten");
                Err(OwnershipError::Invalid)
            };
        }
        // Every read refuses a registry past its bound whole, so a grant
        // that crossed it would stop every attestation rather than add one.
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_observer_grants")
            .fetch_one(&mut *tx)
            .await
            .map_err(storage)?;
        if rows >= MAX_OBSERVER_GRANTS as i64 {
            tracing::warn!(
                max = MAX_OBSERVER_GRANTS,
                "observer grant registry is at its bound; refusing the grant"
            );
            return Err(OwnershipError::Invalid);
        }
        // SPENT ONCE: the request's id is the key, so a second grant naming
        // it — even after the row it wrote is gone — conflicts here and
        // writes nothing.
        let by: Vec<String> = approved_by.iter().map(ToString::to_string).collect();
        let spent: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO root_lifecycle_observer_grant_approvals \
             (approval, observer, adapter, approved_by) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (approval) DO NOTHING RETURNING approval",
        )
        .bind(approval)
        .bind(&observer)
        .bind(adapter)
        .bind(&by)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        if spent.is_none() {
            let on: Option<String> = sqlx::query_scalar(
                "SELECT observer FROM root_lifecycle_observer_grant_approvals WHERE approval = $1",
            )
            .bind(approval)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage)?;
            return Ok(GrantOutcome::Spent {
                on: on.unwrap_or_else(|| "an earlier grant".to_string()),
            });
        }
        sqlx::query(
            "INSERT INTO root_lifecycle_observer_grants (observer, adapters) VALUES ($1, $2)",
        )
        .bind(&observer)
        .bind(&grant.adapters)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        let fact = stamp.event(
            GRANTED_KIND,
            serde_json::json!({
                "grant": grant,
                "approval": approval,
                "approved_by": by,
            }),
        );
        boss_events::outbox::record_event_in_tx(&mut tx, &fact)
            .await
            .map_err(storage)?;
        tx.commit().await.map_err(|error| {
            tracing::warn!(%error, %observer, event = %fact.id, "observer grant commit outcome unknown; reconcile by granting again");
            OwnershipError::CommitUnknown(fact.id)
        })?;
        Ok(GrantOutcome::Granted { approved_by })
    }
}

/// Every grant row, bounded and validated whole. With `share`, each row is
/// read `FOR SHARE` (backlog a4325899, part 3): a revocation (an UPDATE or
/// DELETE of the row) pending when the filing reads is waited for and then
/// seen, and one issued after the read waits until the filing commits, so
/// no attestation is judged on a grant revoked before it is retained.
async fn grants_in(
    conn: &mut PgConnection,
    share: bool,
) -> Result<Vec<ObserverGrant>, OwnershipError> {
    let sql = if share {
        "SELECT observer, adapters FROM root_lifecycle_observer_grants \
         ORDER BY observer LIMIT $1 FOR SHARE"
    } else {
        "SELECT observer, adapters FROM root_lifecycle_observer_grants \
         ORDER BY observer LIMIT $1"
    };
    let rows: Vec<(String, Vec<String>)> = sqlx::query_as(sql)
        .bind(MAX_OBSERVER_GRANTS as i64 + 1)
        .fetch_all(conn)
        .await
        .map_err(storage)?;
    if rows.len() > MAX_OBSERVER_GRANTS {
        tracing::warn!(
            max = MAX_OBSERVER_GRANTS,
            "observer grant registry is past its bound; refusing it whole"
        );
        return Err(OwnershipError::Invalid);
    }
    rows.into_iter()
        .map(|(observer, adapters)| grant_row(observer, adapters))
        .collect()
}

/// A row is used only as exactly what it spells. A row that would parse as
/// some other principal, or name a padded or empty adapter, refuses the
/// whole read rather than being skipped: a skipped row could be the one
/// naming an actor as an observer, which is what keeps that actor from
/// ever being observed.
fn grant_row(observer: String, adapters: Vec<String>) -> Result<ObserverGrant, OwnershipError> {
    let parsed: ActorId = observer.parse().map_err(|_| OwnershipError::Invalid)?;
    let exact = |s: &str| !s.is_empty() && s.len() <= 256 && s.trim() == s;
    if !exact(&observer) || parsed.to_string() != observer || !adapters.iter().all(|a| exact(a)) {
        tracing::warn!(%observer, "malformed observer grant row; refusing the registry");
        return Err(OwnershipError::Invalid);
    }
    Ok(ObserverGrant {
        observer: parsed,
        adapters,
    })
}

fn storage(error: impl std::fmt::Display) -> OwnershipError {
    // Keep the actual SQL/transport cause where the operator can read it;
    // the domain port deliberately exposes only its bounded failure kinds.
    tracing::warn!(%error, "lifecycle attestation storage refused before commit");
    OwnershipError::Unavailable
}

/// A decoded row answers only for the identity it was read by. The schema's
/// CHECKs already tie the JSONB to its columns; this refuses a row that
/// would answer for another binding or evidence id regardless.
fn decoded(
    row: Json<Attestation>,
    binding: Option<&RootBinding>,
    evidence: Option<Uuid>,
) -> Result<Attestation, OwnershipError> {
    let attested = row.0;
    if binding.is_some_and(|b| *b != attested.observation.binding)
        || evidence.is_some_and(|e| e != attested.observation.evidence)
    {
        return Err(OwnershipError::Invalid);
    }
    Ok(attested)
}

/// Read from the log, not the table, which keeps only each root's newest
/// row. A filing stages its fact in its own transaction, so the log misses
/// none; and the outbox gives a fact up only once audit_log holds it
/// (`boss_events::outbox::prune_delivered_outbox`), so one statement over
/// both always finds it. Each half is one unique-index probe.
async fn retained_in(
    conn: &mut PgConnection,
    evidence: Uuid,
) -> Result<Option<Attestation>, OwnershipError> {
    let row: Option<Json<Attestation>> = sqlx::query_scalar(
        "SELECT payload->'attestation' FROM event_outbox WHERE event_id = $1 \
         UNION ALL \
         SELECT payload->'attestation' FROM audit_log WHERE event_id = $1 LIMIT 1",
    )
    .bind(fact_id(evidence))
    .fetch_optional(conn)
    .await
    .map_err(storage)?;
    row.map(|r| decoded(r, None, Some(evidence))).transpose()
}

async fn pinned_in(
    conn: &mut PgConnection,
    binding: &RootBinding,
) -> Result<Option<Uuid>, OwnershipError> {
    sqlx::query_scalar(
        "SELECT harness_incarnation FROM root_lifecycle_attestation_pins \
         WHERE actor = $1 AND work_session = $2 AND invocation = $3 AND adapter = $4",
    )
    .bind(binding.actor.to_string())
    .bind(binding.work_session.inner().as_uuid())
    .bind(binding.invocation)
    .bind(&binding.adapter)
    .fetch_optional(conn)
    .await
    .map_err(storage)
}

async fn latest_in(
    conn: &mut PgConnection,
    binding: &RootBinding,
) -> Result<Option<Attestation>, OwnershipError> {
    let row: Option<Json<Attestation>> = sqlx::query_scalar(
        "SELECT attestation FROM root_lifecycle_attestations \
         WHERE actor = $1 AND work_session = $2 AND invocation = $3 AND adapter = $4 \
         ORDER BY seq DESC LIMIT 1",
    )
    .bind(binding.actor.to_string())
    .bind(binding.work_session.inner().as_uuid())
    .bind(binding.invocation)
    .bind(&binding.adapter)
    .fetch_optional(conn)
    .await
    .map_err(storage)?;
    row.map(|r| decoded(r, Some(binding), None)).transpose()
}

#[async_trait]
impl AttestationSource for PgAttestationStore {
    async fn latest(&self, binding: &RootBinding) -> Result<Option<Attestation>, OwnershipError> {
        let mut conn = self.pool.acquire().await.map_err(storage)?;
        latest_in(&mut conn, binding).await
    }

    async fn pinned_incarnation(
        &self,
        binding: &RootBinding,
    ) -> Result<Option<Uuid>, OwnershipError> {
        let mut conn = self.pool.acquire().await.map_err(storage)?;
        pinned_in(&mut conn, binding).await
    }
}

/// `pub(crate)` for its approval fixtures, which the grant door's tests
/// share (`super::http`).
#[cfg(test)]
pub(crate) mod tests;
