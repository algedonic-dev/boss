//! The lease one launch holds over the selected private login (68e53553 S4;
//! ported from the saved ref feat/verify-managed-issuer-publication at
//! 4409719770, managed_cache/issuer.rs). Enrollment, publication and
//! acknowledgement are in files/, and nothing in production calls this yet.
use super::{CacheError, Lease, files, ipc, verification};

/// A durable lease beside the open store that holds it. Only
/// `acquire_verified` makes one: it has no deserialiser and no Debug, and
/// neither a `Lease` read from disk nor a receipt becomes one. It keeps the
/// store's OS lock, so no other broker opens the store while it lives.
/// Dropping it closes the lock and releases nothing: the disk still says
/// Leased.
pub(crate) struct HeldLease {
    lease: Lease,
    store: files::FileStore<verification::Verified>,
    issuer_storage_generation: String,
}
impl HeldLease {
    pub(crate) fn lease(&self) -> &Lease {
        &self.lease
    }
    /// What the launch group writes down before anything is sent. The lease,
    /// the enrollment, the login bytes and their expiry are all judged again
    /// here, so call it right before the write. It names no running Pod,
    /// because there is none yet.
    pub(crate) fn intent_binding(&mut self) -> Result<serde_json::Value, CacheError> {
        self.store.recheck_lease(&self.lease)?;
        let installed = &self.lease.installed;
        Ok(
            serde_json::json!({"schema":1,"run":self.lease.run,"nonce":self.lease.nonce,
            "credential":installed.credential,"issuer":installed.issuer,
            "principal":installed.principal,
            "issuer_storage_generation":self.issuer_storage_generation,
            "cache_generation":installed.generation}),
        )
    }
}

/// Lease the selected login to the run an admitted command names. The caller
/// is the launch producer, which has already judged and kept the command
/// (launch_group/inputs.rs); this checks only that the message, the prepared
/// command and the bindings it hands over are of one launch, and refuses an
/// Acquire that names no command. A refusal of what it was handed writes
/// nothing.
pub(crate) fn acquire_verified(
    request: &ipc::Request,
    prepared: &crate::launch_controller::Prepared,
    bindings: &crate::launch_installation::Bindings,
    mut store: files::FileStore<verification::Verified>,
) -> Result<HeldLease, CacheError> {
    let ipc::Phase::Acquire {
        generation,
        execution: Some(execution),
    } = &request.phase
    else {
        return Err(CacheError::InvalidBinding);
    };
    if request.schema != 1
        || request.run.is_nil()
        || request.nonce.is_nil()
        || request.run.to_string() != prepared.run
        || request.credential != bindings.credential
        || execution.bound_seconds != prepared.bound.as_secs()
        || execution.grace_seconds != prepared.grace.as_secs()
        || execution.argv != prepared.argv
        || execution.snapshot != prepared.snapshot
    {
        return Err(CacheError::InvalidBinding);
    }
    let lease = store.acquire_selected(prepared, bindings, generation, request.nonce)?;
    Ok(HeldLease {
        lease,
        store,
        issuer_storage_generation: bindings.storage_generation.clone(),
    })
}

#[cfg(test)]
#[path = "issuer/tests.rs"]
mod tests;
