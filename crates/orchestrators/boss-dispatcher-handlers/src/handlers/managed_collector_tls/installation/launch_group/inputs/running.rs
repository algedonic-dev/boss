//! How a launch group comes to its first running record (68e53553 S4). The
//! saved ref's version of this sits inside its PublicationContext, which is
//! not ported; this is the part before it.
//!
//! One call is one look. The group's Job, that Job's Pods and the workspace
//! are read through the broker's fixed native reader, then all three again.
//! Only a group seen running in both rounds is worth an admission, and the
//! command is admitted AFTER those reads: an admission older than what it is
//! kept beside could name a run that had already changed. The caller hands
//! in its proof and the ports to read through, never an observation.
//!
//! A Job still waiting for its Pod is an ordinary answer and writes nothing,
//! so its caller may look again. An answer that is refused is kept as the
//! cluster sent it, because the refusal itself says only `Refused`.
//! Nothing calls this yet, and no account holds the right to these reads.
//! A caller owes its own bound on how often it looks: a look that finds the
//! group running keeps one more admission, also when its record is already
//! kept. Whatever deletes admissions must spare the one a record names.
use super::records::{
    Launched, Observation, Publish, Round, Unrecorded, confirm, held, record_file,
};
use super::*;
use crate::handlers::managed_collector_tls::observer::NativeReads;
use crate::launch_binding::JobBinding;
use std::sync::OnceLock;

/// How many refused looks a run keeps of each class. A caller looks again
/// and again, so without a bound it could fill the protected root. The first
/// ones are kept and none is replaced; a later one is only answered. The part
/// a failed write leaves takes one of these places too, so a disk that fails
/// every write is bounded the same way.
const REFUSALS_KEPT: usize = 4;

/// What a look that answers no record saw, and what it may have left
/// (builder rule 21.7). Nothing was sent.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unobserved {
    /// The group's own originals do not name a Job and a workspace to look
    /// for. Nothing was read from the cluster and nothing was written.
    Nothing,
    /// The Job is the group's own and has no Pod yet, or one still Pending.
    /// Nothing was written; look again.
    Waiting,
    /// The cluster did not answer with this group running, and this is what
    /// keeping its replies left. Only `Kept` names a file read back whole
    /// and confirmed. `Nothing` is also the answer when the run already
    /// keeps as many as it may, or its group is no longer the one the
    /// protected root holds.
    Refused(Unretained),
    /// Seen running, but the admission after it handed on no command.
    Unadmitted(Unretained),
    /// Seen running and admitted, but no record was answered.
    Unrecorded(Unrecorded),
}

/// Why a look ended before the group was seen running twice.
enum Ended {
    Waiting,
    /// A reply that was not a whole answer to its read: no right, no
    /// connection, or a body cut short.
    Unread,
    /// Whole answers that are not this group running.
    Judged,
}
impl Ended {
    /// The class a refusal is kept under. A cluster that cannot be reached
    /// must not use up the room of the refusals that say what was wrong.
    fn class(&self) -> Option<&'static str> {
        match self {
            Self::Waiting => None,
            Self::Unread => Some("unread"),
            Self::Judged => Some("judged"),
        }
    }
}

/// One look, with every reply it drew, in order, as the cluster sent it.
struct Look {
    native: Arc<dyn NativeReads>,
    replies: Vec<NativeReply>,
}
impl Look {
    async fn read(&mut self, target: Target) -> Result<&NativeReply, Ended> {
        let reply = self.native.read(target).await.map_err(|_| Ended::Unread)?;
        self.replies.push(reply);
        self.replies.last().ok_or(Ended::Unread)
    }
    async fn object(&mut self, target: Target) -> Result<Value, Ended> {
        let reply = self.read(target.clone()).await?;
        reply.object_for(&target).map_err(|_| Ended::Unread)
    }
    /// The group's Job, Pods and workspace twice over, judged as the record
    /// will judge them. The Pods are asked for by the uid of the Job this
    /// group created, never by a name another Job could take.
    async fn twice(&mut self, launched: &Launched, job: &JobBinding) -> Result<Observation, Ended> {
        let first = self.round(launched, job, true).await?;
        let last = self.round(launched, job, false).await?;
        let observation = Observation { first, last };
        launched
            .running(job, &observation)
            .map_err(|_| Ended::Judged)?;
        Ok(observation)
    }
    async fn round(
        &mut self,
        launched: &Launched,
        binding: &JobBinding,
        first: bool,
    ) -> Result<Round, Ended> {
        let job = self
            .object(Target::ComputeJob(binding.name().to_owned()))
            .await?;
        let pods = self
            .read(Target::ComputePods(binding.uid().to_owned()))
            .await?
            .pods_of(binding.uid())
            .map_err(|_| Ended::Unread)?;
        // Only at first: a Pod seen running and then not there is gone, and
        // the pair of rounds is refused for it.
        if first && binding.scheduling(&job, &pods).map_err(|_| Ended::Judged)? {
            return Err(Ended::Waiting);
        }
        let workspace = crate::launch_job::workspace_name(&launched.intent.run.to_string());
        let workspace = self.object(Target::Workspace(workspace)).await?;
        Ok(Round {
            job,
            pods,
            workspace,
        })
    }
}

impl Group {
    /// Look at this group once and, when it is seen running, keep its first
    /// running record or answer the one it has. The command is the group's
    /// own, read from its intent, and is admitted again after the look.
    ///
    /// The work is its own task: a caller that stops waiting does not stop it
    /// between its writes.
    pub(super) async fn record_running(
        self: Arc<Self>,
        native: Arc<dyn NativeReads>,
        authentication: ipc::AuthenticatedCaller,
        metadata: Arc<dyn crate::launch_metadata::Metadata>,
        clock: impl Fn() -> i64 + Clone + Send + Sync + 'static,
    ) -> Result<scope::Record, Unobserved> {
        use tracing::instrument::WithSubscriber;
        let name = record_file(self.run);
        tokio::spawn(
            self.record_running_owned(native, authentication, metadata, clock)
                .with_subscriber(tracing::subscriber::NoSubscriber::default()),
        )
        .await
        .unwrap_or(Err(Unobserved::Unrecorded(Unrecorded::Record(name))))
    }
    async fn record_running_owned(
        self: Arc<Self>,
        native: Arc<dyn NativeReads>,
        authentication: ipc::AuthenticatedCaller,
        metadata: Arc<dyn crate::launch_metadata::Metadata>,
        clock: impl Fn() -> i64 + Clone + Send + Sync + 'static,
    ) -> Result<scope::Record, Unobserved> {
        let nothing = |_: Refused| Unobserved::Nothing;
        let launched = self.launched().await.map_err(nothing)?;
        let job = launched.binding().map_err(nothing)?;
        let request: ipc::Request =
            serde_json::from_value(launched.intent.intent["request"].clone())
                .map_err(|_| Unobserved::Nothing)?;
        let mut look = Look {
            native,
            replies: Vec::new(),
        };
        let observation = match look.twice(&launched, &job).await {
            Ok(observation) => observation,
            Err(ended) => {
                let Some(class) = ended.class() else {
                    return Err(Unobserved::Waiting);
                };
                let kept = self.keep_refused(launched, class, look.replies).await;
                return Err(Unobserved::Refused(kept));
            }
        };
        let admitted = admit_command(
            &request,
            authentication,
            metadata,
            clock.clone(),
            self.store.clone(),
            self.owner.clone(),
        )
        .await
        .map_err(Unobserved::Unadmitted)?;
        self.keep_record(admitted, observation, clock)
            .await
            .map_err(Unobserved::Unrecorded)
    }
    /// Keep a refused look whole, under the first free of its class's names,
    /// and answer what that left. The same replies again are the same file.
    async fn keep_refused(
        &self,
        launched: Launched,
        class: &'static str,
        replies: Vec<NativeReply>,
    ) -> Unretained {
        self.keep_refused_with(launched, class, replies, publish_new)
            .await
    }
    /// `keep_refused` with the publication handed in, so a test can end it
    /// at each stage and see that the answer names what was left there.
    pub(super) async fn keep_refused_with(
        &self,
        launched: Launched,
        class: &'static str,
        replies: Vec<NativeReply>,
        publish: Publish,
    ) -> Unretained {
        let Ok(bytes) = serde_json::to_vec(&serde_json::json!({"schema":1,"run":self.run,
            "group_sha256":crate::launch_controller::hash(&self.original),
            "replies":replies}))
        else {
            return Unretained::Nothing;
        };
        // Read after the closure: the root is checked again once it returns,
        // and a refusal there must still name what the closure left.
        let left = Arc::new(OnceLock::new());
        let (run, custody, seen) = (self.run, self.owner.clone(), left.clone());
        let checked = self
            .store
            .filesystem(move |root, uid| {
                let _operation = held(root, uid, &custody, &launched)?;
                // Whole only when read back as written, and durable only
                // when the directory is synced as well.
                let whole = |name: &str| {
                    read(root, name, uid, ADMISSION_LIMIT).is_ok_and(|kept| kept == bytes)
                };
                let free = |name: &str| {
                    open(root, name, OFlags::RDONLY)
                        .is_err_and(|error| error == rustix::io::Errno::NOENT)
                };
                for n in 0..REFUSALS_KEPT {
                    let slot = format!("launch-refused-{run}-{class}-{n}");
                    let (name, staging) = (format!("{slot}.private"), format!("{slot}.staging"));
                    let reached = if whole(&name) {
                        if confirm(root, &name).is_ok() {
                            Unretained::Kept(name)
                        } else {
                            Unretained::Unconfirmed(name)
                        }
                    } else if free(&name) && free(&staging) {
                        match publish(root, &staging, &name, &bytes, uid) {
                            Ok(()) if whole(&name) => Unretained::Kept(name),
                            Ok(()) | Err(Unpublished::Unconfirmed) => Unretained::Unconfirmed(name),
                            Err(Unpublished::Staging) => Unretained::Staging(staging),
                            Err(Unpublished::Nothing) => Unretained::Nothing,
                        }
                    } else {
                        // Taken: by another refusal, by one that cannot be
                        // read back, or by the part a failed write left.
                        continue;
                    };
                    let _ = seen.set(reached);
                    break;
                }
                Ok(())
            })
            .await;
        match left.get() {
            None => Unretained::Nothing,
            Some(Unretained::Kept(name)) if checked.is_err() => {
                Unretained::Unconfirmed(name.clone())
            }
            Some(reached) => reached.clone(),
        }
    }
}
