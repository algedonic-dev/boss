//! The controller's acknowledgement of the login an ended launch group
//! published (68e53553 S4; ported from the saved ref
//! feat/verify-managed-issuer-publication at 4409719770,
//! managed_cache/issuer.rs `acknowledge_verified`). It joins the context,
//! which says this broker may ask about this group, to the login store, which
//! alone can put a published login in use.
//!
//! ONLY AN ANSWERED RECEIPT IS AN ACKNOWLEDGEMENT. Any other answer, or none,
//! says the login may not be in use, and the store leases it to nobody until
//! its own record says it is (files/selection/acknowledge.rs). Nothing here
//! locks or unlocks a login. An Acknowledge message reaches it through
//! inputs/broker.rs, which nothing mounts yet.
use super::publication::PublicationContext;
use super::*;
use crate::launch_controller::managed_cache::files::{
    PrivateVerifier,
    publication::{Receipt, Withheld},
    selection::acknowledge::{Acknowledged, Asked, Unacknowledged},
};

/// Why nothing is acknowledged, by which half refused.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NotAcknowledged {
    /// The context did not hold when it was asked again, and this is what the
    /// asking left behind. The login store was not touched.
    Context(Unretained),
    /// The context held, and the caller's token ran out before the store was
    /// written to.
    Expired,
    /// The login store's own answer. Only `Unacknowledged::Stopped` wrote
    /// anything.
    Login(Unacknowledged),
    /// The work ended with no answer. What it left is the store's to say
    /// (`FileStore::acknowledgement_of`).
    Unanswered,
}

impl PublicationContext {
    /// Put the login this group published in use, or answer the receipt of
    /// having done so already. `received` is the caller's copy of the
    /// publication's receipt, and the store compares it with its own.
    ///
    /// As for `publish_verified`, the context handed in is spent and the
    /// store is written to on the one that answers, whose kept admission the
    /// store's intent names. It is held until the store has answered, even
    /// when the caller has stopped waiting.
    ///
    /// The lease is found by the group's own nonce and not by the store's
    /// state, which names it no more once the login is in use.
    pub(super) async fn acknowledge_verified<V: PrivateVerifier + 'static>(
        self,
        logins: Arc<std::sync::Mutex<FileStore<V>>>,
        received: Receipt,
        authentication: ipc::AuthenticatedCaller,
        metadata: Arc<dyn crate::launch_metadata::Metadata>,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Result<Acknowledged, NotAcknowledged> {
        let context = self
            .requalify(authentication, metadata, &clock)
            .await
            .map_err(NotAcknowledged::Context)?;
        context.acknowledge_on_it(logins, received, clock).await
    }

    /// The write itself, on this context as it stands, for a caller that made
    /// it in this same act (`publish_on_it`).
    pub(super) async fn acknowledge_on_it<V: PrivateVerifier + 'static>(
        self,
        logins: Arc<std::sync::Mutex<FileStore<V>>>,
        received: Receipt,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Result<Acknowledged, NotAcknowledged> {
        let context = self;
        tokio::task::spawn_blocking(move || {
            let (ended, record) = (&context.ended, &context.ended.record);
            let login = |why| NotAcknowledged::Login(Unacknowledged::Login(why));
            let mut logins = logins.lock().map_err(|_| login(Withheld::Unread))?;
            logins
                .is_at(&record.store_root, record.owner)
                .map_err(login)?;
            let lease = logins
                .collected_under(ended.original.nonce)
                .map_err(login)?;
            ended
                .check_lease(&lease)
                .map_err(|_| login(Withheld::OtherLease))?;
            let asked = Asked {
                admission: context.qualification.name.clone(),
                sha256: context.qualification.sha256.clone(),
            };
            context
                .check_fresh(clock())
                .map_err(|_| NotAcknowledged::Expired)?;
            // Asked again by the store, because its verifier may take its time.
            let in_time = || context.check_fresh(clock()).is_ok();
            logins
                .acknowledge_published(&record.bindings, &lease, &received, asked, in_time)
                .map_err(|why| match why {
                    Unacknowledged::Login(Withheld::Expired) => NotAcknowledged::Expired,
                    why => NotAcknowledged::Login(why),
                })
        })
        .await
        .unwrap_or(Err(NotAcknowledged::Unanswered))
    }
}
