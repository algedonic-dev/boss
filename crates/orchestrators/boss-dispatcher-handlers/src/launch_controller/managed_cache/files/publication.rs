//! Private publication of one exact collected generation (68e53553, port
//! slice S3a). It retains what was published and answers with a receipt; it
//! never selects the generation, releases the lease or makes a stream Ready.
//! The controller's acknowledgement is a separate effect
//! (files/selection/acknowledge.rs).
//! Nothing here calls a provider or spends a token.
//!
//! A publisher outside this store goes through `publish_collected`, which
//! says why it published nothing (`Withheld`). Four files are written in one
//! order, the receipt last, and `standing` reads back how far that got.
use super::*;

/// How far one lease's publication got, read back from the disk alone, so a
/// broker that stopped anywhere in it can be told where. The parts are, in
/// the order they are written: the intent, the login, the effect, the
/// receipt. Only `Whole` is a publication. An acknowledgement is read back
/// the same way, with parts and a receipt of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Standing<R = Receipt> {
    /// None of its files is there.
    Nothing,
    /// Whole as far as this part, and no later one is there. The verifier
    /// that qualified the login can still finish it.
    Part(&'static str),
    /// Every part, and this is its receipt.
    Whole(R),
    /// This part is not the publication's, a write cut short included, or it
    /// is missing beneath a later one. Nothing here finishes or replaces it.
    Broken(&'static str),
}

/// Why a store publishes nothing. Fixed words only, never a value that was
/// read. All but `Stopped` were answered before a write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Withheld {
    /// Something here could not be read, or the store's lock is lost. It
    /// says nothing about the login.
    Unread,
    /// The login is ready or still leased: nothing was collected.
    NotCollected,
    /// The login is locked. Only a new sign-in by David ends that
    /// (2026-12-25), and nothing here does.
    Quarantined,
    /// Collected, under a lease that is not the one this group ran under.
    OtherLease,
    /// This was read, and it is not what the rest says it must be.
    Disagrees(&'static str),
    /// Nobody vouches for the collected login now: the proof expired, or a
    /// broker that restarted holds none until it recovers one
    /// (selection/recovery.rs).
    Unverified,
    /// The caller's time ran out while the login was judged, before anything
    /// was written.
    Expired,
    /// The writes began and did not end well. How far they got, or None when
    /// that could not be read back.
    Stopped(Option<Box<Standing>>),
}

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
pub(super) struct Publication {
    /// The state its lease was collected in, which publishing leaves alone.
    pub(super) held: State,
    request: PublicationRequest,
    receipt: Receipt,
    /// The collected login.
    pub(super) bytes: Vec<u8>,
    intent: Vec<u8>,
    effect: Vec<u8>,
    pub(super) receipt_bytes: Vec<u8>,
}
impl Publication {
    pub(super) fn lease(&self) -> &Lease {
        &self.request.lease
    }
    pub(super) fn receipt(&self) -> &Receipt {
        &self.receipt
    }
    /// What the published login is installed as once it is acknowledged.
    pub(super) fn next(&self) -> &super::super::Installed {
        &self.request.next
    }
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
    /// Every part in the order it is written, and the bytes it must hold.
    fn parts(&self) -> [(&'static str, String, &[u8], usize); 4] {
        [
            ("intent", self.intent_name(), &self.intent, STATE_LIMIT),
            ("login", self.private_name(), &self.bytes, CACHE_LIMIT),
            ("effect", self.effect_name(), &self.effect, STATE_LIMIT),
            (
                "receipt",
                self.receipt_name(),
                &self.receipt_bytes,
                STATE_LIMIT,
            ),
        ]
    }
}
/// The login a lease's collection becomes: the same account, under a
/// generation that is the lease's own nonce.
fn renewed(lease: &Lease) -> super::super::Installed {
    super::super::Installed {
        generation: lease.nonce.to_string(),
        ..lease.installed.clone()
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
        match self.state()? {
            State::Collected(owner, next) if owner == *lease && next == renewed(lease) => {
                self.collection_of(lease)
            }
            State::Collected(..) => Err(CacheError::InvalidBinding),
            _ => Err(CacheError::Conflict),
        }
    }
    /// The same from the retained collection alone, whatever has become of
    /// the state since: an acknowledged publication is still a publication.
    pub(super) fn collection_of(&self, lease: &Lease) -> Result<Publication, CacheError> {
        let next = renewed(lease);
        if next.generation == lease.installed.generation || lease.binding.is_none() {
            return Err(CacheError::InvalidBinding);
        }
        let held = State::Collected(lease.clone(), next.clone());
        let bytes = self.original_collection(lease)?;
        let request = PublicationRequest {
            schema: 1,
            lease: lease.clone(),
            next,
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
    /// only as the exact retained bytes. A verifier may take its time, so
    /// `in_time` is asked after it has answered and before the first write.
    fn stage(
        &mut self,
        publication: &Publication,
        in_time: impl FnOnce() -> bool,
    ) -> Result<(), CacheError> {
        let principal = &publication.request.next.principal;
        if self.verifier.verify(&publication.bytes, principal)? != publication.bytes {
            return Err(CacheError::InvalidBinding);
        }
        if !in_time() {
            return Err(CacheError::Unavailable);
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
    #[cfg(test)]
    pub(crate) fn stage_publication(
        &mut self,
        lease: &Lease,
    ) -> Result<PublicationRequest, CacheError> {
        let publication = self.publication(lease)?;
        self.stage(&publication, || true)?;
        Ok(publication.request)
    }

    /// Retain the publication, then its receipt last. A retry after a lost
    /// reply answers from the retained receipt, without asking the verifier
    /// again: the receipt reports a past effect, and the token it describes
    /// may have expired since. Evidence missing beneath a receipt is a
    /// refusal, never a reason to write that evidence again.
    fn publish_in_time(
        &mut self,
        lease: &Lease,
        in_time: impl FnOnce() -> bool,
    ) -> Result<Receipt, CacheError> {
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
                self.stage(&publication, in_time)?;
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
    /// The same for a test that has no caller to outlive.
    #[cfg(test)]
    pub(in crate::launch_controller::managed_cache) fn publish(
        &mut self,
        lease: &Lease,
    ) -> Result<Receipt, CacheError> {
        self.publish_in_time(lease, || true)
    }

    /// The lease whose login this store holds collected. The state itself is
    /// judged here: a lease says whose login it is, never whether that login
    /// is locked (review ba0d76b7 A3).
    pub(crate) fn collected(&self) -> Result<Lease, Withheld> {
        match self.state().map_err(|_| Withheld::Unread)? {
            State::Collected(lease, _) => Ok(lease),
            State::Quarantined(_) => Err(Withheld::Quarantined),
            State::Ready(_) | State::Leased(_) => Err(Withheld::NotCollected),
        }
    }

    /// The lease the login collected under `nonce` was taken on, read from
    /// the collection's own witness: the state moves on once that login is
    /// acknowledged, and the witness does not. Whose lease it is, the caller
    /// judges, as it does of [`Self::collected`].
    pub(crate) fn collected_under(&self, nonce: uuid::Uuid) -> Result<Lease, Withheld> {
        let name = format!("collected-{nonce}.json");
        let witness = self
            .check_lock()
            .and_then(|()| optional(&self.root, &name, self.owner, STATE_LIMIT))
            .map_err(|_| Withheld::Unread)?
            .ok_or(Withheld::NotCollected)?;
        let witness: CollectionWitness =
            serde_json::from_slice(&witness).map_err(|_| Withheld::Unread)?;
        if witness.lease.nonce != nonce {
            return Err(Withheld::Disagrees("collection"));
        }
        Ok(witness.lease)
    }

    /// Where the publication of `lease` stands. It writes nothing and asks
    /// no verifier, so a broker that restarted can ask it too.
    pub(crate) fn standing(&self, lease: &Lease) -> Result<Standing, Withheld> {
        self.reached(&self.collection(lease)?)
    }
    fn collection(&self, lease: &Lease) -> Result<Publication, Withheld> {
        self.publication(lease).map_err(not_a_collection)
    }
    pub(super) fn reached(&self, publication: &Publication) -> Result<Standing, Withheld> {
        let (mut last, mut absent) = (None, None);
        for (part, name, expected, limit) in publication.parts() {
            let found =
                optional(&self.root, &name, self.owner, limit).map_err(|_| Withheld::Unread)?;
            match (found, absent) {
                (None, _) => absent = absent.or(Some(part)),
                (Some(found), _) if found != expected => return Ok(Standing::Broken(part)),
                (Some(_), Some(lost)) => return Ok(Standing::Broken(lost)),
                (Some(_), None) => last = Some(part),
            }
        }
        Ok(match (absent, last) {
            (None, _) => Standing::Whole(publication.receipt.clone()),
            (Some(_), Some(part)) => Standing::Part(part),
            (Some(_), None) => Standing::Nothing,
        })
    }

    /// Publish the login collected under `lease`, once: asked again, it
    /// finishes what a stop left or answers the receipt already kept. Whose
    /// lease it is, and whether anybody may ask, the caller has judged
    /// (launch_group/inputs/publish.rs). The state stays Collected, and no
    /// login is made ready or unlocked.
    ///
    /// `in_time` says whether the caller may still have something written. It
    /// is asked once, after the last word of the verifier and before the
    /// first write, and never for a receipt already kept.
    pub(crate) fn publish_collected(
        &mut self,
        lease: &Lease,
        in_time: impl FnOnce() -> bool,
    ) -> Result<Receipt, Withheld> {
        let publication = self.collection(lease)?;
        match self.reached(&publication)? {
            Standing::Broken(part) => return Err(Withheld::Disagrees(part)),
            // The receipt reports a past effect, and needs no proof now.
            Standing::Whole(_) => {}
            Standing::Nothing | Standing::Part(_) => {
                let principal = &publication.request.next.principal;
                let vouched = self.verifier.verify(&publication.bytes, principal);
                if vouched.as_ref() != Ok(&publication.bytes) {
                    return Err(Withheld::Unverified);
                }
            }
        }
        let mut expired = false;
        let published = self.publish_in_time(lease, || {
            expired = !in_time();
            !expired
        });
        published.map_err(|_| match expired {
            true => Withheld::Expired,
            false => Withheld::Stopped(self.standing(lease).ok().map(Box::new)),
        })
    }
}
pub(super) fn not_a_collection(error: CacheError) -> Withheld {
    match error {
        CacheError::Unavailable => Withheld::Unread,
        _ => Withheld::Disagrees("collection"),
    }
}
