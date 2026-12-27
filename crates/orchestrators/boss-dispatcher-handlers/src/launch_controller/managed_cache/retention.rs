//! Which retained copies of a collected login may go (68e53553,
//! decision_20261216T161934Z_emp-david): "Keep the login in use and the one
//! before it. Once a newer login is confirmed in use, the credential broker
//! deletes every older copy, and records that it did. If a renewal goes wrong
//! and BOSS locks that login, its copies stay until the problem is resolved,
//! then they go too."
//!
//! This is the judgement and its record only. It reads no file, deletes
//! nothing and has no caller. Whatever it cannot settle keeps every copy and
//! says why. The records of a renewal (receipts, intents, witnesses, states)
//! are not copies of a login: they have no `Place`, so no plan can name one.
use super::CacheError;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// A credential or login id that is safe to write down. The alphabet and the
/// bound refuse the shapes tokens have (dots, capitals, underscores, length),
/// so a token handed over in place of an id never reaches a record.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(transparent)]
pub(crate) struct Id(String);
impl Id {
    pub(crate) fn parse(text: &str) -> Result<Self, CacheError> {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if text.is_empty() || text.len() > 64 || !text.bytes().all(plain) {
            return Err(CacheError::InvalidBinding);
        }
        Ok(Self(text.into()))
    }
    /// A renewed login's generation is its lease nonce (`FileStore::collect`).
    fn renewed(nonce: Uuid) -> Self {
        Self(nonce.to_string())
    }
}

/// A SHA-256 digest, the only thing kept of a copy that went.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(transparent)]
pub(crate) struct Fingerprint(String);
impl Fingerprint {
    pub(crate) fn parse(text: &str) -> Result<Self, CacheError> {
        if !boss_jobs::execution_inputs::is_digest(text) {
            return Err(CacheError::InvalidBinding);
        }
        Ok(Self(text.into()))
    }
}

/// Every file of the private store that holds login text. Each is named by the
/// renewal that wrote it, so no caller supplies a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// The login a stream started with; its id is the enrollment that put it
    /// there, not a nonce (files/selection.rs).
    Installed(Id),
    Uploaded(Uuid),
    RenewalInput(Uuid),
    RefreshResponse(Uuid),
    Replacement(Uuid),
    Collected(Uuid),
    Published(Uuid),
}
impl Place {
    pub(crate) fn file(&self) -> String {
        match self {
            Self::Installed(first) => format!("generation-{}.auth", first.0),
            Self::Uploaded(n) => format!("upload-{n}-original.private"),
            Self::RenewalInput(n) => format!("renew-{n}-original.private"),
            Self::RefreshResponse(n) => format!("renew-{n}-refresh-response.private"),
            Self::Replacement(n) => format!("renew-{n}-replacement.private"),
            Self::Collected(n) => format!("collected-{n}.auth"),
            Self::Published(n) => format!("generation-{n}.auth"),
        }
    }
    fn renewal(&self) -> Option<Uuid> {
        match self {
            Self::Installed(_) => None,
            Self::Uploaded(n)
            | Self::RenewalInput(n)
            | Self::RefreshResponse(n)
            | Self::Replacement(n)
            | Self::Collected(n)
            | Self::Published(n) => Some(*n),
        }
    }
    /// What a run is given to sign in with, as opposed to the copies a
    /// renewal left on the way there.
    fn serves_runs(&self) -> bool {
        matches!(self, Self::Installed(_) | Self::Published(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RetainedCopy {
    pub place: Place,
    pub sha256: Fingerprint,
    pub bytes: u64,
}

/// One published login and the one it renewed; `None` for a stream's first.
#[derive(Clone, Debug)]
pub(crate) struct Login {
    pub id: Id,
    pub previous: Option<Id>,
}

/// The controller's acknowledgement that a login is in use, and the exact
/// bytes it acknowledged.
#[derive(Clone, Debug)]
pub(crate) struct InUse {
    pub login: Id,
    pub copy: Fingerprint,
    pub acknowledgement: Fingerprint,
}

/// One locked renewal: `locked` is the login that was being renewed.
#[derive(Clone, Debug)]
pub(crate) struct Quarantine {
    pub renewal: Uuid,
    pub locked: Id,
    pub resolution: Option<Resolution>,
}
/// The record that ended a quarantine, and the login the stream went on from.
#[derive(Clone, Debug)]
pub(crate) struct Resolution {
    pub resumed: Id,
    pub record: Fingerprint,
}

/// What the store holds. Each part keeps its own read failure, so a list that
/// could not be read whole is never mistaken for an empty one.
#[derive(Clone, Debug)]
pub(crate) struct Known {
    pub credential: Id,
    pub copies: Result<Vec<RetainedCopy>, CacheError>,
    pub logins: Result<Vec<Login>, CacheError>,
    pub selected: Result<Id, CacheError>,
    pub in_use: Result<Option<InUse>, CacheError>,
    pub quarantines: Result<Vec<Quarantine>, CacheError>,
}

/// Why nothing at all may go. Fixed words only, never a value that was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Doubt {
    Unreadable(&'static str),
    /// The selected login is not the one confirmed in use, or none is.
    Unacknowledged,
    Ambiguous(&'static str),
    /// There is no recorded login before the one in use.
    NoneBefore,
    NotHeld(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum KeptBecause {
    InUse,
    OneBeforeIt,
    LockedLoginUnresolved,
    /// Resolved, but no later login is confirmed in use yet.
    NothingNewerSinceResolution,
    NotKnownOlder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum WentBecause {
    OlderThanTheOneBefore,
    LockedLoginResolved,
}

/// The record of one copy that may go: what, why, and the acknowledgement
/// that allowed it. Only `judge` makes one, and it is never read back.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Retirement {
    schema: u32,
    credential: Id,
    file: String,
    login: Id,
    renewal: Option<Uuid>,
    sha256: Fingerprint,
    bytes: u64,
    why: WentBecause,
    in_use: Id,
    one_before: Id,
    acknowledgement_sha256: Fingerprint,
    resolution_sha256: Vec<Fingerprint>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Plan {
    KeepEverything(Doubt),
    Judged {
        kept: Vec<(String, KeptBecause)>,
        retired: Vec<Retirement>,
    },
}

pub(crate) fn judge(known: &Known) -> Plan {
    weigh(known).unwrap_or_else(Plan::KeepEverything)
}

fn read<'a, T>(part: &'a Result<T, CacheError>, name: &'static str) -> Result<&'a T, Doubt> {
    part.as_ref().map_err(|_| Doubt::Unreadable(name))
}

/// Each login and the one it renewed, locked renewals included: their copies
/// exist though nothing was published. Two accounts of one login are refused.
fn history(logins: &[Login], locks: &[Quarantine]) -> Result<BTreeMap<Id, Option<Id>>, Doubt> {
    let mut history = BTreeMap::new();
    for login in logins {
        if history
            .insert(login.id.clone(), login.previous.clone())
            .is_some()
        {
            return Err(Doubt::Ambiguous("a login is recorded twice"));
        }
    }
    let mut seen = BTreeSet::new();
    for lock in locks {
        let locked = Some(lock.locked.clone());
        let previous = history
            .entry(Id::renewed(lock.renewal))
            .or_insert_with(|| locked.clone());
        if !seen.insert(lock.renewal) || *previous != locked {
            return Err(Doubt::Ambiguous("a locked renewal has two accounts"));
        }
    }
    Ok(history)
}

/// The login in use, the one before it, and so on to the stream's first.
fn line<'a>(history: &'a BTreeMap<Id, Option<Id>>, in_use: &'a Id) -> Result<Vec<&'a Id>, Doubt> {
    let mut line = vec![in_use];
    let mut at = in_use;
    while let Some(previous) = history
        .get(at)
        .ok_or(Doubt::Ambiguous("a login in the line is not recorded"))?
    {
        if line.contains(&previous) {
            return Err(Doubt::Ambiguous("the line of logins returns to itself"));
        }
        line.push(previous);
        at = previous;
    }
    Ok(line)
}

/// Whose login a copy holds: a renewal is given the previous login and writes
/// the next one.
fn held<'a>(place: &'a Place, history: &'a BTreeMap<Id, Option<Id>>) -> Result<&'a Id, Doubt> {
    let (nonce, given) = match place {
        Place::Installed(first) => return Ok(first),
        Place::Uploaded(n) | Place::RenewalInput(n) => (n, true),
        Place::RefreshResponse(n)
        | Place::Replacement(n)
        | Place::Collected(n)
        | Place::Published(n) => (n, false),
    };
    let (next, previous) = history
        .get_key_value(&Id::renewed(*nonce))
        .ok_or(Doubt::Ambiguous("a copy's renewal is not recorded"))?;
    if !given {
        return Ok(next);
    }
    previous
        .as_ref()
        .ok_or(Doubt::Ambiguous("a renewal names no login before it"))
}

fn weigh(known: &Known) -> Result<Plan, Doubt> {
    let copies = read(&known.copies, "copies")?;
    let logins = read(&known.logins, "logins")?;
    let selected = read(&known.selected, "selected login")?;
    let in_use = read(&known.in_use, "acknowledgement")?;
    let locks = read(&known.quarantines, "quarantines")?;
    let in_use = in_use
        .as_ref()
        .filter(|in_use| in_use.login == *selected)
        .ok_or(Doubt::Unacknowledged)?;
    let history = history(logins, locks)?;
    let line = line(&history, &in_use.login)?;
    let one_before = *line.get(1).ok_or(Doubt::NoneBefore)?;

    let mut files = BTreeSet::new();
    let copies = copies
        .iter()
        .map(|copy| {
            if !files.insert(copy.place.file()) {
                return Err(Doubt::Ambiguous("a file is listed twice"));
            }
            Ok((copy, held(&copy.place, &history)?))
        })
        .collect::<Result<Vec<_>, _>>()?;
    // A list without the two logins that stay is not a whole list.
    let serves =
        |login: &Id, copy: &RetainedCopy, holds: &Id| copy.place.serves_runs() && holds == login;
    if !copies
        .iter()
        .any(|(copy, holds)| serves(&in_use.login, copy, holds) && copy.sha256 == in_use.copy)
    {
        return Err(Doubt::NotHeld("the login in use"));
    }
    if !copies
        .iter()
        .any(|(copy, holds)| serves(one_before, copy, holds))
    {
        return Err(Doubt::NotHeld("the login before it"));
    }

    let mut kept = Vec::new();
    let mut retired = Vec::new();
    for (copy, login) in copies {
        let file = copy.place.file();
        let touching: Vec<&Quarantine> = locks
            .iter()
            .filter(|lock| {
                *login == lock.locked
                    || *login == Id::renewed(lock.renewal)
                    || copy.place.renewal() == Some(lock.renewal)
            })
            .collect();
        match verdict(login, &line, &touching) {
            Err(why) => kept.push((file, why)),
            Ok(why) => retired.push(Retirement {
                schema: 1,
                credential: known.credential.clone(),
                file,
                login: login.clone(),
                renewal: copy.place.renewal(),
                sha256: copy.sha256.clone(),
                bytes: copy.bytes,
                why,
                in_use: in_use.login.clone(),
                one_before: one_before.clone(),
                acknowledgement_sha256: in_use.acknowledgement.clone(),
                resolution_sha256: touching
                    .iter()
                    .filter_map(|lock| lock.resolution.as_ref())
                    .map(|resolution| resolution.record.clone())
                    .collect(),
            }),
        }
    }
    Ok(Plan::Judged { kept, retired })
}

/// `line` starts with the login confirmed in use.
fn verdict(login: &Id, line: &[&Id], touching: &[&Quarantine]) -> Result<WentBecause, KeptBecause> {
    let position = line.iter().position(|of_line| *of_line == login);
    match position {
        Some(0) => return Err(KeptBecause::InUse),
        Some(1) => return Err(KeptBecause::OneBeforeIt),
        _ => (),
    }
    for lock in touching {
        let Some(resolution) = &lock.resolution else {
            return Err(KeptBecause::LockedLoginUnresolved);
        };
        // The login the stream went on from is not newer than the locked one.
        // Only a login renewed from it and confirmed in use shows that the
        // locked copies hold nothing still needed.
        if !line.iter().skip(1).any(|id| **id == resolution.resumed) {
            return Err(KeptBecause::NothingNewerSinceResolution);
        }
    }
    match (position, touching) {
        (Some(_), _) => Ok(WentBecause::OlderThanTheOneBefore),
        (None, [_, ..]) => Ok(WentBecause::LockedLoginResolved),
        (None, []) => Err(KeptBecause::NotKnownOlder),
    }
}

#[cfg(test)]
#[path = "retention/tests.rs"]
mod tests;
