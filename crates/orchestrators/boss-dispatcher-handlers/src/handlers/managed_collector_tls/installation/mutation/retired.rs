//! A journal attempt without its private keys (backlog ea577ba0 F3; David,
//! 2026-12-24: a key goes once its swap's outcome is recorded and its
//! certificate has expired; the fingerprints, times and outcomes stay).
//!
//! No certificate lives longer than CERTIFICATE_SECONDS, and a record holds
//! only certificates minted before it was written. So a record that old holds
//! no live one, whatever is in it, a reply cut short included. A record too
//! new, or dated ahead of this clock, is left for a later pass.
//!
//! The record without keys is whole on disk before the first key is removed.
//! A process that dies between the two leaves both, and the next pass removes
//! the rest. The completion stays: it holds hashes only.
use super::*;

const PART: &[u8] = b"tls-journal-";

/// What stays of one attempt: hashes, times and, in its completion, the
/// outcome.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retired {
    schema: u32,
    invocation: uuid::Uuid,
    before_sha256: String,
    /// None for an attempt that kept only its read: nothing was sent.
    swap: Option<Swap>,
    /// When the newest record holding a key was written, in Unix seconds.
    last_written: i64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Swap {
    intent_sha256: String,
    completion_sha256: String,
}

fn retired_name(invocation: uuid::Uuid) -> String {
    format!("tls-mutation-{invocation}-retired.json")
}
/// The attempt's files that can hold a key, as the listing found them.
fn keyed(invocation: uuid::Uuid, kept: &Kept) -> Vec<String> {
    let one = |there: bool, name: String| there.then_some(name);
    [
        one(kept.read, read_name(invocation)),
        one(kept.intent, intent_name(invocation)),
        one(kept.reply, reply_name(invocation)),
    ]
    .into_iter()
    .flatten()
    .chain(
        kept.observations
            .iter()
            .map(|observation| observation_name(invocation, *observation)),
    )
    .collect()
}
pub(super) fn remove(root: &File, name: &str) -> Result<(), Refused> {
    match rustix::fs::unlinkat(root, name, rustix::fs::AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(_) => Err(Refused),
    }
}
/// Every attempt the journal holds, once the parts dead writers left are
/// removed. Its caller holds the operation lock, so no part is being written.
pub(super) fn listed(
    root: &custody::ProtectedRoot,
    _: u32,
) -> Result<BTreeMap<uuid::Uuid, Kept>, Refused> {
    let mut parts = Vec::new();
    let mut directory = rustix::fs::Dir::read_from(&**root).map_err(|_| Refused)?;
    let mut entries = 0_usize;
    while let Some(entry) = directory.read() {
        entries += 1;
        if entries > MAX_DIRECTORY_ENTRIES {
            return Err(Refused);
        }
        let entry = entry.map_err(|_| Refused)?;
        let name = entry.file_name().to_bytes();
        if name.starts_with(PART) && name.ends_with(b".staging") {
            parts.push(String::from_utf8(name.to_vec()).map_err(|_| Refused)?);
        }
    }
    for part in &parts {
        remove(root, part)?;
    }
    if !parts.is_empty() {
        root.sync_all().map_err(|_| Refused)?;
    }
    invocations(root)
}
/// When the newest of `names` was written, once every certificate any of them
/// can hold has expired. None: not yet.
fn expired(root: &File, names: &[String]) -> Result<Option<i64>, Refused> {
    let mut newest = i64::MIN;
    for name in names {
        let file = open(root, name, OFlags::RDONLY).map_err(|_| Refused)?;
        let written = file.metadata().map_err(|_| Refused)?;
        // An age, not a stamp: a file dated ahead of this clock has none.
        let age = written.modified().map_err(|_| Refused)?.elapsed();
        if !age.is_ok_and(|age| age.as_secs() > CERTIFICATE_SECONDS.unsigned_abs()) {
            return Ok(None);
        }
        newest = newest.max(written.mtime());
    }
    Ok(Some(newest))
}
/// Keep the record without keys, read it back, then remove what held them.
fn retire(
    root: &custody::ProtectedRoot,
    owner: u32,
    record: &Retired,
    names: &[String],
) -> Result<(), Refused> {
    let name = retired_name(record.invocation);
    let bytes = encode(record)?;
    let staging = format!("tls-journal-{}.staging", uuid::Uuid::new_v4());
    launch_group::inputs::publish_new(root, &staging, &name, &bytes, owner).map_err(|_| Refused)?;
    if read(root, &name, owner, LIMIT)? != bytes {
        return Err(Refused);
    }
    remove_all(root, names)
}
fn remove_all(root: &File, names: &[String]) -> Result<(), Refused> {
    for name in names {
        remove(root, name)?;
    }
    if !names.is_empty() {
        root.sync_all().map_err(|_| Refused)?;
    }
    Ok(())
}
/// An attempt that kept only its read, `before`, whatever that holds.
pub(super) fn unsent(
    root: &custody::ProtectedRoot,
    owner: u32,
    invocation: uuid::Uuid,
    before: &[u8],
) -> Result<(), Refused> {
    let names = [read_name(invocation)];
    let Some(last_written) = expired(root, &names)? else {
        return Ok(());
    };
    let record = Retired {
        schema: SCHEMA,
        invocation,
        before_sha256: hash(before),
        swap: None,
        last_written,
    };
    retire(root, owner, &record, &names)
}
/// A swap `reference` was just judged settled from its own files.
pub(super) fn settled(
    root: &custody::ProtectedRoot,
    owner: u32,
    reference: &MutationReference,
    kept: &Kept,
) -> Result<(), Refused> {
    let invocation = reference.invocation;
    let names = keyed(invocation, kept);
    let Some(last_written) = expired(root, &names)? else {
        return Ok(());
    };
    let record = Retired {
        schema: SCHEMA,
        invocation,
        before_sha256: hash(&read(root, &read_name(invocation), owner, LIMIT)?),
        swap: Some(Swap {
            intent_sha256: reference.intent_sha256.clone(),
            completion_sha256: reference.completion_sha256.clone(),
        }),
        last_written,
    };
    retire(root, owner, &record, &names)
}
/// A retired attempt: whatever a stopped removal left goes, and a swap is
/// answered from the record and the completion it names. A record that does
/// not agree with its completion is damage, and removes nothing.
pub(super) fn finish(
    root: &custody::ProtectedRoot,
    owner: u32,
    invocation: uuid::Uuid,
    kept: &Kept,
) -> Result<Option<MutationReference>, Refused> {
    let record: Retired = parse(&read(root, &retired_name(invocation), owner, LIMIT)?)?;
    if record.schema != SCHEMA
        || record.invocation != invocation
        || record.swap.is_some() != kept.completion
    {
        return Err(Refused);
    }
    let reference = match record.swap {
        None => None,
        Some(swap) => {
            let bytes = read(root, &completion_name(invocation), owner, LIMIT)?;
            let completion: Completion = parse(&bytes)?;
            if completion.schema != SCHEMA
                || completion.invocation != invocation
                || completion.intent_sha256 != swap.intent_sha256
                || hash(&bytes) != swap.completion_sha256
            {
                return Err(Refused);
            }
            Some(MutationReference {
                invocation,
                intent_sha256: swap.intent_sha256,
                completion_sha256: swap.completion_sha256,
            })
        }
    };
    remove_all(root, &keyed(invocation, kept))?;
    Ok(reference)
}
