//! What the observer's own pod runs around its program (backlog 7bfa8db1,
//! next_action step 3; designs 38d4db5b Q1 and 3c174524; review b415f319
//! F1).
//!
//! WHY. The program ([`super::program::FactoryObserver`]) reads its
//! credential once, when it is built, and runs until it is told to stop. So
//! whatever runs it must build it only once there is a credential, and build
//! it again when the credential changes: a program still presenting a value
//! the door no longer holds is refused at every request, and nothing in it
//! would say why.
//!
//! THE CREDENTIAL. The broker mints an observer's value into one Secret,
//! `boss/lifecycle-observer-credential`, one key per adapter and slot,
//! `<adapter>.<slot>` (`credential.rotate.lifecycle-observer`, which fills
//! `current` on a first mint). The pod mounts that Secret whole and
//! presents its adapter's [`PRESENTED_SLOT`]. Until the slot holds a value
//! [`serve`] builds nothing and says so every period. A slot that could not be read
//! is not an empty one: it ends [`serve`] with an error, and the pod's
//! restart is the retry.
//!
//! A ROTATION. While the program runs, the slot is read again every period.
//! Any other answer than the value presented — a new value, none, or an
//! error — tells the program to stop, which it does between its cycles once
//! a filing under way is answered (D3). A new value or none is then read
//! afresh and served again; an error ends [`serve`]. No value is ever
//! carried out of this module but into the program it builds.
//!
//! A LIST NOBODY READ (review b415f319 F1). A run of failed lists leaves
//! launches recorded since the last whole list unwatched and finished ones
//! watched, and the program's only sign is one `Unlisted` per period.
//! [`Listing`] counts those failures and dates the last whole list, and
//! calls the gap OVERDUE once it reaches [`heartbeat`] of the declared age:
//! the interval at which a watched root's evidence is due again, so a gap
//! that long is one in which a new root could have gone a whole heartbeat
//! with nothing filed for it.
//!
//! QUIET IS SAID (review 33812434 A2). A process that waits, and one whose
//! lists are whole and whose roots are unchanged, each used to say nothing
//! at all, so its log could not be told from a dead one's. Both now report
//! every period: [`Pulse`] picks the reports worth a log line, one for each
//! [`heartbeat`], and [`keep_beat`] dates a file on every one of them, which
//! the pod's liveness probe reads. The file says the process still goes
//! round; whether its reads succeed is what the log says. A list of many
//! pages dates it at each page, since it can outlast the probe's patience
//! while it does nothing wrong.
//!
//! WHAT IT DOES NOT DO, as of 2026-12-16. The overdue alarm reaches only
//! the pod's log: the observer's credential opens three operations at the
//! jobs API, none of which files a packet, and the pod holds no other.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use tokio::sync::{oneshot, watch};

use super::heartbeat;
use super::program::{ProgramUnbuilt, Report};
use crate::root_invocation::OwnershipError;

/// The slot an observer presents: the one a first mint fills, and the one
/// a rotation moves the newest value into.
pub const PRESENTED_SLOT: &str = "current";

/// The file in the mounted Secret holding `adapter`'s presented value.
pub fn presented_file(adapter: &str) -> String {
    format!("{adapter}.{PRESENTED_SLOT}")
}

/// Where the observer's credential is read from, each time it is asked.
#[async_trait]
pub trait CredentialSlot: Send + Sync {
    /// The value, `Ok(None)` when the slot holds none, and `Err` when it
    /// could not be read — which is not the same as holding none.
    async fn read(&self) -> Result<Option<String>, String>;
}

/// The slot as the pod mounts it: [`presented_file`] of one adapter in the
/// Secret's directory, read whole on every call (a Secret mounted whole is
/// refreshed in place by the kubelet; a `subPath` never is).
#[derive(Debug, Clone)]
pub struct MountedSlot {
    dir: PathBuf,
    file: String,
}

impl MountedSlot {
    pub fn new(dir: &Path, adapter: &str) -> Self {
        Self {
            dir: dir.to_path_buf(),
            file: presented_file(adapter),
        }
    }
}

#[async_trait]
impl CredentialSlot for MountedSlot {
    async fn read(&self) -> Result<Option<String>, String> {
        let (dir, file) = (self.dir.clone(), self.file.clone());
        let at = self.dir.join(&self.file).display().to_string();
        // The machine token's reader: trimmed, bounded, a regular file only,
        // blank read as none. Its errors name the path, never the value.
        tokio::task::spawn_blocking(move || {
            boss_core::machine_token::read_slot_checked(&dir, &file)
        })
        .await
        .map_err(|e| format!("{at}: the read did not finish ({e})"))?
        .map_err(|e| e.to_string())
    }
}

/// What [`serve`] tells its caller as it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    /// The slot holds no value, so nothing is built. Said every period.
    Waiting,
    /// A program was built on the slot's value and is running.
    Started,
    /// The slot's answer changed under the running program, which was told
    /// to stop and has stopped; the slot is read again.
    Rotated,
}

/// Why [`serve`] ended other than by being told to stop.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unserved {
    #[error("the observer credential could not be read: {0}")]
    Unreadable(String),
    #[error("the observer program was not built: {0}")]
    Unbuilt(#[from] ProgramUnbuilt),
    #[error("the observer program ended: {0}")]
    Ended(#[from] OwnershipError),
    #[error("the observer program ended without being told to")]
    Untold,
}

/// What a program is handed to stop on: it resolves when [`serve`] is told
/// to stop or the slot's answer changes.
pub type Until<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Run `program` on the value in `slot` until `stop` holds `true`.
///
/// `program` builds the observer's program on the value it is given and
/// runs it until the [`Until`] it is given resolves. It is called again,
/// with the slot's new value, each time that value changes. `every` is how
/// often the slot is read, waiting and running alike.
pub async fn serve<'a, S, F, Fut>(
    slot: &'a S,
    every: std::time::Duration,
    stop: watch::Receiver<bool>,
    mut program: F,
    say: impl Fn(Served),
) -> Result<(), Unserved>
where
    S: CredentialSlot,
    F: FnMut(String, Until<'a>) -> Fut,
    Fut: Future<Output = Result<(), Unserved>>,
{
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        let Some(presented) = slot.read().await.map_err(Unserved::Unreadable)? else {
            say(Served::Waiting);
            let mut told = stop.clone();
            tokio::select! {
                () = stopped(&mut told) => return Ok(()),
                () = tokio::time::sleep(every) => continue,
            }
        };
        let (seen, change) = oneshot::channel();
        let until: Until<'a> = Box::pin({
            let mut told = stop.clone();
            let watched = presented.clone();
            async move {
                tokio::select! {
                    () = stopped(&mut told) => {}
                    changed = changed(slot, &watched, every) => {
                        // Only an error is carried: a new value stays in
                        // the slot, to be read afresh.
                        let _ = seen.send(changed);
                    }
                }
            }
        });
        say(Served::Started);
        program(presented, until).await?;
        if *stop.borrow() {
            return Ok(());
        }
        match change.await {
            Ok(Ok(())) => say(Served::Rotated),
            Ok(Err(why)) => return Err(Unserved::Unreadable(why)),
            Err(_) => return Err(Unserved::Untold),
        }
    }
}

/// Resolves once `stop` holds `true`; never, if its sender is gone without
/// saying so.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|stopped| *stopped).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Reads `slot` every `every` until its answer is not `presented`: `Ok` for
/// another value or none, `Err` for a read that failed.
async fn changed<S: CredentialSlot>(
    slot: &S,
    presented: &str,
    every: std::time::Duration,
) -> Result<(), String> {
    loop {
        tokio::time::sleep(every).await;
        match slot.read().await? {
            Some(now) if now == presented => continue,
            _ => return Ok(()),
        }
    }
}

/// Which of a run of like reports is worth a log line: the first, and one
/// again each time `every` has passed since the last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pulse {
    every: Duration,
    said: Option<DateTime<Utc>>,
}

impl Pulse {
    /// Due at once, and then once for each [`heartbeat`] of `max_age`.
    pub fn new(max_age: Duration) -> Self {
        Self {
            every: heartbeat(max_age),
            said: None,
        }
    }

    /// Whether a report told at `at` is to be said; if so, it counts as said.
    pub fn due(&mut self, at: DateTime<Utc>) -> bool {
        let due = self.said.is_none_or(|said| at - said >= self.every);
        if due {
            self.said = Some(at);
        }
        due
    }

    /// Something else was said, so the next like report is news again.
    pub fn restart(&mut self) {
        self.said = None;
    }
}

/// Write `file` anew each time `beats` is told something, until its sender
/// is gone. A write that fails is told to `failed` and tried again at the
/// next beat: the file then grows old, which is what its reader looks for.
pub async fn keep_beat(
    file: &Path,
    mut beats: watch::Receiver<()>,
    failed: impl Fn(std::io::Error),
) {
    while beats.changed().await.is_ok() {
        if let Err(e) = beat(file).await {
            failed(e);
        }
    }
}

/// Date `file` now, creating it if it is not there.
pub async fn beat(file: &Path) -> std::io::Result<()> {
    tokio::fs::write(file, b"beat\n").await
}

/// How long the program has gone without a whole list of its unfinished
/// launches (review b415f319 F1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    overdue_after: Duration,
    whole_at: DateTime<Utc>,
    failed: u64,
}

/// What [`Listing`] made of one list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListNote {
    /// A whole list was read, after this many failed in a row.
    Whole { after_failed: u64 },
    /// No whole list was read: the failures in a row, when the last whole
    /// list was read (or the program started), and whether the gap has
    /// reached [`heartbeat`] of the declared age.
    Missing {
        failed: u64,
        since: DateTime<Utc>,
        overdue: bool,
    },
    /// A list is still arriving, page by page. Not whole yet, so it dates
    /// nothing, and one that goes on past the same gap is as overdue as one
    /// that failed.
    Underway { since: DateTime<Utc>, overdue: bool },
}

impl Listing {
    /// Counting from `started`, against the age a root's evidence is
    /// declared usable for.
    pub fn new(max_age: Duration, started: DateTime<Utc>) -> Self {
        Self {
            overdue_after: heartbeat(max_age),
            whole_at: started,
            failed: 0,
        }
    }

    /// What `report`, told at `at`, says of the lists; `None` for a report
    /// that is not about one.
    pub fn note(&mut self, report: &Report<'_>, at: DateTime<Utc>) -> Option<ListNote> {
        match report {
            Report::Listed(_) => {
                let after_failed = std::mem::take(&mut self.failed);
                self.whole_at = at;
                Some(ListNote::Whole { after_failed })
            }
            Report::Unlisted(_) => {
                self.failed = self.failed.saturating_add(1);
                Some(ListNote::Missing {
                    failed: self.failed,
                    since: self.whole_at,
                    overdue: at - self.whole_at >= self.overdue_after,
                })
            }
            Report::Paged => Some(ListNote::Underway {
                since: self.whole_at,
                overdue: at - self.whole_at >= self.overdue_after,
            }),
            Report::Started(_) | Report::Round(..) | Report::Ended(_) => None,
        }
    }
}
