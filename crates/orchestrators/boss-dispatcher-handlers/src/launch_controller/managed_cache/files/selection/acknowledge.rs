//! The acknowledgement that puts a published login in use (68e53553 S4;
//! ported from the saved ref feat/verify-managed-issuer-publication at
//! 4409719770, files/selection/acknowledge.rs). The one door from Collected
//! to Ready: it answers a caller that shows the publication's own receipt, on
//! the authority of a context it was asked again under
//! (launch_group/inputs/acknowledge.rs).
//!
//! Four things change, in one order: the intent is kept, `selected.json`
//! names the published login, `state.json` says Ready, and the receipt is
//! kept. THE RECEIPT IS THE ACKNOWLEDGEMENT. A store stopped anywhere before
//! it leases nothing, Ready or not, because no selection but the first is
//! read without its receipt (`acknowledged_selection`). What a stop left is
//! named and kept, and the same broker, whose proof still vouches for the
//! login, finishes it when asked again. One that restarted holds no proof
//! until the publication's recovery has made it one (selection/recovery.rs).
//!
//! Nothing here locks or unlocks a login, calls a provider or deletes a copy,
//! and nothing in production calls it yet.
use super::super::publication::{Publication, Receipt, not_a_collection};
use super::*;

/// The kept admission a controller acknowledged on: its file in the
/// installation and that file's digest. It is written into the intent, and
/// this store, which cannot read the installation, takes it as it is given.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Asked {
    pub(crate) admission: String,
    pub(crate) sha256: String,
}

/// The receipt: which login was put in use, by which intent, and the exact
/// selection and state that did it. It reports a past effect and grants
/// nothing.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Acknowledged {
    schema: u32,
    run: String,
    nonce: uuid::Uuid,
    generation: String,
    publication_sha256: String,
    intent_sha256: String,
    selected_sha256: String,
    ready_sha256: String,
}

/// Why a login is not acknowledged. Fixed words only, never a value that was
/// read. All but `Stopped` were answered before a write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unacknowledged {
    /// The login store's own answer, as it gives it to a publisher.
    Login(Withheld),
    /// There is no whole publication to acknowledge, and this is what there
    /// is of it.
    Unpublished(Box<Standing>),
    /// The receipt shown is not that publication's.
    OtherReceipt,
    /// An acknowledgement was begun, and this part of it is not the one it
    /// must be, or is missing beneath a later one. Nothing here finishes or
    /// replaces it.
    Broken(&'static str),
    /// The writes began and did not end well. How far they got, or None when
    /// that could not be read back.
    Stopped(Option<Box<Standing<Acknowledged>>>),
}

/// What is about to be done, and all of it that cannot be derived again: who
/// asked, and the selection this one replaces.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    schema: u32,
    publication: Receipt,
    asked: Asked,
    before: Selected,
    after: Selected,
}

/// Every record of one acknowledgement. A retry takes `asked` and `before`
/// from the kept intent, derives the rest again and compares the bytes.
pub(super) struct Acknowledgement {
    intent: Vec<u8>,
    before: Vec<u8>,
    after: Vec<u8>,
    ready: State,
    ready_bytes: Vec<u8>,
    receipt: Acknowledged,
    receipt_bytes: Vec<u8>,
}
impl Acknowledgement {
    /// `raw` is the enrollment record both selections stand on.
    fn new(
        publication: &Publication,
        raw: &[u8],
        before: Selected,
        asked: Asked,
    ) -> Result<Self, CacheError> {
        let (lease, next) = (publication.lease(), publication.next());
        let sha256 = crate::launch_controller::hash;
        if before.schema != 1
            || before.original_sha256 != sha256(raw)
            || before.installed != lease.installed
            || before.private_file != format!("generation-{}.auth", lease.installed.generation)
        {
            return Err(CacheError::InvalidBinding);
        }
        let after = Selected {
            schema: 1,
            original_sha256: before.original_sha256.clone(),
            installed: next.clone(),
            private_file: private_name(lease.nonce),
            bytes: publication.bytes.len() as u64,
            sha256: sha256(&publication.bytes),
        };
        let ready = State::Ready(next.clone());
        let (before_bytes, after_bytes) = (encode(&before)?, encode(&after)?);
        let ready_bytes = encode(&ready)?;
        let intent = encode(&Intent {
            schema: 1,
            publication: publication.receipt().clone(),
            asked,
            before,
            after,
        })?;
        let receipt = Acknowledged {
            schema: 1,
            run: lease.run.clone(),
            nonce: lease.nonce,
            generation: next.generation.clone(),
            publication_sha256: sha256(&publication.receipt_bytes),
            intent_sha256: sha256(&intent),
            selected_sha256: sha256(&after_bytes),
            ready_sha256: sha256(&ready_bytes),
        };
        Ok(Self {
            receipt_bytes: encode(&receipt)?,
            intent,
            before: before_bytes,
            after: after_bytes,
            ready,
            ready_bytes,
            receipt,
        })
    }
}
pub(super) fn intent_name(nonce: uuid::Uuid) -> String {
    format!("acknowledgement-{nonce}.json")
}
fn receipt_name(nonce: uuid::Uuid) -> String {
    format!("acknowledgement-{nonce}-receipt.json")
}

impl<V: PrivateVerifier + 'static> FileStore<V> {
    /// The acknowledgement the kept intent began, if one did, and how far it
    /// got. The parts are the intent, the selection, the ready state and the
    /// receipt; until the receipt, the login being replaced must be there too.
    pub(super) fn acknowledgement(
        &self,
        publication: &Publication,
        raw: &[u8],
    ) -> Result<(Standing<Acknowledged>, Option<Acknowledgement>), CacheError> {
        let nonce = publication.lease().nonce;
        let kept = |name: &str| optional(&self.root, name, self.owner, STATE_LIMIT);
        let receipt = kept(&receipt_name(nonce))?;
        let Some(intent) = kept(&intent_name(nonce))? else {
            let stands = match receipt {
                Some(_) => Standing::Broken("intent"),
                None => Standing::Nothing,
            };
            return Ok((stands, None));
        };
        let begun = serde_json::from_slice::<Intent>(&intent)
            .ok()
            .and_then(|kept| {
                let replaced = kept.before.clone();
                Acknowledgement::new(publication, raw, kept.before, kept.asked)
                    .ok()
                    .map(|begun| (replaced, begun))
            })
            .filter(|(_, begun)| begun.intent == intent);
        let Some((replaced, begun)) = begun else {
            return Ok((Standing::Broken("intent"), None));
        };
        if receipt.is_none() {
            let login = optional(&self.root, &replaced.private_file, self.owner, CACHE_LIMIT)?;
            if login.is_none_or(|login| {
                login.len() as u64 != replaced.bytes
                    || crate::launch_controller::hash(&login) != replaced.sha256
            }) {
                return Ok((Standing::Broken("replaced login"), None));
            }
        }
        let state = self.state()?;
        let selected = read_private(&self.root, SELECTED, self.owner, STATE_LIMIT)?;
        let held = state == publication.held;
        let stands = match receipt {
            Some(receipt) if receipt != begun.receipt_bytes => Standing::Broken("receipt"),
            // Written last, so it stands on both effects. What the store did
            // with the login since is no part of it.
            Some(_) if selected == begun.before => Standing::Broken("selection"),
            Some(_) if held => Standing::Broken("ready"),
            Some(_) => Standing::Whole(begun.receipt.clone()),
            None if held && selected == begun.before => Standing::Part("intent"),
            None if selected != begun.after => Standing::Broken("selection"),
            None if held => Standing::Part("selection"),
            None if state == begun.ready => Standing::Part("ready"),
            None => Standing::Broken("ready"),
        };
        Ok((stands, Some(begun)))
    }

    /// Where the acknowledgement of the login collected under `lease` stands.
    /// It writes nothing and asks no verifier, so a broker that restarted can
    /// ask it too.
    pub(crate) fn acknowledgement_of(
        &self,
        lease: &Lease,
    ) -> Result<Standing<Acknowledged>, Withheld> {
        let publication = self.collection_of(lease).map_err(not_a_collection)?;
        let (raw, _, _) = self.original().map_err(not_enrolled)?;
        let (stands, _) = self
            .acknowledgement(&publication, &raw)
            .map_err(|_| Withheld::Unread)?;
        Ok(stands)
    }

    /// The login `selected` names and its bytes, which only a published login
    /// with a whole acknowledgement of exactly that selection has.
    pub(super) fn acknowledged_selection(
        &self,
        raw: &[u8],
        selected: &[u8],
    ) -> Result<(Installed, Vec<u8>), CacheError> {
        let unread = |error| match error {
            Withheld::Unread => CacheError::Unavailable,
            _ => CacheError::InvalidBinding,
        };
        let named: Selected =
            serde_json::from_slice(selected).map_err(|_| CacheError::InvalidBinding)?;
        let nonce = uuid::Uuid::parse_str(&named.installed.generation)
            .map_err(|_| CacheError::InvalidBinding)?;
        let lease = self.collected_under(nonce).map_err(unread)?;
        let publication = self.collection_of(&lease)?;
        let published = self.reached(&publication).map_err(unread)?;
        let acknowledged = self.acknowledgement(&publication, raw)?;
        let (Standing::Whole(_), (Standing::Whole(_), Some(acknowledged))) =
            (published, acknowledged)
        else {
            return Err(CacheError::InvalidBinding);
        };
        if acknowledged.after != selected {
            return Err(CacheError::InvalidBinding);
        }
        Ok((publication.next().clone(), publication.bytes))
    }

    /// Put the login collected under `lease` and published with `received` in
    /// use, once: asked again, it finishes what a stop left or answers the
    /// receipt already kept, whatever became of the login since. Whose lease
    /// it is, whether this is the store it was taken in and whether anybody
    /// may ask, the caller has judged. `in_time` is as `publish_collected`
    /// takes it: asked once, after the verifier has answered and before the
    /// first write, and never for a receipt already kept.
    pub(crate) fn acknowledge_published(
        &mut self,
        binding: &Bindings,
        lease: &Lease,
        received: &Receipt,
        asked: Asked,
        in_time: impl FnOnce() -> bool,
    ) -> Result<Acknowledged, Unacknowledged> {
        let login = Unacknowledged::Login;
        let state = self.state().map_err(|_| login(Withheld::Unread))?;
        if state == State::Quarantined(lease.clone()) {
            return Err(login(Withheld::Quarantined));
        }
        let publication = self
            .collection_of(lease)
            .map_err(|error| login(not_a_collection(error)))?;
        match self.reached(&publication).map_err(login)? {
            Standing::Whole(_) => {}
            short => return Err(Unacknowledged::Unpublished(Box::new(short))),
        }
        // The caller's copy is a claim. Its bytes are the kept receipt's, or
        // it is nothing (review 2f42ee8d F1).
        if encode(received).as_ref() != Ok(&publication.receipt_bytes) {
            return Err(Unacknowledged::OtherReceipt);
        }
        let (raw, original, _) = self
            .original()
            .map_err(|error| login(not_enrolled(error)))?;
        if original.binding != *binding {
            return Err(login(Withheld::Disagrees("lease")));
        }
        let (stands, begun) = self
            .acknowledgement(&publication, &raw)
            .map_err(|_| login(Withheld::Unread))?;
        let acknowledgement = match (stands, begun) {
            // The receipt reports a past effect, and needs no proof now.
            (Standing::Whole(receipt), _) => return Ok(receipt),
            (Standing::Broken(part), _) => return Err(Unacknowledged::Broken(part)),
            (_, Some(begun)) => begun,
            (_, None) => {
                if state != publication.held {
                    return Err(login(Withheld::NotCollected));
                }
                self.selects(binding, &lease.installed).map_err(login)?;
                read_private(&self.root, SELECTED, self.owner, STATE_LIMIT)
                    .map_err(|_| Withheld::Unread)
                    .and_then(|before| {
                        let before =
                            serde_json::from_slice(&before).map_err(|_| Withheld::Unread)?;
                        Acknowledgement::new(&publication, &raw, before, asked)
                            .map_err(|_| Withheld::Disagrees("selection"))
                    })
                    .map_err(login)?
            }
        };
        let vouched = self
            .verifier
            .verify(&publication.bytes, &publication.next().principal);
        if vouched.as_ref() != Ok(&publication.bytes) {
            return Err(login(Withheld::Unverified));
        }
        if !in_time() {
            return Err(login(Withheld::Expired));
        }
        let settled = self.settle(&publication, &acknowledgement);
        match (settled, self.acknowledgement_of(lease)) {
            (Ok(()), Ok(Standing::Whole(receipt))) => Ok(receipt),
            (_, stands) => Err(Unacknowledged::Stopped(stands.ok().map(Box::new))),
        }
    }
    /// The writes, in their one order. Each effect is written only over what
    /// the intent says it replaces, and found already there it is not written
    /// again.
    fn settle(
        &self,
        publication: &Publication,
        acknowledgement: &Acknowledgement,
    ) -> Result<(), CacheError> {
        let nonce = publication.lease().nonce;
        let selected = || read_private(&self.root, SELECTED, self.owner, STATE_LIMIT);
        let pending = |of: &str| format!("{of}-{}.pending", uuid::Uuid::new_v4());
        self.retain_private(&intent_name(nonce), &acknowledgement.intent)?;
        if selected()? == acknowledgement.before {
            self.replace(SELECTED, &pending("selected"), &acknowledgement.after)?;
        }
        if self.state()? == publication.held && selected()? == acknowledgement.after {
            self.replace(STATE, &pending("state"), &acknowledgement.ready_bytes)?;
        }
        if self.state()? != acknowledgement.ready || selected()? != acknowledgement.after {
            return Err(CacheError::Conflict);
        }
        self.retain_private(&receipt_name(nonce), &acknowledgement.receipt_bytes)
    }
}
