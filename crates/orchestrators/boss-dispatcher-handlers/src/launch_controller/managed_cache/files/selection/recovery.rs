//! What a broker that restarted may still do for a login that was renewed and
//! collected (68e53553 S4; ported from the saved ref
//! feat/verify-managed-issuer-publication at 4409719770, files/recovery.rs).
//! The proof of the renewal died with the broker that asked for it, and
//! without one the login is neither published nor acknowledged. This makes
//! the same proof again from the originals the renewal kept, and the ordinary
//! steps then finish what was cut off.
//!
//! It reads the store whole (`interrupted`), asks the provider its two reads
//! and keeps both answers (`confirm`), and gives the proof to the store only
//! if a second reading finds what the first one did (`vouched_by`).
//!
//! IT CHANGES NOTHING THAT WAS THERE. The only files it writes are the
//! provider's answers, each under its own digest, so the same answer is kept
//! once however often it is asked for. It publishes and acknowledges nothing,
//! never locks a login or unlocks one, and finishes no record that is cut or
//! changed: it says which one that is. Nothing in production calls it yet.
use super::super::publication::{Receipt, not_a_collection};
use super::*;
use acknowledge::intent_name;
use verification::{
    Expected, PrivateResponse, Reads,
    recovery::{Judged, Originals, accessed, proof},
};

/// How far the renewed login had got, in the store's own records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reached {
    /// Collected, and no part of its publication is there.
    Collected,
    /// Its publication stopped after this part.
    Publishing(&'static str),
    /// Published, and its acknowledgement was never begun.
    Published,
    /// Its acknowledgement stopped after this part.
    Acknowledging(&'static str),
    /// In use already, or it has been.
    Acknowledged,
}

/// Why there is no proof. Fixed words only, never a value that was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// The login store's own answer, as it gives it to a publisher.
    Login(Withheld),
    /// This part of the publication is not the one it must be, or is missing
    /// beneath a later one. Nothing here finishes or replaces it.
    Publication(&'static str),
    /// The same of the acknowledgement.
    Acknowledgement(&'static str),
    /// There is nothing to recover: the acknowledgement is whole, and its
    /// receipt is answered without a proof.
    Acknowledged,
    /// This original of the renewal is missing or unreadable, or is not what
    /// the others say it must be.
    Original(&'static str),
    /// The renewed login's signed identity has run out. No reading makes it
    /// current again.
    Expired,
    /// The provider did not confirm the login in this read: no answer, not a
    /// whole one, or one that disagrees.
    Provider(&'static str),
    /// The provider's answer to this read could not be kept, so it was not
    /// read.
    Unkept(&'static str),
    /// The store holds something else than it did before the provider was
    /// asked.
    Changed,
}
/// A refusal, and how far the login had got where that is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unrecovered {
    pub(crate) why: Why,
    pub(crate) reached: Option<Reached>,
}
impl From<Why> for Unrecovered {
    fn from(why: Why) -> Self {
        Self { why, reached: None }
    }
}
impl From<Withheld> for Unrecovered {
    fn from(why: Withheld) -> Self {
        Why::Login(why).into()
    }
}

/// One whole reading of a store whose renewed login is not in use yet, every
/// original in it judged. No Debug: it holds the login.
pub(crate) struct Interrupted {
    expected: Expected,
    lease: Lease,
    reached: Reached,
    published: Option<Receipt>,
    /// The enrollment and the acknowledgement's intent, as they are on disk.
    records: [Option<Vec<u8>>; 2],
    originals: Originals,
    judged: Judged,
}
impl Interrupted {
    pub(crate) fn reached(&self) -> Reached {
        self.reached
    }
    /// The receipt of the publication, when that is whole. An acknowledgement
    /// must be shown it, and a broker that restarted may have lost its copy.
    pub(crate) fn published(&self) -> Option<&Receipt> {
        self.published.as_ref()
    }
    /// The same store at the same point. Its state, its selection, the lease
    /// and the login are not compared again: beside what is, each reading has
    /// held them to the one value they can have.
    fn is(&self, other: &Self) -> bool {
        self.reached == other.reached
            && self.records == other.records
            && self.originals == other.originals
    }
    fn refused(&self, why: Why) -> Unrecovered {
        Unrecovered {
            why,
            reached: Some(self.reached),
        }
    }

    /// Ask the provider what it says of this login now. Each answer is kept
    /// whole before any of it is read. The store is given back with the
    /// answer, and is closed by a refusal.
    pub(crate) async fn confirm<P: Reads>(
        self,
        store: FileStore<AwaitingVerification>,
        provider: &P,
    ) -> Result<(FileStore<AwaitingVerification>, Confirmed), Unrecovered> {
        let now = || boss_clock_client::wall_now().timestamp();
        let no = |phase| self.refused(Why::Provider(phase));
        let keys = provider.keys().await.map_err(|_| no("keys"))?;
        let store = self.keep(store, "keys", &keys).await?;
        let expires = self
            .judged
            .signed_by(&keys, now())
            .map_err(|why| self.refused(why))?;
        let access = provider.userinfo(self.judged.access()).await;
        let access = access.map_err(|_| no("access"))?;
        let store = self.keep(store, "access", &access).await?;
        accessed(&access, &self.expected).map_err(|why| self.refused(why))?;
        let proof = proof(&self.expected, &self.originals, expires);
        let confirmed = Confirmed { read: self, proof };
        Ok((store, confirmed))
    }
    async fn keep(
        &self,
        store: FileStore<AwaitingVerification>,
        phase: &'static str,
        answer: &PrivateResponse,
    ) -> Result<FileStore<AwaitingVerification>, Unrecovered> {
        let (nonce, answer) = (self.lease.nonce, answer.original());
        tokio::task::spawn_blocking(move || {
            store.keep_answer(nonce, phase, &answer?)?;
            Ok(store)
        })
        .await
        .unwrap_or(Err(CacheError::Unavailable))
        .map_err(|_| self.refused(Why::Unkept(phase)))
    }
}
/// The proof made again, beside the reading it was made of. It is no use
/// until a second reading of the same store finds the same.
pub(crate) struct Confirmed {
    read: Interrupted,
    proof: Verified,
}

impl FileStore<AwaitingVerification> {
    /// Read back everything that stands on the login collected under `lease`
    /// and judge it, as `binding`'s and as of now. It writes nothing. Whose
    /// lease it is, whether this is the store it was taken in and whether
    /// anybody may ask, the caller has judged.
    pub(crate) fn interrupted(
        &self,
        binding: &Bindings,
        lease: &Lease,
    ) -> Result<Interrupted, Unrecovered> {
        let unread = |_: CacheError| Withheld::Unread;
        let state = self.state().map_err(unread)?;
        // Only a new sign-in by David ends a lock (2026-12-25), whoever's
        // lease it names.
        if matches!(state, State::Quarantined(_)) {
            return Err(Withheld::Quarantined.into());
        }
        let publication = self.collection_of(lease).map_err(not_a_collection)?;
        let (raw, original, first) = self.original().map_err(not_enrolled)?;
        // The generation is the lease's own, and the selection below or the
        // begun acknowledgement answers for it.
        let leased = Installed {
            generation: lease.installed.generation.clone(),
            ..first
        };
        if original.binding != *binding || lease.installed != leased {
            return Err(Withheld::Disagrees("lease").into());
        }
        let published = self.reached(&publication)?;
        let (acknowledged, _) = self.acknowledgement(&publication, &raw).map_err(unread)?;
        let (reached, published) = match (published, acknowledged) {
            (Standing::Broken(part), _) => return Err(Why::Publication(part).into()),
            (_, Standing::Broken(part)) => return Err(Why::Acknowledgement(part).into()),
            (Standing::Whole(_), Standing::Whole(_)) => {
                return Err(Unrecovered {
                    why: Why::Acknowledged,
                    reached: Some(Reached::Acknowledged),
                });
            }
            (Standing::Whole(receipt), Standing::Part(part)) => {
                (Reached::Acknowledging(part), Some(receipt))
            }
            (Standing::Whole(receipt), Standing::Nothing) => (Reached::Published, Some(receipt)),
            (Standing::Part(part), Standing::Nothing) => (Reached::Publishing(part), None),
            (Standing::Nothing, Standing::Nothing) => (Reached::Collected, None),
            // Begun on a publication that is not whole now.
            (_, _) => return Err(Why::Publication("receipt").into()),
        };
        let refused = |why| Unrecovered {
            why,
            reached: Some(reached),
        };
        if !matches!(reached, Reached::Acknowledging(_)) {
            if state != publication.held {
                return Err(refused(Why::Login(Withheld::NotCollected)));
            }
            self.selects(binding, &lease.installed)
                .map_err(|why| refused(Why::Login(why)))?;
        }

        let originals = Originals::read(|phase| {
            let name = renewal_file(lease.nonce, phase);
            read_private(&self.root, &name, self.owner, CACHE_LIMIT)
                .map_err(|_| Why::Original(phase))
        })
        .map_err(refused)?;
        if originals.replacement() != publication.bytes {
            return Err(refused(Why::Original("replacement")));
        }
        let expected = Expected {
            run: lease.run.clone(),
            nonce: lease.nonce,
            subject: original.enrollment.subject,
            workspace: original.enrollment.workspace,
        };
        let now = boss_clock_client::wall_now().timestamp();
        let judged = originals.judge(&expected, now).map_err(refused)?;
        let intent = intent_name(lease.nonce);
        let record = |name: &str| {
            optional(&self.root, name, self.owner, STATE_LIMIT)
                .map_err(|_| refused(Why::Login(Withheld::Unread)))
        };
        Ok(Interrupted {
            records: [record(ORIGINAL)?, record(&intent)?],
            expected,
            lease: lease.clone(),
            reached,
            published,
            originals,
            judged,
        })
    }

    /// The same store with the proof in it, if `again`, read after the
    /// provider had answered, is what it was made of. Whether the login is
    /// still current the proof says itself, each time it is used.
    pub(crate) fn vouched_by(
        self,
        confirmed: Confirmed,
        again: &Interrupted,
    ) -> Result<FileStore<Verified>, Unrecovered> {
        if !confirmed.read.is(again) {
            return Err(again.refused(Why::Changed));
        }
        Ok(self.with_verifier(confirmed.proof))
    }

    /// Keep one answer of the provider under its digest. It is written whole
    /// under another name first, so a stop leaves no part under this one. The
    /// name with other bytes in it was changed since, and is left so.
    fn keep_answer(&self, nonce: uuid::Uuid, phase: &str, answer: &[u8]) -> Result<(), CacheError> {
        let digest = crate::launch_controller::hash(answer);
        let name = format!("recovery-{nonce}-{phase}-{digest}.private");
        match optional(&self.root, &name, self.owner, CACHE_LIMIT)? {
            Some(kept) if kept == answer => Ok(()),
            Some(_) => Err(CacheError::Conflict),
            None => {
                let pending = format!("recovery-{}.pending", uuid::Uuid::new_v4());
                self.replace(&name, &pending, answer)
            }
        }
    }
}
