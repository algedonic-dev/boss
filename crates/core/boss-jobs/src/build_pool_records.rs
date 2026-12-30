//! Where a pool runner's records live, and the one act that starts them
//! (item 5f7fd06c, part of 2ae53ee2; design 59d3cd97). Every pool shares
//! one pull journal ([`crate::build_pool_store`]) and each has a robot
//! ledger of its own ([`crate::build_pool_launcher`]), under one directory
//! on a volume that outlives the pod.
//!
//! WHY ONE ACT STARTS BOTH. Each refuses to be started twice, but only the
//! two together say what a missing one means. A ledger that holds starts
//! beside no journal is a journal that was lost, and a journal that names
//! a pool beside no ledger is a ledger that was lost: a new one in either
//! place would forget a robot that may be running. [`start`] judges every
//! row before it creates anything, and creates the journal last, so one
//! that stopped between two records is finished by asking again.

use std::collections::BTreeSet;
use std::fs::DirBuilder;
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::build_pool_launcher::RobotLauncher;
use crate::build_pool_plan::PoolIdentity;
use crate::build_pool_runner::RunnerRow;
use crate::build_pool_store::FileJournalStore;
use crate::build_pool_supervisor::PullJournal;

/// `pool`'s ledger under `records`, its `:` spelled `+` as in the pool's
/// own seed file.
pub fn ledger(records: &Path, pool: &str) -> PathBuf {
    records.join(pool.replace(':', "+"))
}

/// What the records under a directory say of one pool. Reading it writes
/// nothing and takes no lock.
#[derive(Debug, PartialEq)]
pub struct Held {
    /// The outer `None` is no journal record at all, the inner one a
    /// record that names no journal of this pool yet.
    pub journal: Option<Option<PullJournal>>,
    /// The attempts its ledger holds a start of; `None` is no ledger.
    pub starts: Option<BTreeSet<u64>>,
}

pub fn held(records: &Path, instance: &str, owner: PoolIdentity<'_>) -> Result<Held, String> {
    let started = FileJournalStore::started(records).map_err(|error| error.0)?;
    let journal = started
        .then(|| FileJournalStore::new(records, instance, owner).peek())
        .transpose()
        .map_err(|error| error.0)?;
    let starts = RobotLauncher::attempts(&ledger(records, owner.pool), owner)?;
    Ok(Held { journal, starts })
}

/// Start what is missing of the records of `rows` under `records`, and
/// name each file started. Refuses, having created nothing, where one that
/// is missing was lost.
pub fn start(records: &Path, instance: &str, rows: &[RunnerRow]) -> Result<Vec<PathBuf>, String> {
    let mut missing = Vec::new();
    let mut journal = false;
    for row in rows {
        let held = held(records, instance, row.identity())?;
        let dir = ledger(records, &row.pool);
        match (&held.journal, &held.starts) {
            (None, Some(starts)) if !starts.is_empty() => {
                return Err(format!(
                    "{} holds robot starts, but {} holds no pull journal: the journal was lost, \
                     and a new one would forget what those robots hold",
                    dir.display(),
                    records.display()
                ));
            }
            (Some(Some(_)), None) => {
                return Err(format!(
                    "the pull journal names {}, but {} holds no robot ledger: the ledger was \
                     lost, and a new one would forget a robot that may be running",
                    row.pool,
                    dir.display()
                ));
            }
            _ => {}
        }
        journal |= held.journal.is_none();
        if held.starts.is_none() {
            missing.push((dir, row));
        }
    }
    private(records)?;
    let mut created = Vec::new();
    for (dir, row) in missing {
        private(&dir)?;
        RobotLauncher::create(&dir, row.identity())?;
        created.push(dir);
    }
    if journal {
        FileJournalStore::create(records, instance).map_err(|error| error.0)?;
        created.push(records.into());
    }
    Ok(created)
}

fn private(dir: &Path) -> Result<(), String> {
    match DirBuilder::new()
        // mode-bits-ok: the runner's own records, private to its account
        .mode(0o700)
        .create(dir)
    {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            Err(format!("creating {}: {error}", dir.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "build_pool_records_tests.rs"]
mod tests;
