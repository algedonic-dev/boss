//! Publishing the login an ended launch group collected (68e53553 S4; ported
//! from the saved ref feat/verify-managed-issuer-publication at 4409719770,
//! managed_cache/issuer.rs `publish_verified`). It joins the two halves that
//! were built apart: the context, which says this broker may ask about this
//! group, and the login store, which holds what the group's collection left.
//!
//! PUBLISHED IS NOT READY. The renewed login and its receipt are kept, and
//! the store still says Collected, so no run is given it. What makes it the
//! selected login is the controller's acknowledgement
//! (inputs/acknowledge.rs). A broker that restarted holds no proof, and
//! recovers one first (inputs/recover.rs).
//! Nothing here locks or unlocks a login. A Publish message reaches it through
//! inputs/broker.rs, which nothing mounts yet.
use super::publication::PublicationContext;
use super::*;
use crate::launch_controller::managed_cache::files::{
    PrivateVerifier,
    publication::{Receipt, Withheld},
};

/// Why nothing was published, by which half refused.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NotPublished {
    /// The context did not hold when it was asked again, and this is what the
    /// asking left behind. The login store was not touched.
    Context(Unretained),
    /// The context held, and the caller's token ran out before the store was
    /// written to.
    Expired,
    /// The login store's own answer. Only `Withheld::Stopped` wrote anything.
    Login(Withheld),
    /// The work ended with no answer. What it left is the store's to say
    /// (`FileStore::standing`).
    Unanswered,
}

impl PublicationContext {
    /// Publish what this group's collection left in `logins`, or answer the
    /// receipt of having done so already.
    ///
    /// Nothing is ever written on the context handed in. It is asked again
    /// here, which spends it, and the write is made on the one that answers:
    /// a second context somebody kept for the same run is no way around that
    /// (review ba0d76b7 A2). That one is held, and with it the installation
    /// and the generation, until the store has answered, even when the caller
    /// has stopped waiting.
    ///
    /// The store is the caller's and stays open whatever is answered: the
    /// proof in it is made once, by the renewal, and a token that ran out is
    /// no reason to lose it.
    pub(super) async fn publish_verified<V: PrivateVerifier + 'static>(
        self,
        logins: Arc<std::sync::Mutex<FileStore<V>>>,
        authentication: ipc::AuthenticatedCaller,
        metadata: Arc<dyn crate::launch_metadata::Metadata>,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Result<Receipt, NotPublished> {
        let context = self
            .requalify(authentication, metadata, &clock)
            .await
            .map_err(NotPublished::Context)?;
        context.publish_on_it(logins, clock).await
    }

    /// The write itself, on this context as it stands. For a caller that made
    /// the context in this same act and waited on nothing since; anybody
    /// else asks it again first, by `publish_verified`.
    pub(super) async fn publish_on_it<V: PrivateVerifier + 'static>(
        self,
        logins: Arc<std::sync::Mutex<FileStore<V>>>,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Result<Receipt, NotPublished> {
        let context = self;
        tokio::task::spawn_blocking(move || {
            let (ended, record) = (&context.ended, &context.ended.record);
            let login = NotPublished::Login;
            let mut logins = logins.lock().map_err(|_| login(Withheld::Unread))?;
            let lease = logins.collected().map_err(login)?;
            ended
                .check_lease(&lease)
                .map_err(|_| login(Withheld::OtherLease))?;
            logins
                .leased_from(&record.bindings, &lease, &record.store_root, record.owner)
                .map_err(login)?;
            context
                .check_fresh(clock())
                .map_err(|_| NotPublished::Expired)?;
            // Asked again by the store, because its verifier may take its time.
            let in_time = || context.check_fresh(clock()).is_ok();
            logins
                .publish_collected(&lease, in_time)
                .map_err(|why| match why {
                    Withheld::Expired => NotPublished::Expired,
                    why => login(why),
                })
        })
        .await
        .unwrap_or(Err(NotPublished::Unanswered))
    }
}
