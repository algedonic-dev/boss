//! Which login a private store leases, and who enrolled it (68e53553 S4;
//! ported from the saved ref feat/verify-managed-issuer-publication at
//! 4409719770, files/selection.rs).
//! Two records, neither built from anything a caller sends:
//! `issuer-original.json` says whose verified consent put the store's first
//! login there and under which installed bindings; `selected.json` names the
//! one generation a run may be given. The issuer's storage generation (when
//! the credential was last rotated) and the private generation chosen here
//! are separate facts, and a lease carries the private one.
//!
//! On this slice the only selection there can be is the first one, so
//! `selected.json` must be, byte for byte, what the enrollment record gives.
//! Selecting a published renewal waits for the controller's acknowledgement,
//! which is not ported: until then a store naming any other generation is
//! refused, never read as if it had been acknowledged.
//!
//! The records are metadata: they name login bytes by digest and length and
//! hold none. Nothing here deletes a copy or releases a lease, and nothing in
//! production calls it yet.
use super::super::{Installed, verification};
use super::publication::{Withheld, encode, optional, private_name};
use super::*;
use crate::launch_installation::Bindings;
use verification::{ISSUER, InitialProvenance, Verified};

const ORIGINAL: &str = "issuer-original.json";
const SELECTED: &str = "selected.json";
const STATE: &str = "state.json";

/// The consent one enrollment verified, written down. Its own type, because
/// a record read back is evidence of a past verification and never one: no
/// door turns it into an `InitialProvenance` or a `Verified`.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    enrollment_operation: uuid::Uuid,
    nonce: uuid::Uuid,
    approved_email: String,
    credential: String,
    subject: String,
    workspace: String,
}
impl From<&InitialProvenance> for Enrollment {
    fn from(proof: &InitialProvenance) -> Self {
        Self {
            enrollment_operation: proof.enrollment_operation,
            nonce: proof.nonce,
            approved_email: proof.approved_email.clone(),
            credential: proof.credential.clone(),
            subject: proof.subject.clone(),
            workspace: proof.workspace.clone(),
        }
    }
}

/// `issuer-original.json`: written once, before the store is ever Ready.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Original {
    schema: u32,
    binding: Bindings,
    enrollment: Enrollment,
    bytes: u64,
    sha256: String,
}

/// `selected.json`: the one generation a run may be given.
#[derive(serde::Serialize)]
struct Selected<'a> {
    schema: u32,
    original_sha256: String,
    installed: &'a Installed,
    private_file: String,
    bytes: u64,
    sha256: &'a str,
}

impl Original {
    fn new(binding: &Bindings, enrollment: Enrollment, login: &[u8]) -> Self {
        Self {
            schema: 1,
            binding: binding.clone(),
            enrollment,
            bytes: login.len() as u64,
            sha256: crate::launch_controller::hash(login),
        }
    }
    /// What the first login is installed as. Its generation is the enrollment
    /// operation that produced it, so no caller names one and a second
    /// enrollment can never pass for the first.
    fn installed(&self) -> Result<Installed, CacheError> {
        let from = &self.enrollment;
        let installed = Installed {
            generation: from.enrollment_operation.to_string(),
            ..Installed::from_binding(&self.binding)?
        };
        if self.schema != 1
            || from.enrollment_operation.is_nil()
            || from.nonce.is_nil()
            || [&from.approved_email, &from.workspace]
                .into_iter()
                .any(|value| value.trim().is_empty())
            || from.credential != installed.credential
            || from.subject != installed.principal
            || installed.issuer != ISSUER
        {
            return Err(CacheError::InvalidBinding);
        }
        Ok(installed)
    }
    fn login_file(&self) -> String {
        private_name(self.enrollment.enrollment_operation)
    }
    /// The first selection, from the enrollment record alone. `raw` is this
    /// record as it is on disk.
    fn first_selection(&self, raw: &[u8]) -> Result<Vec<u8>, CacheError> {
        encode(&Selected {
            schema: 1,
            original_sha256: crate::launch_controller::hash(raw),
            installed: &self.installed()?,
            private_file: self.login_file(),
            bytes: self.bytes,
            sha256: &self.sha256,
        })
    }
}

impl FileStore<Verified> {
    /// Put a newly enrolled login in an empty store. Only the proof of a
    /// person's verified consent does this, and the login is the one that
    /// proof holds: a renewal's proof is refused, and no caller hands over
    /// bytes or names a generation.
    pub(crate) fn install_initial(&mut self, binding: &Bindings) -> Result<(), CacheError> {
        let enrollment = Enrollment::from(self.verifier.initial_provenance()?);
        let login = self.verifier.replacement().to_vec();
        self.install(binding, enrollment, &login)
    }
}

#[cfg(test)]
impl FileStore<Verified> {
    /// The same store and proof, once the signed identity has expired.
    pub(crate) fn expire(&mut self) {
        verification::tests::expire(&mut self.verifier);
    }
}

impl<V: PrivateVerifier + 'static> FileStore<V> {
    /// Every name is judged before one is written, so a store that already
    /// holds another enrollment, or has leased since, is left as it was. The
    /// state is written last, and only after the three records read back
    /// through the reading a lease makes. An install that stopped part way
    /// leaves whole records the same proof can finish, or a part that no
    /// install accepts and no lease reads.
    fn install(
        &mut self,
        binding: &Bindings,
        enrollment: Enrollment,
        login: &[u8],
    ) -> Result<(), CacheError> {
        let original = Original::new(binding, enrollment, login);
        let installed = original.installed()?;
        if login.len() > CACHE_LIMIT || self.verifier.verify(login, &installed.principal)? != login
        {
            return Err(CacheError::InvalidBinding);
        }
        let raw = encode(&original)?;
        let selected = original.first_selection(&raw)?;
        let ready = State::Ready(installed.clone());
        let state = encode(&ready)?;
        let file = original.login_file();
        let records = [
            (ORIGINAL, raw.as_slice(), STATE_LIMIT),
            (file.as_str(), login, CACHE_LIMIT),
            (SELECTED, selected.as_slice(), STATE_LIMIT),
        ];
        self.check_lock()?;
        for (name, value, limit) in
            records
                .into_iter()
                .chain([(STATE, state.as_slice(), STATE_LIMIT)])
        {
            if optional(&self.root, name, self.owner, limit)?.is_some_and(|held| held != value) {
                return Err(CacheError::Conflict);
            }
        }
        for (name, value, _) in records {
            self.retain_private(name, value)?;
        }
        if self.selection()? != (binding.clone(), installed) {
            return Err(CacheError::Unavailable);
        }
        self.retain_private(STATE, &state)?;
        if self.state()? != ready {
            return Err(CacheError::Unavailable);
        }
        Ok(())
    }

    /// The one login this store may lease and the bindings it was enrolled
    /// under, judged whole on every use: what the store's records say, and
    /// the held verifier's word for the login's bytes now. There is no other
    /// source: Ready metadata alone selects nothing.
    fn selection(&mut self) -> Result<(Bindings, Installed), CacheError> {
        let (binding, installed, login) = self.enrolled()?;
        if self.verifier.verify(&login, &installed.principal)? != login {
            return Err(CacheError::InvalidBinding);
        }
        Ok((binding, installed))
    }
    /// The enrollment record, the selection it gives and the exact login
    /// bytes, agreeing. Whether that login is still good is not asked.
    fn enrolled(&self) -> Result<(Bindings, Installed, Vec<u8>), CacheError> {
        self.check_lock()?;
        let raw = read_private(&self.root, ORIGINAL, self.owner, STATE_LIMIT)?;
        let original: Original =
            serde_json::from_slice(&raw).map_err(|_| CacheError::Unavailable)?;
        let installed = original.installed()?;
        if read_private(&self.root, SELECTED, self.owner, STATE_LIMIT)?
            != original.first_selection(&raw)?
        {
            return Err(CacheError::InvalidBinding);
        }
        let login = read_private(&self.root, &original.login_file(), self.owner, CACHE_LIMIT)?;
        if login.len() as u64 != original.bytes
            || crate::launch_controller::hash(&login) != original.sha256
        {
            return Err(CacheError::InvalidBinding);
        }
        Ok((original.binding, installed, login))
    }

    /// This is the store at `path`, and `lease` is of the very login it was
    /// enrolled with under `binding`, renewal owner included. For the
    /// publisher of what that lease collected. The login the lease was taken
    /// on may have expired since, so no verifier is asked for it.
    pub(crate) fn leased_from(
        &self,
        binding: &Bindings,
        lease: &Lease,
        path: &Path,
        owner: u32,
    ) -> Result<(), Withheld> {
        let identity = |directory: &File| {
            let metadata = directory.metadata().map_err(|_| Withheld::Unread);
            metadata.map(|metadata| (metadata.dev(), metadata.ino()))
        };
        let named = private_directory(path, self.owner).map_err(|_| Withheld::Unread)?;
        if owner != self.owner || identity(&named)? != identity(&self.root)? {
            return Err(Withheld::Disagrees("store"));
        }
        let (enrolled, installed, _) = self.enrolled().map_err(|error| match error {
            CacheError::Unavailable => Withheld::Unread,
            _ => Withheld::Disagrees("enrollment"),
        })?;
        if enrolled != *binding || installed != lease.installed {
            return Err(Withheld::Disagrees("lease"));
        }
        Ok(())
    }

    /// `installed` is what this store selects, and it is available now.
    pub(super) fn check_selected(&mut self, installed: &Installed) -> Result<(), CacheError> {
        if self.selection()?.1 != *installed {
            return Err(CacheError::InvalidBinding);
        }
        Ok(())
    }

    /// Lease the selected login to one run, if it is the generation the run
    /// asked for and was enrolled under exactly these bindings. An error from
    /// the swap itself may leave the lease on disk; the state file says so,
    /// and nothing here unlocks it.
    pub(in crate::launch_controller::managed_cache) fn acquire_selected(
        &mut self,
        prepared: &crate::launch_controller::Prepared,
        bindings: &Bindings,
        requested_generation: &str,
        nonce: uuid::Uuid,
    ) -> Result<Lease, CacheError> {
        let (enrolled, installed) = self.selection()?;
        if enrolled != *bindings || installed.generation != requested_generation {
            return Err(CacheError::InvalidBinding);
        }
        super::super::acquire_installed(prepared, bindings, nonce, installed, self)
    }

    /// The disk still says exactly this lease, over the login it selected.
    pub(in crate::launch_controller::managed_cache) fn recheck_lease(
        &mut self,
        lease: &Lease,
    ) -> Result<(), CacheError> {
        if self.state()? != State::Leased(lease.clone()) {
            return Err(CacheError::Conflict);
        }
        self.check_selected(&lease.installed)
    }

    /// An installed store for a test whose verifier is not `Verified`. It
    /// writes through the same install; only the person's consent is made up,
    /// and its operation is the binding's storage generation so that
    /// `Installed::from_binding` names the login it plants.
    #[cfg(test)]
    pub(in crate::launch_controller::managed_cache) fn plant(
        &mut self,
        binding: &Bindings,
        login: &[u8],
    ) {
        let enrollment = Enrollment {
            enrollment_operation: binding.storage_generation.parse().unwrap(),
            nonce: uuid::Uuid::new_v4(),
            approved_email: "approved@example.invalid".into(),
            credential: binding.credential.clone(),
            subject: binding.principal.clone(),
            workspace: "synthetic-workspace".into(),
        };
        self.install(binding, enrollment, login).unwrap();
    }
}
