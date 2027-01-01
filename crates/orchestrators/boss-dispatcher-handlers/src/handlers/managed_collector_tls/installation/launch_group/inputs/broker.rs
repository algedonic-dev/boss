//! The broker that answers a Publish, an Acknowledge and a Recover (backlog
//! 56b30631, 68e53553 S4). `ipc::FileBroker` holds a run's metadata scope,
//! which is no authority to publish, and refuses all three. This one holds
//! what they need: the installation, the generation it serves, and the login
//! store with the proof the renewal made, or a recovery made again.
//!
//! ONE MESSAGE, ONE CONTEXT. A message carries one proof of who sends it.
//! That proof makes the publication context, and the act is done on that very
//! context with nothing waited on between them, so nothing is owed a second
//! asking (publish.rs, `publish_on_it`). What the act needs is therefore
//! opened before the context is made.
//!
//! A RECOVERY IS TWO MESSAGES. It asks the provider, and must know its caller
//! again after the answer (recover.rs). A raw token is never kept (David,
//! 2026-12-16), so the caller sends the same Recover twice. Between them the
//! half that is done is held in memory only: a restart, a refusal or any
//! other message closes it, and the next Recover starts again. Starting again
//! costs two reads of the provider and never a token.
//!
//! A broker with no proof still answers for a login that was published before
//! it. A refusal is one of the wire's fixed words. Nothing here locks, unlocks
//! or deletes a login, and nothing mounts this broker.
use super::acknowledge::NotAcknowledged;
use super::publication::PublicationContext;
use super::publish::NotPublished;
use super::recover::{Halfway, NotRecovered};
use super::*;
use crate::launch_controller::managed_cache::{
    files::{
        AwaitingVerification,
        publication::{Receipt, Withheld},
        selection::{
            acknowledge::Unacknowledged,
            recovery::{Unrecovered, Why},
        },
    },
    verification::Reads,
};
use crate::launch_metadata::CacheError;
use boss_jobs::credentials::generation::files::ServingAuthority;

type Logins<V> = Arc<std::sync::Mutex<FileStore<V>>>;

/// What this broker has open of its login store.
pub(super) enum Held {
    /// Nothing: it has just started, or a recovery was refused.
    Nothing,
    /// A recovery between its two messages.
    Halfway(Box<Halfway>),
    /// The store with its proof, for this group, and the receipt it had when
    /// the proof was made.
    Proved {
        group: uuid::Uuid,
        logins: Logins<Verified>,
        receipt: Option<Receipt>,
    },
}

pub(super) struct LoginBroker<P> {
    pub(super) store: Arc<FileBoundStore>,
    pub(super) owner: ServingOwner,
    pub(super) serving: Arc<ServingAuthority>,
    pub(super) metadata: Arc<dyn crate::launch_metadata::Metadata>,
    pub(super) provider: P,
    /// Where the logins are, and whose the directory must be. The context
    /// compares it with the group's own record.
    pub(super) logins_at: (std::path::PathBuf, u32),
    /// Held while a message is answered, so two are answered in turn.
    pub(super) held: tokio::sync::Mutex<Held>,
    pub(super) clock: fn() -> i64,
}

#[async_trait]
impl<P: Reads> ipc::ScopedBroker for LoginBroker<P> {
    async fn apply(
        &self,
        caller: ipc::AuthenticatedCaller,
        request: ipc::Request,
    ) -> Result<ipc::Reply, CacheError> {
        match &request.phase {
            ipc::Phase::Publish { group } => {
                let mut held = self.held.lock().await;
                let receipt = if let Held::Proved { logins, .. } = &*held {
                    let context = self.context(caller, &request, *group).await?;
                    context.publish_on_it(logins.clone(), self.clock).await
                } else {
                    let logins = Arc::new(std::sync::Mutex::new(self.open(&mut held).await?));
                    let context = self.context(caller, &request, *group).await?;
                    context.publish_on_it(logins, self.clock).await
                }
                .map_err(unpublished)?;
                Ok(ipc::Reply::PublishedUnavailable { receipt })
            }
            ipc::Phase::Acknowledge { group, receipt } => {
                let mut held = self.held.lock().await;
                if let Held::Proved { logins, .. } = &*held {
                    let context = self.context(caller, &request, *group).await?;
                    context
                        .acknowledge_on_it(logins.clone(), receipt.clone(), self.clock)
                        .await
                } else {
                    let logins = Arc::new(std::sync::Mutex::new(self.open(&mut held).await?));
                    let context = self.context(caller, &request, *group).await?;
                    context
                        .acknowledge_on_it(logins, receipt.clone(), self.clock)
                        .await
                }
                .map_err(unacknowledged)?;
                Ok(ipc::Reply::Acknowledged {
                    nonce: request.nonce,
                    generation: receipt.generation().to_string(),
                })
            }
            ipc::Phase::Recover { group } => self.recover(caller, &request, *group).await,
            // The run's own phases are the metadata broker's. No wildcard: a
            // new command must choose before it compiles.
            ipc::Phase::Acquire { .. }
            | ipc::Phase::Bind {}
            | ipc::Phase::Collect {}
            | ipc::Phase::Reconcile {} => Err(CacheError::Unavailable),
        }
    }
}

impl<P: Reads> LoginBroker<P> {
    /// One of a recovery's two messages, by what this broker holds. A proof
    /// it has is not made again, and no other group's Recover closes it.
    async fn recover(
        &self,
        caller: ipc::AuthenticatedCaller,
        request: &ipc::Request,
        group: uuid::Uuid,
    ) -> Result<ipc::Reply, CacheError> {
        let nonce = request.nonce;
        let mut held = self.held.lock().await;
        if let Held::Proved {
            group: proved,
            receipt,
            ..
        } = &*held
        {
            // Only this broker could have renewed another group's login, and
            // it would hold that proof: naming one is no reason to drop ours.
            if *proved != group {
                return Err(CacheError::InvalidBinding);
            }
            let receipt = receipt.clone();
            self.context(caller, request, group).await?;
            return Ok(ipc::Reply::Recovered { nonce, receipt });
        }
        let now = (self.clock)();
        // Taken out first, so whatever ends this leaves no half behind.
        if let Held::Halfway(half) = std::mem::replace(&mut *held, Held::Nothing)
            && half.waits_for(group, now)
        {
            let context = self.context(caller, request, group).await?;
            let recovered = half
                .finish(context, self.clock)
                .await
                .map_err(unrecovered)?;
            let receipt = recovered.published;
            *held = Held::Proved {
                group,
                logins: Arc::new(std::sync::Mutex::new(recovered.logins)),
                receipt: receipt.clone(),
            };
            return Ok(ipc::Reply::Recovered { nonce, receipt });
        }
        let logins = self.open(&mut held).await?;
        let context = self.context(caller, request, group).await?;
        let half = context
            .confirm_on_it(logins, &self.provider, self.clock)
            .await
            .map_err(unrecovered)?;
        *held = Held::Halfway(Box::new(half));
        Ok(ipc::Reply::RecoveryConfirmed { nonce })
    }

    /// The login store without a proof, once what was open of it is closed:
    /// one process holds a store once.
    async fn open(&self, held: &mut Held) -> Result<FileStore<AwaitingVerification>, CacheError> {
        *held = Held::Nothing;
        let (path, owner) = self.logins_at.clone();
        tokio::task::spawn_blocking(move || FileStore::open(&path, owner, AwaitingVerification))
            .await
            .map_err(|_| CacheError::Unavailable)?
    }

    /// The context `caller` may act on, only when it is of the very group the
    /// message names. The admission it is made by is kept either way.
    async fn context(
        &self,
        caller: ipc::AuthenticatedCaller,
        request: &ipc::Request,
        group: uuid::Uuid,
    ) -> Result<PublicationContext, CacheError> {
        let context = self
            .store
            .publication_context(
                self.owner.clone(),
                self.serving.clone(),
                caller,
                request.run,
                self.metadata.clone(),
                self.clock,
            )
            .await
            .map_err(|_| CacheError::InvalidBinding)?;
        if !context.ended.named_by(request, group) {
            return Err(CacheError::InvalidBinding);
        }
        Ok(context)
    }
}

fn withheld(why: Withheld) -> CacheError {
    match why {
        Withheld::Quarantined => CacheError::Quarantined,
        Withheld::NotCollected => CacheError::Conflict,
        Withheld::OtherLease | Withheld::Disagrees(_) | Withheld::Expired => {
            CacheError::InvalidBinding
        }
        Withheld::Unread | Withheld::Unverified | Withheld::Stopped(_) => CacheError::Unavailable,
    }
}
fn unpublished(why: NotPublished) -> CacheError {
    match why {
        NotPublished::Login(why) => withheld(why),
        NotPublished::Context(_) | NotPublished::Expired => CacheError::InvalidBinding,
        NotPublished::Unanswered => CacheError::Unavailable,
    }
}
fn unacknowledged(why: NotAcknowledged) -> CacheError {
    match why {
        NotAcknowledged::Login(Unacknowledged::Login(why)) => withheld(why),
        NotAcknowledged::Login(Unacknowledged::OtherReceipt)
        | NotAcknowledged::Context(_)
        | NotAcknowledged::Expired => CacheError::InvalidBinding,
        NotAcknowledged::Login(Unacknowledged::Unpublished(_)) => CacheError::Conflict,
        NotAcknowledged::Login(Unacknowledged::Broken(_) | Unacknowledged::Stopped(_))
        | NotAcknowledged::Unanswered => CacheError::Unavailable,
    }
}
fn unrecovered(why: NotRecovered) -> CacheError {
    match why {
        NotRecovered::Context(_) | NotRecovered::Expired => CacheError::InvalidBinding,
        NotRecovered::Unanswered => CacheError::Unavailable,
        NotRecovered::Login(Unrecovered { why, .. }) => match why {
            Why::Login(why) => withheld(why),
            // Nothing to recover, or not the store the provider was asked on.
            Why::Acknowledged | Why::Changed => CacheError::Conflict,
            Why::Expired => CacheError::InvalidBinding,
            Why::Publication(_)
            | Why::Acknowledgement(_)
            | Why::Original(_)
            | Why::Provider(_)
            | Why::Unkept(_) => CacheError::Unavailable,
        },
    }
}
