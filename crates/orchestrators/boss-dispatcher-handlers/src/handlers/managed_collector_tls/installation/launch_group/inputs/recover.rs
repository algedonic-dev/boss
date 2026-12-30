//! Making the proof of an ended group's renewed login again, for a broker
//! that restarted before that login was in use (68e53553 S4; ported from the
//! saved ref feat/verify-managed-issuer-publication at 4409719770,
//! managed_cache/issuer.rs `recover_verified`). It joins the context, which
//! says this broker may ask about this group, to the login store, which reads
//! back what the renewal kept (files/selection/recovery.rs).
//!
//! RECOVERED IS NOT PUBLISHED. What comes back is the store with its proof,
//! as the renewal left it, and how far the login had got. publish.rs and
//! acknowledge.rs then do what they always do, each asking the context again.
//!
//! The provider is asked for its keys and for the account, and has no way to
//! be asked for more (`verification::Reads`). Nothing here signs in, renews,
//! or locks or unlocks a login, and nothing calls it yet.
use super::publication::PublicationContext;
use super::*;
use crate::launch_controller::managed_cache::{
    files::{
        AwaitingVerification,
        publication::{Receipt, Withheld},
        selection::recovery::{Interrupted, Reached, Unrecovered},
    },
    verification::Reads,
};

/// Why there is no proof, by which half refused. The login store is closed by
/// every one of these, and holds what it held but for the provider's answers.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NotRecovered {
    /// The context did not hold when it was asked again, and this is what the
    /// asking left behind.
    Context(Unretained),
    /// The context held, and the caller's token ran out before the provider
    /// was asked, or before the proof was handed on.
    Expired,
    /// The login store's own answer, or the provider's through it.
    Login(Unrecovered),
    /// The work ended with no answer.
    Unanswered,
}

/// A store whose proof was made again, and the context that was asked last.
pub(super) struct Recovered {
    pub(super) context: PublicationContext,
    pub(super) logins: FileStore<Verified>,
    /// How far the login had got: which of the ordinary steps is owed.
    pub(super) reached: Reached,
    /// The kept publication's receipt, when it is whole.
    pub(super) published: Option<Receipt>,
}

impl PublicationContext {
    /// The whole question twice, before the provider is asked and after it
    /// answered: the context, the lease and every record of the store. The
    /// answers must be the same, or there is no proof.
    ///
    /// Each asking of the context spends a proof of who asks, so the caller
    /// brings two. As for `publish_verified`, the context handed in is spent.
    pub(super) async fn recover_verified<P: Reads>(
        self,
        logins: FileStore<AwaitingVerification>,
        provider: &P,
        [before, after]: [ipc::AuthenticatedCaller; 2],
        metadata: Arc<dyn crate::launch_metadata::Metadata>,
        clock: impl Fn() -> i64,
    ) -> Result<Recovered, NotRecovered> {
        let expired = |_: Refused| NotRecovered::Expired;
        let context = self
            .requalify(before, metadata.clone(), &clock)
            .await
            .map_err(NotRecovered::Context)?;
        let (context, logins, first) = context.interrupted(logins).await?;
        context.check_fresh(clock()).map_err(expired)?;
        let (logins, confirmed) = first
            .confirm(logins, provider)
            .await
            .map_err(NotRecovered::Login)?;
        let context = context
            .requalify(after, metadata, &clock)
            .await
            .map_err(NotRecovered::Context)?;
        let (context, logins, again) = context.interrupted(logins).await?;
        context.check_fresh(clock()).map_err(expired)?;
        let logins = logins
            .vouched_by(confirmed, &again)
            .map_err(NotRecovered::Login)?;
        Ok(Recovered {
            context,
            logins,
            reached: again.reached(),
            published: again.published().cloned(),
        })
    }
    /// This group's login as the store has it now, judged whole. The lease is
    /// found by the group's own nonce, as an acknowledgement finds it.
    async fn interrupted(
        self,
        logins: FileStore<AwaitingVerification>,
    ) -> Result<(Self, FileStore<AwaitingVerification>, Interrupted), NotRecovered> {
        tokio::task::spawn_blocking(move || {
            let (ended, record) = (&self.ended, &self.ended.record);
            let login = |why: Withheld| NotRecovered::Login(why.into());
            logins
                .is_at(&record.store_root, record.owner)
                .map_err(login)?;
            let lease = logins
                .collected_under(ended.original.nonce)
                .map_err(login)?;
            ended
                .check_lease(&lease)
                .map_err(|_| login(Withheld::OtherLease))?;
            let read = logins
                .interrupted(&record.bindings, &lease)
                .map_err(NotRecovered::Login)?;
            Ok((self, logins, read))
        })
        .await
        .unwrap_or(Err(NotRecovered::Unanswered))
    }
}
