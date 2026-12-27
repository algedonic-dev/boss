//! The run's record where its reader looks for it (68e53553 S4; ported from
//! the saved ref feat/verify-managed-issuer-publication at 4409719770, the
//! end of launch_group/inputs/records.rs).
//!
//! `scope::FileRecords` answers every later request about a run from
//! `managed-metadata/<run>.json`: whose Pod asked, which Job, Pod and
//! workspace the run is, and under which bindings. Until this, only a test
//! wrote that file. It is written from the group's kept first record and
//! nothing else, so it can say only what that record says, and it can exist
//! only once the group was seen running and recorded. No caller hands in a
//! word of it.
//!
//! The record holds names, digests and native objects. The login is in it by
//! the name of its Secret, never by a value.
//!
//! This reads no cluster and sends nothing, and nothing calls it yet.
use super::*;

/// What a call that could not write or confirm its file left in the metadata
/// directory (builder rule 21.7). The originals it was to be written from are
/// never changed, and no file already there is replaced or removed.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum Unwritten {
    /// This call wrote nothing. The empty metadata directory may have been
    /// created on the way. A file may stand there from an earlier call: this
    /// one stopped before it could say so.
    Nothing,
    /// A part may remain under this staging name, which nothing reads. This
    /// call did not write the file itself.
    Staging(String),
    /// The whole content is under the name, but its confirmation (the syncs,
    /// the read-back, or the installation judged again afterwards) failed:
    /// whether it is durable is unknown. Asking again settles it.
    Unconfirmed(String),
    /// What stands under the name could not be read as this content. It was
    /// left as it is, and nothing here will replace it.
    Taken(String),
}

/// How the file is put in place: `publish_in`, or a test's version of it that
/// stops part way.
pub(super) type PublishIn = fn(&File, &str, &str, &[u8]) -> Result<(), Unpublished>;
pub(super) fn whole(
    directory: &File,
    staging: &str,
    name: &str,
    bytes: &[u8],
) -> Result<(), Unpublished> {
    publish_in(directory, staging, name, bytes, |file, bytes| {
        file.write_all(bytes)
    })
}

/// An open that failed for want of something this moment (a free descriptor,
/// memory, an answer from the disk), so it says nothing of what stands there.
pub(in super::super) fn passing(error: rustix::io::Errno) -> bool {
    use rustix::io::Errno;
    [
        Errno::MFILE,
        Errno::NFILE,
        Errno::NOMEM,
        Errno::INTR,
        Errno::AGAIN,
        Errno::IO,
    ]
    .contains(&error)
}

/// One file of the metadata directory being put in place for its reader, and
/// how far that got. The answer is read after the write: the installation is
/// judged again once the write returns, and a refusal there must still name
/// what it left.
#[derive(Clone)]
pub(super) struct Placing {
    name: String,
    staging: String,
    /// 0 nothing, 1 staging, 2 unconfirmed, 3 taken.
    reached: Arc<AtomicU8>,
}
impl Placing {
    /// `stem` is the file's name without its `.json`.
    pub(super) fn new(stem: &str) -> Self {
        Self {
            name: format!("{stem}.json"),
            staging: format!("{stem}-{}.staging", uuid::Uuid::new_v4()),
            reached: Arc::default(),
        }
    }
    /// Blocking: write `content` whole under the name, or confirm that what is
    /// there is that content, and make it durable. Nothing there is replaced.
    /// A file already there is compared by what its reader reads in it, never
    /// by its layout (review 243462f7 of car 4381bbf2).
    pub(super) fn place<T: Serialize + serde::de::DeserializeOwned>(
        &self,
        directory: &File,
        owner: u32,
        content: &T,
        publish: PublishIn,
    ) -> Result<(), Refused> {
        let reached = |stage: u8| self.reached.store(stage, Ordering::SeqCst);
        let there = || open(directory, &self.name, OFlags::RDONLY);
        let bytes = serde_json::to_vec(content).map_err(|_| Refused)?;
        // The reader takes no more than this.
        if bytes.len() as u64 > LIMIT {
            return Err(Refused);
        }
        match there() {
            Err(error) if error == rustix::io::Errno::NOENT => {
                let published = publish(directory, &self.staging, &self.name, &bytes);
                match published {
                    Ok(()) | Err(Unpublished::Unconfirmed) => reached(2),
                    Err(Unpublished::Staging) => reached(1),
                    Err(Unpublished::Nothing) => (),
                }
                published.map_err(|_| Refused)?;
                if read(directory, &self.name, owner, LIMIT)? != bytes {
                    return Err(Refused);
                }
            }
            Err(error) if passing(error) => return Err(Refused),
            _ => {
                reached(3);
                let found: T = serde_json::from_slice(&read(directory, &self.name, owner, LIMIT)?)
                    .map_err(|_| Refused)?;
                let value = |content: &T| serde_json::to_value(content).map_err(|_| Refused);
                if value(&found)? != value(content)? {
                    return Err(Refused);
                }
            }
        }
        reached(2);
        // An earlier call may have stopped before its syncs.
        there()
            .map_err(|_| Refused)?
            .sync_all()
            .map_err(|_| Refused)?;
        directory.sync_all().map_err(|_| Refused)
    }
    /// What a refused call left.
    pub(super) fn left(self) -> Unwritten {
        match self.reached.load(Ordering::SeqCst) {
            0 => Unwritten::Nothing,
            1 => Unwritten::Staging(self.staging),
            2 => Unwritten::Unconfirmed(self.name),
            _ => Unwritten::Taken(self.name),
        }
    }
}

impl Group {
    /// Write this group's kept record where `scope::FileRecords` reads it, or
    /// confirm the one that is there, and answer it.
    ///
    /// The write is one blocking step that owns the installation's serving
    /// owner. A caller that stops waiting leaves nothing written or the whole
    /// step done, and may ask again.
    pub(in super::super) async fn write_run_file(&self) -> Result<scope::Record, Unwritten> {
        self.write_run_file_with(whole).await
    }
    pub(in super::super) async fn write_run_file_with(
        &self,
        publish: PublishIn,
    ) -> Result<scope::Record, Unwritten> {
        let nothing = |_: Refused| Unwritten::Nothing;
        let launched = self.launched().await.map_err(nothing)?;
        let installed = self
            .store
            .metadata_directory(self.owner.clone())
            .await
            .map_err(nothing)?;
        let (run, custody) = (self.run, self.owner.clone());
        let placing = Placing::new(&run.to_string());
        let written = placing.clone();
        self.store
            .filesystem(move |root, uid| {
                let _operation = held(root, uid, &custody, &launched)?;
                // Its originals, the store root and the owner are judged here
                // as the reader judges them.
                let (kept, _) = launched
                    .kept(root, uid, &installation(&installed)?)?
                    .ok_or(Refused)?;
                // The record first: a run's file that outlived it could name
                // a Pod that a record made again would not.
                confirm(root, &record_file(run))?;
                installed
                    .read(|directory| written.place(directory, uid, &kept.record, publish))??;
                Ok(kept.record)
            })
            .await
            .map_err(|_| placing.left())
    }
}
