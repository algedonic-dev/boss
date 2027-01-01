//! Which ended launch group a renewed login may be published for (68e53553
//! S4; ported from the saved ref feat/verify-managed-issuer-publication at
//! 4409719770, launch_group/inputs/publication.rs). A collection that ended
//! is history, kept under the generation it ran in. Publishing is an act of
//! today's broker. The context is both, held together: the whole recorded
//! group, judged again from its kept originals, beside a fresh admission of
//! the same command and the live serving authority of a generation today's
//! broker reserved.
//!
//! IT IS NOT PERMISSION TO PUBLISH. "Ended" says the group's one reader is
//! finished, and a reader that refused what it read has finished too. Whether
//! what it collected is a login is the publisher's to verify
//! (inputs/publish.rs).
//!
//! WHAT A PUBLISHER ASKS OF IT. That the lease it would settle is this
//! group's (`Ended::check_lease`), and, when it waited on anything since,
//! the whole context again (`PublicationContext::requalify`).
//!
//! What the group ran as is not judged a second way here: `Group::record`
//! already judges the kept record against every original it names, and this
//! asks it. The one thing written is the fresh admission, which `retain`
//! keeps as it keeps every other. This sends nothing, reads the cluster only
//! for that admission, and nothing calls it yet.
use super::*;
use boss_jobs::credentials::generation::{
    CompletedGroup, GenerationAuthority as _, files::ServingAuthority,
};

/// An ended group and today's right to ask about it. Only
/// `publication_context` makes one, and while it is held no other broker
/// takes the installation and no other owner serves the generation.
pub(super) struct PublicationContext {
    pub(super) ended: Ended,
    /// The fresh admission. It holds the installation's owner.
    pub(super) qualification: RetainedCommand,
    /// Held for its lock, which is what keeps the generation served.
    serving: Arc<ServingAuthority>,
}
impl PublicationContext {
    /// The context is a moment's judgement and extends no caller's lifetime.
    /// A publisher asks this again just before its own write, and once more
    /// when the login's verifier has answered.
    pub(super) fn check_fresh(&self, now: i64) -> Result<(), Refused> {
        if self.qualification.authentication.caller().expires_at <= now {
            return Err(Refused);
        }
        Ok(())
    }
    /// This context judged again whole, for a publisher that waited since,
    /// on a person or another service. The caller presents its token again,
    /// because none is ever kept (David, 2026-12-16).
    ///
    /// It is spent by the asking: after a refusal nobody holds an older
    /// context to publish by. The installation and the generation stay held
    /// until the new one holds them too.
    pub(super) async fn requalify(
        self,
        authentication: ipc::AuthenticatedCaller,
        metadata: Arc<dyn crate::launch_metadata::Metadata>,
        clock: impl Fn() -> i64,
    ) -> Result<Self, Unretained> {
        let next = self
            .qualification
            .store
            .publication_context(
                self.qualification.owner.clone(),
                self.serving.clone(),
                authentication,
                self.ended.original.run,
                metadata,
                clock,
            )
            .await?;
        // Kept files that agree with each other are a group; only the ones
        // this context was made of are this group.
        match next.ended.is(&self.ended) {
            Ok(true) => Ok(next),
            _ => Err(Unretained::AnotherGroup(next.qualification.name)),
        }
    }
}

/// A group whose creates were answered, whose first running record is kept,
/// and whose collection has ended.
pub(super) struct Ended {
    pub(super) original: OriginalIntent,
    request: ipc::Request,
    pub(super) record: scope::Record,
    pub(super) completed: CompletedGroup,
}
impl Ended {
    /// Whether `request` names this group: the group its collector read for,
    /// the nonce its login was leased under, and the credential.
    pub(super) fn named_by(&self, request: &ipc::Request, group: uuid::Uuid) -> bool {
        self.completed.group() == group
            && self.request.nonce == request.nonce
            && self.request.credential == request.credential
    }
    /// The same intent, first running record and finished read.
    pub(super) fn is(&self, other: &Self) -> Result<bool, Refused> {
        let record = |ended: &Self| serde_json::to_value(&ended.record).map_err(|_| Refused);
        Ok(self.completed.intent() == other.completed.intent()
            && self.completed.permit() == other.completed.permit()
            && self.completed.completion() == other.completed.completion()
            && record(self)? == record(other)?)
    }
    /// `lease` is the one this group's intent names, bound to the very Pod
    /// and container its record says ran. A lease never bound is refused: it
    /// was taken, and nothing says this group ran under it.
    pub(super) fn check_lease(
        &self,
        lease: &crate::launch_controller::managed_cache::Lease,
    ) -> Result<(), Refused> {
        let plan = lease.worker_plan().map_err(|_| Refused)?;
        let named = &self.original.intent["lease_binding"];
        let ran = records::job_binding(&self.record.original_job, &self.record.prepared)?
            .observe_running(
                &self.record.original_job,
                &serde_json::json!({"apiVersion":"v1","kind":"PodList",
                    "metadata":{"resourceVersion":"kept:first"},
                    "items":[self.record.original_pod]}),
            )
            .map_err(|_| Refused)?;
        let same = ["run", "nonce", "credential", "issuer", "principal"]
            .iter()
            .all(|key| plan[key] == named[key]);
        if !same
            || plan["generation"] != named["cache_generation"]
            || plan["binding"] != ran.identity()
        {
            return Err(Refused);
        }
        Ok(())
    }
    /// `command`, admitted now, is the one this group ran, for the same Pod
    /// and account and under the same bindings.
    fn asked_again(&self, command: &Command) -> Result<(), Refused> {
        let prepared = serde_json::to_value(&command.prepared).map_err(|_| Refused)?;
        if prepared != self.original.intent["prepared"]
            || command.bindings != self.record.bindings
            || command.controller["metadata"]["uid"] != self.record.controller_pod_uid.to_string()
            || command.account["metadata"]["uid"] != self.record.controller_sa_uid.to_string()
        {
            return Err(Refused);
        }
        Ok(())
    }
}

/// A past producer may be read about. Only the incarnation that holds the
/// installation now may serve the generation a publication stands on.
pub(super) fn current_producer(
    producer: &Incarnation,
    selected: &Incarnation,
) -> Result<(), Refused> {
    if producer != selected {
        return Err(Refused);
    }
    Ok(())
}

impl FileBoundStore {
    /// The context for `run`'s ended group, or what the refusal left behind.
    /// Everything already kept is judged before the admission, so a group
    /// that cannot be published for writes nothing.
    pub(super) async fn publication_context(
        self: &Arc<Self>,
        owner: ServingOwner,
        serving: Arc<ServingAuthority>,
        authentication: ipc::AuthenticatedCaller,
        run: uuid::Uuid,
        metadata: Arc<dyn crate::launch_metadata::Metadata>,
        clock: impl Fn() -> i64,
    ) -> Result<PublicationContext, Unretained> {
        let nothing = |_: Refused| Unretained::Nothing;
        self.serves(&owner, &serving).await.map_err(nothing)?;
        let ended = self
            .ended_group(&owner, serving.clone(), run)
            .await
            .map_err(nothing)?;
        let qualification = admit_command(
            &ended.request,
            authentication,
            metadata,
            &clock,
            self.clone(),
            owner.clone(),
        )
        .await?;
        // From here the admission is kept, so every refusal names it.
        let name = qualification.name.clone();
        let kept = |_: Refused| Unretained::Kept(name.clone());
        ended.asked_again(&qualification.command).map_err(kept)?;
        // The admission read the cluster: custody and expiry are judged last.
        self.serves(&owner, &serving).await.map_err(kept)?;
        let context = PublicationContext {
            ended,
            qualification,
            serving,
        };
        context.check_fresh(clock()).map_err(kept)?;
        Ok(context)
    }
    /// `serving` is the live owner of a generation of this installation that
    /// the broker holding the installation now reserved itself.
    async fn serves(
        &self,
        owner: &ServingOwner,
        serving: &Arc<ServingAuthority>,
    ) -> Result<(), Refused> {
        let generation = serving.generation();
        current_producer(
            &self.generation_producer(generation).await?,
            &self.owner_incarnation(owner).await?,
        )?;
        let kept = self.generation_authority(generation).await?;
        let serving = serving.clone();
        tokio::task::spawn_blocking(move || kept.matches_serving(&serving))
            .await
            .map_err(|_| Refused)?
            .map_err(|_| Refused)
    }
    /// The run's group, whole, from what is kept. Its generation is the one
    /// its intent names, which need not be the one served now.
    async fn ended_group(
        self: &Arc<Self>,
        owner: &ServingOwner,
        serving: Arc<ServingAuthority>,
        run: uuid::Uuid,
    ) -> Result<Ended, Refused> {
        let custody = owner.clone();
        let (bytes, original, reserved_by) = self
            .filesystem(move |root, uid| {
                let _operation = custody::operation_lock(root, uid)?;
                custody::owner_at(root, uid, &custody)?;
                custody::resolve(root, uid, &custody.custody)?;
                let (bytes, original) = OriginalIntent::kept(root, uid, &custody, run)?;
                // The custody that reserved it, which `Group::resume` holds to
                // be the present one. Here it is only read about.
                let reserved_by = custody::resolve(root, uid, &original.custody_sha256)?;
                Ok((bytes, original, reserved_by))
            })
            .await?;
        if self.generation_producer(original.generation).await? != reserved_by {
            return Err(Refused);
        }
        let request: ipc::Request =
            serde_json::from_value(original.intent["request"].clone()).map_err(|_| Refused)?;
        // To read its record and no more: `record` asks no authority anything,
        // and this handle, which may not be its generation's, goes no further.
        let record = Group {
            store: self.clone(),
            owner: owner.clone(),
            run,
            original: bytes.clone(),
            authority: serving,
        }
        .record()
        .await?
        .ok_or(Refused)?;
        if request.nonce != original.nonce
            || original.intent["lease_binding"] != lease_binding(&request, &record.bindings)?
        {
            return Err(Refused);
        }
        // The collection was launched and read by the run's file, so that
        // file still says what the record says.
        let read = scope::FileRecords::from_installation(self, owner.clone())
            .await
            .map_err(|_| Refused)?;
        let read = scope::BrokerRecords::read(&read, run)
            .await
            .map_err(|_| Refused)?;
        let value = |record: &scope::Record| serde_json::to_value(record).map_err(|_| Refused);
        if value(&read)? != value(&record)? {
            return Err(Refused);
        }
        let history = self.generation_authority(original.generation).await?;
        let (completed, _) =
            tokio::task::spawn_blocking(move || history.retained_completed_group(run))
                .await
                .map_err(|_| Refused)?
                .map_err(|_| Refused)?;
        if *completed.intent() != serde_json::from_slice::<Value>(&bytes).map_err(|_| Refused)? {
            return Err(Refused);
        }
        Ok(Ended {
            original,
            request,
            record,
            completed,
        })
    }
}
