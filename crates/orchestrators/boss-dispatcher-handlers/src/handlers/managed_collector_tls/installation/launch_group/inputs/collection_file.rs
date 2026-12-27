//! The run's collection plan where its reader looks for it (68e53553 S4).
//!
//! `scope::FileRecords::read_collection` answers the private collector's
//! channel from two files of one directory: the run's record
//! (inputs/run_file.rs) and `collection-<run>.json`, the plan that says which
//! Job, Pod and account may hand the run's login back, and on what proof its
//! original writer had stopped. Until this, only tests wrote the plan, and
//! the saved ref never did.
//!
//! No caller hands in a plan. It arrives as `Launched`, which only the
//! collector's one CREATE answers, and it is written only when it is this
//! group's: the run and nonce of the kept intent, the workspace and stopped
//! writer of the kept record, the stop proof the installation keeps, and the
//! Job and Pod this group's generation pinned.
//!
//! The plan names Secrets and accounts and holds native objects, never a
//! login. This reads no cluster and sends nothing, and nothing calls it yet.
use super::run_file::{Placing, PublishIn, Unwritten, whole};
use super::*;
use crate::launch_controller::managed_cache::collection::Launched;

impl Group {
    /// Write the plan of this group's collector for its reader, or confirm the
    /// one that is there. A plan is never replaced: another plan for the run
    /// is refused and what is there is left.
    ///
    /// The write is one blocking step that owns the installation's serving
    /// owner. A caller that stops waiting leaves nothing written or the whole
    /// step done, and may ask again.
    pub(in super::super) async fn write_collection_file(
        &self,
        collector: Arc<Launched>,
    ) -> Result<(), Unwritten> {
        self.write_collection_file_with(collector, whole).await
    }
    pub(in super::super) async fn write_collection_file_with(
        &self,
        collector: Arc<Launched>,
        publish: PublishIn,
    ) -> Result<(), Unwritten> {
        let nothing = |_: Refused| Unwritten::Nothing;
        let launched = self.launched().await.map_err(nothing)?;
        let installed = self
            .store
            .metadata_directory(self.owner.clone())
            .await
            .map_err(nothing)?;
        collector
            .pinned(self.authority.as_ref())
            .await
            .map_err(|_| Unwritten::Nothing)?;
        let custody = self.owner.clone();
        let placing = Placing::new(&format!("collection-{}", self.run));
        let written = placing.clone();
        self.store
            .filesystem(move |root, uid| {
                let _operation = held(root, uid, &custody, &launched)?;
                let (kept, _) = launched
                    .kept(root, uid, &installation(&installed)?)?
                    .ok_or(Refused)?;
                let nonce = launched.intent.nonce;
                installed.read(|directory| {
                    let plan = collector
                        .plan(&kept.record, nonce, directory)
                        .map_err(|_| Refused)?;
                    written.place(directory, uid, plan, publish)
                })?
            })
            .await
            .map_err(|_| placing.left())
    }
}
