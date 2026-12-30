//! The TLS Secret's swap journal (68e53553 S4; ported from the saved ref
//! feat/verify-managed-issuer-publication at 4409719770, mutation.rs). Every
//! swap of the one named Secret is written down before it is sent: the
//! native read it was judged against, then an intent naming the exact
//! request, then the reply kept whole, then a completion naming the verdict.
//! An intent with no completion is UNKNOWN, and until it is settled no later
//! swap is sent: an unknown outcome is never permission to send again. A
//! fresh read settles it one of two ways: it shows exactly the data the swap
//! asked for, or it shows the Secret at another version than the swap was
//! conditional on, so the swap can no longer land. While the Secret still
//! stands at that version the request may be on its way, so the journal moves
//! the Secret off it with a write that changes no slot, and reads again
//! (backlog ea577ba0 F2).
//!
//! A record is whole under its name or not there: it is written and synced
//! under a staging name, then renamed (ea577ba0 F1). And a swap is its own
//! task: a caller that stops waiting does not stop it part way.
//!
//! A reply is judged as evidence, never from its status alone (review
//! ce0c9155 B3): a 200 closed early reads as status 200 with no error, so a
//! swap is Written only when the body parses and names the exact uid, a new
//! version and the intended data. A damaged record refuses with the fixed
//! `Refused`, never serde's text, which can quote the value it found (review
//! ce0c9155 B4).
//!
//! A record holds the slots' private keys. They go once the swap is settled
//! and every certificate they can belong to has expired, and what stays is a
//! record with no key in it (mutation/retired.rs, ea577ba0 F3).
//!
//! Source only: nothing calls it yet. The lifecycle's Secret writes still go
//! through the plain store; routing them here, and the custody handoff that
//! checks a predecessor's journal, are later parts of S4.
use super::super::observer::{NativeReply, Target, TlsNative, swap_preconditions};
use super::*;
use std::collections::BTreeMap;

#[path = "mutation/retired.rs"]
mod retired;

const SCHEMA: u32 = 1;
/// The most swap attempts one installation's journal holds, an attempt that
/// kept only its read included. At the bound the journal refuses; it never
/// forgets one. Four swaps carry a generation from staged to retired.
const MAX_MUTATIONS: usize = 4 * MAX_RETIRED_GENERATIONS + 16;
/// The most entries the protected root is read for when the journal lists it.
const MAX_DIRECTORY_ENTRIES: usize = 32 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    schema: u32,
    invocation: uuid::Uuid,
    installation: uuid::Uuid,
    original_sha256: String,
    custody_sha256: String,
    before_sha256: String,
    request: Value,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
enum Verdict {
    Written,
    Moved,
    ObservedIntentState,
    /// The Secret moved off the version the swap was conditional on and does
    /// not hold what it asked for. The swap cannot land any more; whether it
    /// landed and was replaced since is not said.
    Overtaken,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    schema: u32,
    invocation: uuid::Uuid,
    intent_sha256: String,
    reply_sha256: Option<String>,
    observation: Option<uuid::Uuid>,
    observation_sha256: Option<String>,
    verdict: Verdict,
}
/// One settled swap, as the custody handoff will compare journals.
#[derive(PartialEq, Eq)]
pub(super) struct MutationReference {
    invocation: uuid::Uuid,
    intent_sha256: String,
    completion_sha256: String,
}

fn read_name(invocation: uuid::Uuid) -> String {
    format!("tls-native-read-{invocation}.json")
}
fn intent_name(invocation: uuid::Uuid) -> String {
    format!("tls-mutation-{invocation}-intent.json")
}
fn reply_name(invocation: uuid::Uuid) -> String {
    format!("tls-mutation-{invocation}-reply.json")
}
fn completion_name(invocation: uuid::Uuid) -> String {
    format!("tls-mutation-{invocation}-completion.json")
}
fn observation_name(invocation: uuid::Uuid, observation: uuid::Uuid) -> String {
    format!("tls-mutation-{invocation}-observation-{observation}.json")
}
fn hash(bytes: &[u8]) -> String {
    use rsa::sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}
/// A kept record, or the fixed refusal: serde's message is dropped here and
/// never reaches a caller or a log (review ce0c9155 B4).
fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Refused> {
    serde_json::from_slice(bytes).map_err(|_| Refused)
}
fn encode(value: &impl Serialize) -> Result<Vec<u8>, Refused> {
    serde_json::to_vec(value).map_err(|_| Refused)
}
fn decoded_data(value: &Value) -> Result<BTreeMap<String, String>, Refused> {
    use base64::Engine;
    let Some(value) = value.as_object() else {
        return Err(Refused);
    };
    value
        .iter()
        .map(|(key, value)| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(value.as_str().ok_or(Refused)?)
                .map_err(|_| Refused)?;
            Ok((key.clone(), String::from_utf8(bytes).map_err(|_| Refused)?))
        })
        .collect()
}
/// The Secret a reply carries, only from a whole 200 whose body parses and
/// matches itself field by field.
fn secret(reply: &NativeReply) -> Result<SecretData, Refused> {
    let value = reply.object_for(&Target::Secret)?;
    let observed = SecretData {
        uid: field(&value, "/metadata/uid")?.into(),
        version: field(&value, "/metadata/resourceVersion")?.into(),
        data: match value.get("data") {
            Some(data) => decoded_data(data)?,
            None => Default::default(),
        },
    };
    if uuid::Uuid::parse_str(&observed.uid)
        .map_err(|_| Refused)?
        .is_nil()
    {
        return Err(Refused);
    }
    reply.matches_secret(&observed)?;
    Ok(observed)
}
impl Intent {
    /// The Secret this intent asks for: the read it was judged against, with
    /// exactly its request's data laid over it.
    fn expected(&self, original: &Original, before: &NativeReply) -> Result<SecretData, Refused> {
        let before = secret(before)?;
        let metadata = self
            .request
            .get("metadata")
            .and_then(Value::as_object)
            .ok_or(Refused)?;
        if self.schema != SCHEMA
            || self.invocation.is_nil()
            || self.installation != original.installation
            || self.original_sha256 != original.sha256()?
            || before.uid != original.uid()?
            || metadata.len() != 2
            || self.request.as_object().ok_or(Refused)?.len() != 2
            || self.request["metadata"]["uid"] != before.uid
            || self.request["metadata"]["resourceVersion"] != before.version
        {
            return Err(Refused);
        }
        let mut expected = before;
        expected
            .data
            .extend(decoded_data(self.request.get("data").ok_or(Refused)?)?);
        Ok(expected)
    }
}
/// Only the API server's own 409 Conflict for this Secret is a move.
fn moved(reply: &NativeReply) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(&reply.body) else {
        return false;
    };
    reply.target == Target::Secret
        && reply.status == Some(409)
        && reply.error.is_none()
        && value["apiVersion"] == "v1"
        && value["kind"] == "Status"
        && value["status"] == "Failure"
        && value["reason"] == "Conflict"
        && value["code"] == 409
        && value["details"]["name"] == SECRET
        && value["details"]["kind"] == "secrets"
}
/// The reply is the intended Secret: the same uid, a new version and exactly
/// the intended data.
fn exact_effect(reply: &NativeReply, expected: &SecretData) -> Result<(), Refused> {
    let observed = secret(reply)?;
    if observed.uid != expected.uid
        || observed.version == expected.version
        || observed.data != expected.data
    {
        return Err(Refused);
    }
    Ok(())
}
/// What a fresh read of the whole Secret says of an unknown swap. None: it
/// still stands at the version the swap is conditional on, so the swap may
/// yet land.
fn settled(reply: &NativeReply, expected: &SecretData) -> Result<Option<Verdict>, Refused> {
    let observed = secret(reply)?;
    if observed.uid != expected.uid {
        return Err(Refused);
    }
    Ok(if observed.version == expected.version {
        None
    } else if observed.data == expected.data {
        Some(Verdict::ObservedIntentState)
    } else {
        Some(Verdict::Overtaken)
    })
}
fn optional(root: &File, name: &str, owner: u32) -> Result<Option<Vec<u8>>, Refused> {
    match open(root, name, OFlags::RDONLY) {
        Ok(_) => read(root, name, owner, LIMIT).map(Some),
        Err(error) if error == rustix::io::Errno::NOENT => Ok(None),
        Err(_) => Err(Refused),
    }
}
fn canonical(id: &str) -> Result<uuid::Uuid, Refused> {
    let parsed = uuid::Uuid::parse_str(id).map_err(|_| Refused)?;
    if parsed.is_nil() || parsed.to_string() != id {
        return Err(Refused);
    }
    Ok(parsed)
}

/// What the journal holds for one attempt, by its file names.
#[derive(Default)]
struct Kept {
    read: bool,
    intent: bool,
    reply: bool,
    completion: bool,
    observations: Vec<uuid::Uuid>,
    /// The attempt's record without its keys. Any of the others beside it is
    /// a removal that stopped part way.
    retired: bool,
}
/// Every attempt the journal holds. A name under either of the journal's
/// prefixes that is not exactly its shape is damage and refuses; it is never
/// skipped as someone else's file.
fn invocations(root: &File) -> Result<BTreeMap<uuid::Uuid, Kept>, Refused> {
    let mut directory = rustix::fs::Dir::read_from(root).map_err(|_| Refused)?;
    let mut attempts = BTreeMap::<uuid::Uuid, Kept>::new();
    let mut entries = 0_usize;
    while let Some(entry) = directory.read() {
        entries += 1;
        if entries > MAX_DIRECTORY_ENTRIES {
            return Err(Refused);
        }
        let entry = entry.map_err(|_| Refused)?;
        let name = entry.file_name().to_bytes();
        if !name.starts_with(b"tls-native-read-") && !name.starts_with(b"tls-mutation-") {
            continue;
        }
        let name = std::str::from_utf8(name).map_err(|_| Refused)?;
        let (id, kind) = if let Some(rest) = name.strip_prefix("tls-native-read-") {
            (rest.strip_suffix(".json").ok_or(Refused)?, "-read")
        } else {
            let rest = name.strip_prefix("tls-mutation-").ok_or(Refused)?;
            (
                rest.get(..36).ok_or(Refused)?,
                rest.get(36..).ok_or(Refused)?,
            )
        };
        let kept = attempts.entry(canonical(id)?).or_default();
        match kind {
            "-read" => kept.read = true,
            "-intent.json" => kept.intent = true,
            "-reply.json" => kept.reply = true,
            "-completion.json" => kept.completion = true,
            "-retired.json" => kept.retired = true,
            other => {
                let observation = other
                    .strip_prefix("-observation-")
                    .and_then(|s| s.strip_suffix(".json"))
                    .ok_or(Refused)?;
                kept.observations.push(canonical(observation)?);
            }
        }
        if attempts.len() > MAX_MUTATIONS {
            return Err(Refused);
        }
    }
    Ok(attempts)
}
/// A settled swap, judged again from its kept files alone.
fn completed_reference(
    root: &File,
    owner: u32,
    original: &Original,
    invocation: uuid::Uuid,
) -> Result<MutationReference, Refused> {
    let intent_bytes = read(root, &intent_name(invocation), owner, LIMIT)?;
    let intent: Intent = parse(&intent_bytes)?;
    if intent.invocation != invocation {
        return Err(Refused);
    }
    let before_bytes = read(root, &read_name(invocation), owner, LIMIT)?;
    if intent.before_sha256 != hash(&before_bytes) {
        return Err(Refused);
    }
    let expected = intent.expected(original, &parse(&before_bytes)?)?;
    let completion_bytes = read(root, &completion_name(invocation), owner, LIMIT)?;
    let completion: Completion = parse(&completion_bytes)?;
    let reply_bytes = optional(root, &reply_name(invocation), owner)?;
    let intent_sha256 = hash(&intent_bytes);
    if completion.schema != SCHEMA
        || completion.invocation != invocation
        || completion.intent_sha256 != intent_sha256
        || completion.reply_sha256 != reply_bytes.as_deref().map(hash)
    {
        return Err(Refused);
    }
    match completion.verdict {
        Verdict::Written | Verdict::Moved => {
            if completion.observation.is_some() || completion.observation_sha256.is_some() {
                return Err(Refused);
            }
            let reply: NativeReply = parse(reply_bytes.as_deref().ok_or(Refused)?)?;
            if completion.verdict == Verdict::Written {
                exact_effect(&reply, &expected)?;
            } else if !moved(&reply) {
                return Err(Refused);
            }
        }
        Verdict::ObservedIntentState | Verdict::Overtaken => {
            let observation = completion
                .observation
                .filter(|id| !id.is_nil())
                .ok_or(Refused)?;
            let bytes = read(
                root,
                &observation_name(invocation, observation),
                owner,
                LIMIT,
            )?;
            if completion.observation_sha256.as_ref() != Some(&hash(&bytes)) {
                return Err(Refused);
            }
            if settled(&parse(&bytes)?, &expected)?.as_ref() != Some(&completion.verdict) {
                return Err(Refused);
            }
        }
    }
    Ok(MutationReference {
        invocation,
        intent_sha256,
        completion_sha256: hash(&completion_bytes),
    })
}

/// Run `work` as its own task, so a caller that stops waiting does not stop
/// it between two records, or let go of the operation lock while a record is
/// still being written. The requests and reads carry private slot values; no
/// subscriber sees them.
async fn owned<T: Send + 'static>(
    work: impl Future<Output = Result<T, Refused>> + Send + 'static,
) -> Result<T, Refused> {
    use tracing::instrument::WithSubscriber;
    tokio::spawn(work.with_subscriber(tracing::subscriber::NoSubscriber::default()))
        .await
        .map_err(|_| Refused)?
}

impl FileBoundStore {
    /// Every swap in the journal, each settled. An unknown swap is settled by
    /// a fresh read, or refuses. To settle one this can WRITE to the Secret:
    /// the fence, which changes no slot but moves the Secret to a new version.
    /// It also removes the journal's expired keys.
    pub(super) async fn settled_mutations(&self) -> Result<Vec<MutationReference>, Refused> {
        let store = self.clone();
        owned(async move {
            let native = store.tls_native.clone().ok_or(Refused)?;
            let original = store.original().await?;
            let _operation = store.operation().await?;
            let attempts = store.filesystem(retired::listed).await?;
            store.settle_all(native.as_ref(), &original, attempts).await
        })
        .await
    }
    /// Swap the TLS Secret's data at exactly `observed`, journaled. Moved
    /// means the Secret was no longer `observed`; an error after the intent
    /// was kept leaves that swap UNKNOWN until a fresh read settles it. A
    /// caller that stops waiting stops nothing: the swap goes on to its end.
    pub(super) async fn mutate_tls(
        &self,
        entries: &[(&str, &str)],
        observed: &SecretData,
    ) -> Result<WriteAt, Refused> {
        let (store, observed) = (self.clone(), observed.clone());
        let entries = entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<Vec<_>>();
        owned(async move { store.journaled_swap(&entries, &observed).await }).await
    }
    /// One journal writer at a time: the operation lock is held from the
    /// listing to the last record, so a swap is never sent beside another
    /// one's unsettled intent.
    async fn operation(&self) -> Result<custody::Held, Refused> {
        self.filesystem(custody::operation_lock).await
    }
    /// Keep a new record whole, and read it back. A write that stops part way
    /// leaves its part under a `tls-journal-<uuid>.staging` name, which the
    /// journal does not read, and never under the record's own name. A part
    /// can hold a private key, as the record would have, so it is removed
    /// here, and one a killed process left is removed at the next listing.
    async fn keep(&self, name: String, bytes: Vec<u8>) -> Result<(), Refused> {
        // Its reader's own bound, before anything is written.
        if bytes.len() as u64 > LIMIT {
            return Err(Refused);
        }
        self.filesystem(move |root, owner| {
            let staging = format!("tls-journal-{}.staging", uuid::Uuid::new_v4());
            launch_group::inputs::publish_new(root, &staging, &name, &bytes, owner).map_err(
                |_| {
                    let _ = retired::remove(root, &staging);
                    Refused
                },
            )?;
            if read(root, &name, owner, LIMIT)? != bytes {
                return Err(Refused);
            }
            Ok(())
        })
        .await
    }
    async fn settle_all(
        &self,
        native: &dyn TlsNative,
        original: &Original,
        attempts: BTreeMap<uuid::Uuid, Kept>,
    ) -> Result<Vec<MutationReference>, Refused> {
        let mut references = Vec::new();
        for (invocation, kept) in attempts {
            if kept.retired {
                references.extend(
                    self.filesystem(move |root, owner| {
                        retired::finish(root, owner, invocation, &kept)
                    })
                    .await?,
                );
                continue;
            }
            if !kept.intent {
                // Only the read the attempt was judged against: the intent
                // comes before the swap, so nothing was sent. Anything more
                // without an intent is damage.
                if !kept.read || kept.reply || kept.completion || !kept.observations.is_empty() {
                    return Err(Refused);
                }
                self.filesystem(move |root, owner| {
                    let bytes = read(root, &read_name(invocation), owner, LIMIT)?;
                    retired::unsent(root, owner, invocation, &bytes)
                })
                .await?;
                continue;
            }
            if !kept.completion {
                // Its keys were written a moment ago, so none is retired yet.
                self.settle(native, original, invocation).await?;
            }
            let original = original.clone();
            references.push(
                self.filesystem(move |root, owner| {
                    let reference = completed_reference(root, owner, &original, invocation)?;
                    if kept.completion {
                        retired::settled(root, owner, &reference, &kept)?;
                    }
                    Ok(reference)
                })
                .await?,
            );
        }
        Ok(references)
    }
    /// Settle an unknown swap by reading the Secret again ([`settled`]). When
    /// the Secret still stands where the swap would find it, it is moved off
    /// that version first and read once more: at most one of the two writes
    /// can land, and the read says which. What the fence itself answered is
    /// not evidence. A Secret still not moved leaves the swap unknown.
    async fn settle(
        &self,
        native: &dyn TlsNative,
        original: &Original,
        invocation: uuid::Uuid,
    ) -> Result<(), Refused> {
        let (intent_bytes, before_bytes, reply_bytes) = self
            .filesystem(move |root, owner| {
                Ok((
                    read(root, &intent_name(invocation), owner, LIMIT)?,
                    read(root, &read_name(invocation), owner, LIMIT)?,
                    optional(root, &reply_name(invocation), owner)?,
                ))
            })
            .await?;
        let intent: Intent = parse(&intent_bytes)?;
        if intent.invocation != invocation || intent.before_sha256 != hash(&before_bytes) {
            return Err(Refused);
        }
        let custody_sha256 = intent.custody_sha256.clone();
        self.filesystem(move |root, owner| custody::resolve(root, owner, &custody_sha256))
            .await?;
        let expected = intent.expected(original, &parse(&before_bytes)?)?;
        let mut found = None;
        for look in 0..2 {
            let observation = uuid::Uuid::new_v4();
            if look > 0 {
                // Judged by the read below, whatever this answers.
                let _ = native.fence(&expected, observation).await;
            }
            let observed = native.read(Target::Secret).await?;
            // Only the read that settles the swap is kept. Any other, a part
            // of the Secret or one still where the swap would find it, says
            // nothing of it, so no number of them stops a later one.
            if let Some(verdict) = settled(&observed, &expected)? {
                let bytes = encode(&observed)?;
                let sha256 = hash(&bytes);
                self.keep(observation_name(invocation, observation), bytes)
                    .await?;
                found = Some((observation, sha256, verdict));
                break;
            }
        }
        let (observation, observation_sha256, verdict) = found.ok_or(Refused)?;
        let completion = Completion {
            schema: SCHEMA,
            invocation,
            intent_sha256: hash(&intent_bytes),
            reply_sha256: reply_bytes.as_deref().map(hash),
            observation: Some(observation),
            observation_sha256: Some(observation_sha256),
            verdict,
        };
        self.keep(completion_name(invocation), encode(&completion)?)
            .await
    }
    async fn journaled_swap(
        &self,
        entries: &[(String, String)],
        observed: &SecretData,
    ) -> Result<WriteAt, Refused> {
        let native = self.tls_native.clone().ok_or(Refused)?;
        // Judged before anything is kept: an intent the adapter then refused
        // unsent would stand unknown for good.
        swap_preconditions(observed, entries)?;
        let original = self.validated_original().await?;
        if original.uid()? != observed.uid {
            return Err(Refused);
        }
        let _operation = self.operation().await?;
        let attempts = self.filesystem(retired::listed).await?;
        if attempts.len() >= MAX_MUTATIONS {
            return Err(Refused);
        }
        self.settle_all(native.as_ref(), &original, attempts)
            .await?;
        let (custody_sha256, _) = self.selected_custody().await?;
        let invocation = uuid::Uuid::new_v4();
        // The read is kept before it is interpreted, whatever it says.
        let before = native.read(Target::Secret).await?;
        let before_bytes = encode(&before)?;
        let before_sha256 = hash(&before_bytes);
        self.keep(read_name(invocation), before_bytes).await?;
        let current = secret(&before)?;
        if current.uid != observed.uid {
            return Err(Refused);
        }
        if current.version != observed.version {
            return Ok(WriteAt::Moved);
        }
        before.matches_secret(observed)?;
        let named = entries
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        let intent = Intent {
            schema: SCHEMA,
            invocation,
            installation: original.installation,
            original_sha256: original.sha256()?,
            custody_sha256,
            before_sha256,
            request: crate::handlers::credential_issuer::secret_merge_patch(
                &named,
                Some(&observed.version),
                Some(&observed.uid),
            ),
        };
        let expected = intent.expected(&original, &before)?;
        if expected.data == observed.data {
            return Err(Refused);
        }
        let intent_bytes = encode(&intent)?;
        let intent_sha256 = hash(&intent_bytes);
        self.keep(intent_name(invocation), intent_bytes).await?;
        // From here the swap may have been sent: every early return leaves
        // the intent standing, unknown, for a fresh read to settle.
        let reply = native.compare_exchange(observed, entries).await?;
        let reply_bytes = encode(&reply)?;
        let reply_sha256 = hash(&reply_bytes);
        self.keep(reply_name(invocation), reply_bytes).await?;
        let (result, verdict) = if moved(&reply) {
            (WriteAt::Moved, Verdict::Moved)
        } else {
            exact_effect(&reply, &expected)?;
            (WriteAt::Written, Verdict::Written)
        };
        let completion = Completion {
            schema: SCHEMA,
            invocation,
            intent_sha256,
            reply_sha256: Some(reply_sha256),
            observation: None,
            observation_sha256: None,
            verdict,
        };
        self.keep(completion_name(invocation), encode(&completion)?)
            .await?;
        Ok(result)
    }
}

#[cfg(test)]
#[path = "mutation/tests.rs"]
mod tests;
