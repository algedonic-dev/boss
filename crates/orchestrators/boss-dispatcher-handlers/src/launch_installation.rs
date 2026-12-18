//! Published launch bindings and the shared registry/install predicate.
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bindings {
    pub schema: u64,
    pub generation: String,
    pub harness: String,
    pub harness_sha256: String,
    pub image: String,
    pub image_platform: String,
    pub binary: String,
    pub binary_version: String,
    pub argv_help_sha256: String,
    pub helper_sha256: String,
    pub kubectl_sha256: String,
    pub credential: String,
    pub issuer: String,
    pub principal: String,
    pub scopes: Vec<String>,
    pub storage_generation: String,
    pub login_file: String,
    pub secret: String,
    pub renewal_owner: String,
}

/// One registry/install predicate for launcher and private broker metadata.
/// Parsing the typed row happens before this judgement; no value is read.
pub fn credential_matches(row: &boss_jobs::credentials::CredentialRow, binding: &Bindings) -> bool {
    let expected_storage = format!("Secret boss-dev/{}/{}", binding.secret, binding.login_file);
    row.id == binding.credential
        && row.issuer == binding.issuer
        && row.principal == binding.principal
        && row.scopes == json!(binding.scopes)
        && row.storage_location == expected_storage
        && row.consumers.as_array().is_some_and(|items| {
            items
                .iter()
                .any(|c| c["kind"] == "harness" && c["location"] == binding.harness)
        })
        && row.rotated_at.map(|t| t.to_rfc3339()).as_deref()
            == Some(binding.storage_generation.as_str())
        && !crate::launch_job::DEV_POD_SECRETS.contains(&binding.secret.as_str())
}
