//! Where the pool runners' pull journals are kept (item 2ae53ee2, design
//! 59d3cd97). The runner ([`crate::build_pool_runner`]) landed with a
//! [`JournalStore`] seam only test doubles filled, so a switched-on
//! runner had nowhere to commit a reservation and no read of the
//! reservations the gates' feed does not count yet.
//!
//! ONE RECORD FOR EVERY POOL, because the pools share one feed. Each
//! runner is its own process on the dev pod, and two that each committed
//! to a file of their own could both take the feed's last place. Here a
//! write takes only if the WHOLE record still reads as the load that
//! decided it, so a reservation any pool committed since then is
//! [`crate::build_pool_runner::Tick::Raced`], and the next tick counts it.
//! No journal state recurs (a reservation advances its attempt, and each
//! attempt settles once), so an equal record is an unmoved one.
//!
//! WHAT IT IS NOT. A journal is the runner's own reservation, as
//! `boss dispatch`'s station-pull journal is the transport's: it claims
//! nothing, and what a pull ended as is read from the served record
//! ([`crate::build_pool_settle`]), never from here.
//!
//! AN ABSENT RECORD IS NOT AN EMPTY ONE. A lost volume or a wrong
//! directory would otherwise read as "no pull outstanding" and forget a
//! reservation whose robot may be running. [`FileJournalStore::create`]
//! starts the record once, by a deliberate act; after it, a record that
//! is missing, unreadable or another instance's is an error, and the
//! runner starts nothing. The directory is the caller's to choose, on a
//! volume that outlives the pod: nothing here names one, and only
//! [`crate::build_pool_records::start`] calls `create`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::build_pool_plan::PoolIdentity;
use crate::build_pool_runner::{JournalStore, StoreError};
use crate::build_pool_supervisor::PullJournal;

const RECORD: &str = "pull-journals.json";
const LOCK: &str = "pull-journals.lock";
const NEXT: &str = "pull-journals.next";

/// Every pool's journal on one jobs instance.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    /// The jobs API base whose feed these pools share.
    instance: String,
    journals: Vec<PullJournal>,
}

/// One pool's door to the shared record.
#[derive(Debug)]
pub struct FileJournalStore {
    dir: PathBuf,
    instance: String,
    account: String,
    agent: String,
    pool: String,
    /// The record as the last load read it. A write spends it, so each
    /// decision is made on a load of its own.
    read: Option<Record>,
}

impl FileJournalStore {
    /// Start `instance`'s record in `dir`, which must exist. Refuses when
    /// a record is already there: starting one again would forget what it
    /// holds.
    pub fn create(dir: &Path, instance: &str) -> Result<(), StoreError> {
        let _lock = Lock::take(dir, true)?;
        let record = dir.join(RECORD);
        // `try_exists`, not `exists`: an unreadable directory is not an
        // absent record.
        match record.try_exists() {
            Ok(false) => {}
            Ok(true) => {
                return Err(StoreError(format!("{} already exists", record.display())));
            }
            Err(error) => return Err(failed("reading", &record, &error)),
        }
        replace(
            dir,
            &Record {
                instance: instance.into(),
                journals: Vec::new(),
            },
        )
    }

    /// `owner`'s door to the record [`FileJournalStore::create`] started
    /// in `dir`. It reads nothing until [`JournalStore::load`].
    pub fn new(dir: &Path, instance: &str, owner: PoolIdentity<'_>) -> Self {
        Self {
            dir: dir.into(),
            instance: instance.into(),
            account: owner.account.into(),
            agent: owner.agent.into(),
            pool: owner.pool.into(),
            read: None,
        }
    }

    /// Whether `dir` holds a record, of any instance.
    pub fn started(dir: &Path) -> Result<bool, StoreError> {
        let path = dir.join(RECORD);
        path.try_exists()
            .map_err(|error| failed("reading", &path, &error))
    }

    /// This pool's journal, for a reader that decides nothing on it. It
    /// takes no lock, so it never makes a runner's own read fail: a write
    /// replaces the record whole.
    pub fn peek(&self) -> Result<Option<PullJournal>, StoreError> {
        let record = self.record()?;
        Ok(self.own(&record)?.map(|at| record.journals[at].clone()))
    }

    fn owner(&self) -> PoolIdentity<'_> {
        PoolIdentity {
            account: &self.account,
            agent: &self.agent,
            pool: &self.pool,
        }
    }

    /// The record as it stands. The caller holds the lock.
    fn record(&self) -> Result<Record, StoreError> {
        let path = self.dir.join(RECORD);
        let bytes = std::fs::read(&path).map_err(|error| failed("reading", &path, &error))?;
        let record: Record =
            serde_json::from_slice(&bytes).map_err(|error| failed("reading", &path, &error))?;
        if record.instance != self.instance {
            return Err(StoreError(format!(
                "{} is {}'s record, not {}'s",
                path.display(),
                record.instance,
                self.instance
            )));
        }
        Ok(record)
    }

    /// Where this pool's journal stands in `record`. An entry that shares
    /// only part of its identity (a row given another account, say) may
    /// still hold a pull outstanding, so it is an error and not absence.
    fn own(&self, record: &Record) -> Result<Option<usize>, StoreError> {
        let me = self.owner();
        let mut sharing = record.journals.iter().enumerate().filter(|(_, journal)| {
            let other = journal.owner();
            other.pool == me.pool || other.account == me.account || other.agent == me.agent
        });
        match (sharing.next(), sharing.next()) {
            (None, _) => Ok(None),
            (Some((at, journal)), None) if journal.owner() == me => Ok(Some(at)),
            (Some((_, journal)), _) => Err(StoreError(format!(
                "the record holds a journal of {:?}, which {me:?} cannot take over",
                journal.owner()
            ))),
        }
    }
}

impl JournalStore for FileJournalStore {
    fn load(&mut self) -> Result<Option<PullJournal>, StoreError> {
        self.read = None;
        let _lock = Lock::take(&self.dir, false)?;
        let record = self.record()?;
        let own = self.own(&record)?.map(|at| record.journals[at].clone());
        self.read = Some(record);
        Ok(own)
    }

    fn uncounted_reservations(&mut self) -> Option<usize> {
        let record = self.read.as_ref()?;
        Some(record.journals.iter().filter(|j| j.is_pending()).count())
    }

    fn compare_and_set(
        &mut self,
        expected: Option<&PullJournal>,
        next: &PullJournal,
    ) -> Result<bool, StoreError> {
        let decided_on = self
            .read
            .take()
            .ok_or_else(|| StoreError("a write needs a load of its own first".into()))?;
        if next.owner() != self.owner() {
            return Err(StoreError(format!(
                "{:?} does not write the journal of {:?}",
                self.owner(),
                next.owner()
            )));
        }
        let _lock = Lock::take(&self.dir, false)?;
        let mut record = self.record()?;
        let own = self.own(&record)?;
        if record != decided_on || own.map(|at| &record.journals[at]) != expected {
            return Ok(false);
        }
        match own {
            Some(at) => record.journals[at] = next.clone(),
            None => record.journals.push(next.clone()),
        }
        replace(&self.dir, &record)?;
        Ok(true)
    }
}

/// The record's lock, held for one read or one write and never across a
/// tick. It is a file beside the record, which a write replaces.
struct Lock(File);

impl Lock {
    /// Taken or refused, never waited for: a runner that meets another's
    /// write reads the store again on its next tick.
    fn take(dir: &Path, create: bool) -> Result<Self, StoreError> {
        let path = dir.join(LOCK);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(|error| failed("opening", &path, &error))?;
        file.try_lock()
            .map_err(|error| failed("locking", &path, &error))?;
        Ok(Self(file))
    }
}

/// An explicit unlock, not a bare close (backlog cd70d4b0): a child the
/// runner forks at that moment holds a copy of the descriptor until it
/// execs, and only an unlock releases the lock for every copy.
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Put `record` in place whole: a reader or a crash sees the old record
/// or the new one. The caller holds the lock, so one name serves every
/// write and a write that died leaves nothing to collect.
fn replace(dir: &Path, record: &Record) -> Result<(), StoreError> {
    let path = dir.join(NEXT);
    let written = || -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(&serde_json::to_vec(record)?)?;
        file.sync_all()?;
        std::fs::rename(&path, dir.join(RECORD))
    };
    written().map_err(|error| failed("replacing the record through", &path, &error))?;
    // Past the rename the new record is what every reader reads, so this
    // failure says so: the next load, not this answer, is the truth.
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| failed("the new record stands, but not synced:", dir, &error))
}

fn failed(doing: &str, path: &Path, error: &dyn std::fmt::Display) -> StoreError {
    StoreError(format!("{doing} {}: {error}", path.display()))
}

#[cfg(test)]
#[path = "build_pool_store_tests.rs"]
mod tests;
