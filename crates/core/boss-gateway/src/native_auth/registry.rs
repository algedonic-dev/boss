//! Registered redirects are versioned data, never request parameters.
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ClientRegistration {
    pub client: String,
    pub version: u32,
    pub redirect: String,
    pub display_name: String,
}

#[async_trait]
pub trait NativeClientRegistry: Send + Sync {
    /// None means unknown on a successfully read declaration. An unread
    /// or invalid registry is an error, never an empty declaration.
    async fn get(
        &self,
        client: &str,
        version: Option<u32>,
    ) -> Result<Option<ClientRegistration>, String>;
}

pub const DECLARATION_PATH: &str = "infra/platform/native-auth-clients.toml";
const MAX_DECLARATION_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format_version: u32,
    client: Vec<ClientRegistration>,
}

pub struct ClientDeclarations(Vec<ClientRegistration>);

impl ClientDeclarations {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_DECLARATION_BYTES {
            return Err("native client declaration exceeds its 64 KiB transport budget".into());
        }
        let document: Document =
            toml::from_str(text).map_err(|_| "invalid native client declaration".to_string())?;
        if document.format_version != 1 || document.client.len() > 128 {
            return Err("unsupported or oversized native client declaration".into());
        }
        for (index, row) in document.client.iter().enumerate() {
            let redirect = reqwest::Url::parse(&row.redirect)
                .map_err(|_| "native client redirect is not an absolute URI".to_string())?;
            if row.client.is_empty()
                || row.client.len() > 128
                || !row
                    .client
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                || row.version == 0
                || row.display_name.trim().is_empty()
                || row.display_name.len() > 256
                || row.display_name.chars().any(char::is_control)
                || row.redirect.len() > 2048
                || row.redirect.chars().any(char::is_control)
                || redirect.fragment().is_some()
                || !redirect.username().is_empty()
                || redirect.password().is_some()
                || redirect.cannot_be_a_base()
                || redirect
                    .query_pairs()
                    .any(|(key, _)| key == "code" || key == "state")
                || document.client[..index]
                    .iter()
                    .any(|old| old.client == row.client && old.version == row.version)
            {
                return Err("invalid or duplicate native client registration".into());
            }
        }
        Ok(Self(document.client))
    }
}

#[async_trait]
impl NativeClientRegistry for ClientDeclarations {
    async fn get(
        &self,
        client: &str,
        version: Option<u32>,
    ) -> Result<Option<ClientRegistration>, String> {
        Ok(self
            .0
            .iter()
            .filter(|row| row.client == client && version.is_none_or(|v| row.version == v))
            .max_by_key(|row| row.version)
            .cloned())
    }
}

pub struct FileClientRegistry {
    path: std::path::PathBuf,
}
impl FileClientRegistry {
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into() }
    }
}
#[async_trait]
impl NativeClientRegistry for FileClientRegistry {
    async fn get(
        &self,
        client: &str,
        version: Option<u32>,
    ) -> Result<Option<ClientRegistration>, String> {
        use tokio::io::AsyncReadExt;
        let file = tokio::fs::File::open(&self.path)
            .await
            .map_err(|_| "native client registry unread".to_string())?;
        let mut bytes = Vec::new();
        file.take((MAX_DECLARATION_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "native client registry unread".to_string())?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| "native client registry is not UTF-8".to_string())?;
        ClientDeclarations::parse(text)?.get(client, version).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_native_clients_are_readable_versioned_declarations() {
        let declarations = ClientDeclarations::parse(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../infra/platform/native-auth-clients.toml"
        )))
        .unwrap();
        assert!(
            !declarations.0.is_empty(),
            "the published native-client declaration has its intended rows"
        );
    }

    const DECLARATION: &str = r#"
format_version = 1
[[client]]
client = "fixture"
version = 1
redirect = "fixture-client://auth"
display_name = "Fixture app"
[[client]]
client = "fixture"
version = 2
redirect = "fixture-client://new-auth"
display_name = "Fixture app v2"
"#;

    #[tokio::test]
    async fn native_client_registration_keeps_the_exact_pinned_version() {
        let declarations = ClientDeclarations::parse(DECLARATION).unwrap();
        let current = declarations.get("fixture", None).await.unwrap().unwrap();
        assert_eq!(current.version, 2);
        assert_eq!(current.redirect, "fixture-client://new-auth");
        let pinned = declarations.get("fixture", Some(1)).await.unwrap().unwrap();
        assert_eq!(pinned.version, 1);
        assert_eq!(pinned.redirect, "fixture-client://auth");
        assert_eq!(declarations.get("unknown", None).await.unwrap(), None);
        assert_eq!(declarations.get("fixture", Some(3)).await.unwrap(), None);
    }

    #[tokio::test]
    async fn native_registry_unread_is_not_unknown_and_reloads_versioned_data() {
        let root = boss_testing::scratch_dir("native-registry");
        let path = root.join("clients.toml");
        let reader = FileClientRegistry::new(&path);
        assert!(reader.get("fixture", None).await.is_err());
        std::fs::write(&path, DECLARATION).unwrap();
        assert_eq!(
            reader.get("fixture", None).await.unwrap().unwrap().version,
            2
        );
        assert_eq!(reader.get("unknown", None).await.unwrap(), None);
        std::fs::write(&path, "malformed [").unwrap();
        assert!(
            reader.get("unknown", None).await.is_err(),
            "an invalid document is not an unknown client"
        );
        std::fs::write(&path, DECLARATION).unwrap();
        assert_eq!(
            reader
                .get("fixture", Some(1))
                .await
                .unwrap()
                .unwrap()
                .version,
            1
        );
    }

    #[test]
    fn native_client_declarations_refuse_ambiguity_and_invalid_data() {
        assert!(
            ClientDeclarations::parse(DECLARATION).is_ok(),
            "positive control"
        );
        for bad in [
            DECLARATION.replace("format_version = 1", "format_version = 2"),
            DECLARATION.replace("version = 2\nredirect", "version = 1\nredirect"),
            DECLARATION.replace("version = 2\nredirect", "version = 0\nredirect"),
            DECLARATION.replace("fixture-client://new-auth", "not an absolute redirect"),
            DECLARATION.replace(
                "fixture-client://new-auth",
                "fixture-client://auth#fragment",
            ),
            DECLARATION.replace("fixture-client://new-auth", "fixture-client://auth\\n"),
            DECLARATION.replace("display_name = \"Fixture app v2\"", "display_name = \"\""),
            DECLARATION.replace(
                "format_version = 1",
                "format_version = 1\nunrecognized = true",
            ),
            "[[client\nmalformed".into(),
        ] {
            assert!(ClientDeclarations::parse(&bad).is_err(), "{bad}");
        }
    }
}
