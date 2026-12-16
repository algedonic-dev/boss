//! Credentials registry — KNOWLEDGE about credentials as registry
//! data (packet 7ee101aa, second leg).
//!
//! Possession of a credential lives in Secrets and token files, where
//! it always has. What this registry holds is everything else: kind,
//! issuer, principal, scopes, where the value is stored, who consumes
//! it, and its rotation posture — so that "what can this token do?"
//! is a lookup, not an experiment. On 2026-09-02 an admin token went
//! half-used for days because its scope lived in nobody's head but
//! David's, and a 403 was how an agent learned /user was out of
//! scope. That question is now `GET /api/credentials/{id}`.
//!
//! THE ONE RULE: a row carries LOCATIONS, never contents. No secret
//! value ever enters this module, its table, or its HTTP surface.
//!
//! Readers: `boss credential list` (boss-cli), the weekly
//! forge-token-audit (compares live forge tokens against rows of kind
//! `forgejo-access-token`, both directions), and any agent asking a
//! scope question. Writes are the instance's DECLARATION and the
//! rotation path (`rotated_at`/`notes`); the mutability decision is
//! written down in
//! `infra/postgres/schema/202609031700-credentials-are-registry-rows.sql`.
//!
//! WHO AUTHORS A ROW (backlog ee368d0c, 2026-09-18). Until that car
//! the rows were authored by migrations, so every OSS install booted
//! with one operator's forge, Stripe and Cloudflare credential ids —
//! instance data in the platform schema. Now the instance declares
//! them: `seeds/credentials.toml` in the tenant contract, published by
//! `boss tenant publish` through `POST /api/credentials/batch`
//! (insert-if-absent by id, one `credential.declared` fact per row
//! inserted — the classes/locations/agents doors' shape). The
//! migration 20260918-instance-data-leaves-the-platform-schema removes
//! the rows the historical migrations seeded where nothing references
//! them, so a fresh database holds no credential row until an instance
//! declares one. Values never enter: the declaration shape has no field
//! a value could ride in.
//!
//! The rotation path's write is the other HTTP write on this surface —
//! `POST /api/credentials/{id}/rotation/{phase}` — because the broker
//! is a dispatcher handler and handlers own no database: each phase
//! records a `credential.minted` / `.installed` / `.verified` /
//! `.revoked` event (declared in `event_kinds`, source `jobs`), and
//! the install phase stamps `rotated_at` in the same transaction.
//!
//! RETIREMENT IS A FACT (backlog eb88a82a, 2026-11-21). A credential
//! nothing reads any more is retired through `POST /api/credentials/
//! {id}/retire`, which sets `retired_at` and records one
//! `credential.retired` in the same transaction; the rebuild replays it.
//! Until then the one retirement on record (dauld-github-token,
//! 20260930234959) was prose in `notes`, which the log could not rebuild
//! and the tenant export wrote back into the seed as live.
//!
//! Hexagonal: port trait + Pg adapter + in-memory adapter + HTTP
//! door, the same shape as `delivery` and `cadence`.

pub mod broker_stage;
pub mod generation;
pub mod http;
pub mod in_memory;
pub mod port;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "postgres")]
pub mod rebuild;
pub mod receipt;
pub mod runner_delivery;
pub mod seed;
pub mod types;

/// Stable identifier for a minted, high-entropy credential, over its exact bytes.
pub fn credential_fingerprint(value: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(value.as_bytes());
    format!("sha256:{}", hex::encode(&digest[..6]))
}

pub fn valid_credential_fingerprint(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 12
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// During rollout, require at least one identifier. When both are recorded,
/// each must name the same credential; an invalid one cannot be ignored.
pub fn credential_identity_matches(
    value: &str,
    last_eight: Option<&str>,
    fingerprint: Option<&str>,
) -> bool {
    (last_eight.is_some() || fingerprint.is_some())
        && last_eight.is_none_or(|suffix| suffix.len() == 8 && value.ends_with(suffix))
        && fingerprint.is_none_or(|fingerprint| fingerprint == credential_fingerprint(value))
}

pub use in_memory::InMemoryCredentials;
pub use port::{CredentialsError, CredentialsRegistry, declared_event, retired_event, retired_id};
#[cfg(feature = "postgres")]
pub use postgres::PgCredentials;
pub use seed::{load_credentials_toml, parse_credentials_toml};
pub use types::{
    CredentialBatch, CredentialInput, CredentialRow, CredentialsBatchOutcome, Retirement,
    RotationPhase, validate_credential,
};

#[cfg(test)]
mod fingerprint_tests {
    use super::*;

    #[test]
    fn shell_and_rust_fingerprints_agree_on_the_exact_bytes() {
        let helper = boss_testing::repo_root().join("infra/lib/credential-fingerprint.sh");
        for value in [
            "fake-runner-generation-installed-on-forge",
            "sample-fixture-12345678\n",
            "fixture--with a space ",
        ] {
            let output = std::process::Command::new("bash")
                .args(["-ec", ". \"$1\"; fingerprint \"$2\"", "fingerprint-test"])
                .arg(&helper)
                .arg(value)
                .output()
                .unwrap();
            assert!(output.status.success());
            let observed = String::from_utf8(output.stdout).unwrap();
            assert_eq!(observed, credential_fingerprint(value));
            assert!(valid_credential_fingerprint(&observed));
        }
        assert_eq!(
            credential_fingerprint("fake-runner-generation-installed-on-forge"),
            "sha256:a587538bff85"
        );
    }
}
