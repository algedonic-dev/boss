//! Private publication of one exact collected generation (68e53553, port
//! slice S3a). It retains what was published and answers with a receipt; it
//! never selects the generation, releases the lease or makes a stream Ready.
//! The controller's acknowledgement is a separate effect, not ported yet.
//! Nothing here calls a provider or spends a token.
use super::*;

/// The exact collection one publication conserves. Metadata only: it names the
/// private bytes by digest and length and carries none of them.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PublicationRequest {
    schema: u32,
    lease: Lease,
    next: super::super::Installed,
    sha256: String,
    bytes: u64,
}
impl PublicationRequest {
    pub(crate) fn generation(&self) -> &str {
        &self.next.generation
    }
}

/// Reports an effect already retained. Holding a copy grants no availability,
/// and a copy read back from a caller is only that caller's claim.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    schema: u32,
    run: String,
    nonce: uuid::Uuid,
    previous_generation: String,
    generation: String,
    intent_sha256: String,
    effect_sha256: String,
}
impl Receipt {
    pub(crate) fn generation(&self) -> &str {
        &self.generation
    }
    /// Whether this could be the receipt `publish` gives for this run and
    /// nonce. It reads nothing retained, so true proves no publication.
    pub(crate) fn well_formed(&self, run: uuid::Uuid, nonce: uuid::Uuid) -> bool {
        self.schema == 1
            && self.run == run.to_string()
            && self.nonce == nonce
            && self.generation == nonce.to_string()
            && !self.previous_generation.trim().is_empty()
            && self.previous_generation != self.generation
            && [&self.intent_sha256, &self.effect_sha256]
                .into_iter()
                .all(|digest| boss_jobs::execution_inputs::is_digest(digest))
    }
}

#[derive(serde::Serialize)]
struct Effect<'a> {
    schema: u32,
    intent_sha256: &'a str,
    installed: &'a super::super::Installed,
    private_file: &'a str,
    bytes: u64,
    sha256: &'a str,
}

/// Every record of one publication, derived from the held state and the
/// retained collection alone, so a retry compares against the same bytes the
/// first attempt wrote and never against a record it trusts.
struct Publication {
    held: State,
    request: PublicationRequest,
    receipt: Receipt,
    bytes: Vec<u8>,
    intent: Vec<u8>,
    effect: Vec<u8>,
    receipt_bytes: Vec<u8>,
}
impl Publication {
    fn intent_name(&self) -> String {
        format!("publication-{}.json", self.request.lease.nonce)
    }
    fn effect_name(&self) -> String {
        format!("publication-{}-effect.json", self.request.lease.nonce)
    }
    fn receipt_name(&self) -> String {
        format!("publication-{}-receipt.json", self.request.lease.nonce)
    }
    fn private_name(&self) -> String {
        private_name(self.request.lease.nonce)
    }
}
pub(super) fn private_name(nonce: uuid::Uuid) -> String {
    format!("generation-{nonce}.auth")
}
pub(super) fn encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, CacheError> {
    let bytes = serde_json::to_vec(value).map_err(|_| CacheError::Unavailable)?;
    // The bound its own reader enforces, judged before anything is written.
    if bytes.len() > STATE_LIMIT {
        return Err(CacheError::InvalidBinding);
    }
    Ok(bytes)
}
pub(super) fn optional(
    root: &File,
    name: &str,
    owner: u32,
    limit: usize,
) -> Result<Option<Vec<u8>>, CacheError> {
    match rustix::fs::statat(root, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
        Err(rustix::io::Errno::NOENT) => Ok(None),
        // An unreadable name is unknown, never absent.
        Err(_) => Err(CacheError::Unavailable),
        Ok(_) => read_private(root, name, owner, limit).map(Some),
    }
}

impl<V: PrivateVerifier + 'static> FileStore<V> {
    fn publication(&self, lease: &Lease) -> Result<Publication, CacheError> {
        let held = self.state()?;
        let State::Collected(owner, next) = &held else {
            return Err(CacheError::Conflict);
        };
        let expected = super::super::Installed {
            generation: lease.nonce.to_string(),
            ..lease.installed.clone()
        };
        if owner != lease
            || *next != expected
            || next.generation == lease.installed.generation
            || lease.binding.is_none()
        {
            return Err(CacheError::InvalidBinding);
        }
        let bytes = self.original_collection(lease)?;
        let request = PublicationRequest {
            schema: 1,
            lease: lease.clone(),
            next: next.clone(),
            sha256: crate::launch_controller::hash(&bytes),
            bytes: bytes.len() as u64,
        };
        let intent = encode(&request)?;
        let intent_sha256 = crate::launch_controller::hash(&intent);
        let effect = encode(&Effect {
            schema: 1,
            intent_sha256: &intent_sha256,
            installed: &request.next,
            private_file: &private_name(lease.nonce),
            bytes: request.bytes,
            sha256: &request.sha256,
        })?;
        let receipt = Receipt {
            schema: 1,
            run: lease.run.clone(),
            nonce: lease.nonce,
            previous_generation: lease.installed.generation.clone(),
            generation: request.next.generation.clone(),
            intent_sha256,
            effect_sha256: crate::launch_controller::hash(&effect),
        };
        let receipt_bytes = encode(&receipt)?;
        Ok(Publication {
            held,
            request,
            receipt,
            bytes,
            intent,
            effect,
            receipt_bytes,
        })
    }

    /// Only the verifier that qualified this collection lets it be staged, and
    /// only as the exact retained bytes.
    fn stage(&mut self, publication: &Publication) -> Result<(), CacheError> {
        let principal = &publication.request.next.principal;
        if self.verifier.verify(&publication.bytes, principal)? != publication.bytes {
            return Err(CacheError::InvalidBinding);
        }
        self.retain_private(&publication.intent_name(), &publication.intent)?;
        self.retain_private(&publication.private_name(), &publication.bytes)?;
        self.check_staged(publication)
    }
    fn check_staged(&self, publication: &Publication) -> Result<(), CacheError> {
        if read_private(
            &self.root,
            &publication.intent_name(),
            self.owner,
            STATE_LIMIT,
        )? != publication.intent
            || read_private(
                &self.root,
                &publication.private_name(),
                self.owner,
                CACHE_LIMIT,
            )? != publication.bytes
            || self.state()? != publication.held
        {
            return Err(CacheError::Conflict);
        }
        Ok(())
    }

    /// Stage only the conserved collection, exact readbacks included. Losing
    /// this reply releases nothing: the state stays Collected under the lease.
    pub(crate) fn stage_publication(
        &mut self,
        lease: &Lease,
    ) -> Result<PublicationRequest, CacheError> {
        let publication = self.publication(lease)?;
        self.stage(&publication)?;
        Ok(publication.request)
    }

    /// Retain the publication, then its receipt last. A retry after a lost
    /// reply answers from the retained receipt, without asking the verifier
    /// again: the receipt reports a past effect, and the token it describes
    /// may have expired since. Evidence missing beneath a receipt is a
    /// refusal, never a reason to write that evidence again.
    pub(crate) fn publish(&mut self, lease: &Lease) -> Result<Receipt, CacheError> {
        let publication = self.publication(lease)?;
        match optional(
            &self.root,
            &publication.receipt_name(),
            self.owner,
            STATE_LIMIT,
        )? {
            Some(original) if original != publication.receipt_bytes => {
                return Err(CacheError::Conflict);
            }
            Some(_) => (),
            None => {
                self.stage(&publication)?;
                self.retain_private(&publication.effect_name(), &publication.effect)?;
                if read_private(
                    &self.root,
                    &publication.effect_name(),
                    self.owner,
                    STATE_LIMIT,
                )? != publication.effect
                {
                    return Err(CacheError::Unavailable);
                }
                self.retain_private(&publication.receipt_name(), &publication.receipt_bytes)?;
            }
        }
        if read_private(
            &self.root,
            &publication.effect_name(),
            self.owner,
            STATE_LIMIT,
        )? != publication.effect
            || read_private(
                &self.root,
                &publication.receipt_name(),
                self.owner,
                STATE_LIMIT,
            )? != publication.receipt_bytes
        {
            return Err(CacheError::Conflict);
        }
        self.check_staged(&publication)?;
        Ok(publication.receipt)
    }
}
