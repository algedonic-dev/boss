//! `credential.rotate.launcher` — the credential broker mints a factory
//! seat launcher's FIRST credential (design b1a57de0 Q1, option A,
//! answered by David 2026-12-13 14:54Z; backlog 7bfa8db1).
//!
//! WHAT IT MINTS. The jobs API knows a launcher by a credential it
//! PRESENTS in `x-boss-launcher-credential`, resolved by the launcher
//! credential door (`boss_jobs::launcher_credential`) against the mount
//! of one Secret, `boss/launcher-credential`, which only this handler
//! writes. What the credential opens is that door's to say: filing a
//! launch record and the whoami read, and nothing else.
//!
//! THE SAME WALK AS THE OBSERVER'S. b1a57de0 decided the launcher's
//! credential is minted "the same way as the observer's", so this handler
//! is that walk ([`FirstMinter`]) behind another [`Door`]: a first
//! credential only, on a REAL `rotate-a-credential` packet whose
//! `human_only` scope step a person completed, with a live registry row
//! of kind [`REGISTRY_KIND`] for `launcher:<adapter>` read first, and the
//! value verified by presenting it to the launcher door. Every rotation
//! is refused for a person, because this door, like the observer's, keeps
//! no tally of which slot a request matched. The reasons are written once,
//! in [`super::credential_rotate_lifecycle_observer`].
//!
//! A SEPARATE DOOR, KIND AND SECRET. The observer reports a seat's end
//! and the launcher its start; b1a57de0 keeps the two powers apart. An
//! observer's registry row cannot receive a launcher's credential, nor
//! the reverse, and neither Secret's slots are in the other's directory.
//!
//! INERT as of 2026-12-15: no registry row is published, so every firing
//! refuses before it mints, and the first mint is a person's scope with
//! passkey presence. `infra/cluster/launcher-credential-declaration.toml`
//! says what the row waits for.

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::launcher_credential;
use std::sync::Arc;

use super::credential_issuer::SecretStore;
use super::credential_rotate_lifecycle_observer::{Door, FirstMinter, ResolvePoll};

/// The handler's registered name — the `handler = "…"` of its rules.
pub const HANDLER: &str = "credential.rotate.launcher";

/// The registry kind of a launcher credential's row.
pub const REGISTRY_KIND: &str = "launcher-credential";

/// The launcher's door.
pub static LAUNCHER: Door = Door {
    label: "launcher",
    registry_kind: REGISTRY_KIND,
    header: launcher_credential::HEADER,
    whoami_path: launcher_credential::WHOAMI_PATH,
    principal_of: launcher_credential::principal_of,
};

pub struct CredentialRotateLauncher(FirstMinter);

impl CredentialRotateLauncher {
    pub fn new(jobs_base: impl Into<String>, secrets: Arc<dyn SecretStore>) -> Arc<Self> {
        Self::with_poll(jobs_base, secrets, ResolvePoll::default())
    }

    pub fn with_poll(
        jobs_base: impl Into<String>,
        secrets: Arc<dyn SecretStore>,
        poll: ResolvePoll,
    ) -> Arc<Self> {
        Arc::new(Self(FirstMinter::new(&LAUNCHER, jobs_base, secrets, poll)))
    }
}

#[async_trait]
impl Handler for CredentialRotateLauncher {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        self.0.on_scope(args, ctx).await
    }
}

#[cfg(test)]
mod tests;
