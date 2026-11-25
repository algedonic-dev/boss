//! The CLI's [`EvidenceStore`]: the file store, reached the way `boss
//! attach` reaches it (backlog 4f8783fb, design 6ab85352 car 2).
//!
//! WHY. A packet whose row nears the 983,040-byte event bound takes no
//! more writes (car 1 refuses row-growing writes at 75% of it), and on
//! packet 6cd6c935 the bulk was single evidence values of up to 146,766
//! bytes. The decision keeps each such value WHOLE in the file store and
//! puts a verified `{"$evidence": …}` reference in the row — written by
//! the writer, never by the server, so the jobs service gains no
//! file-store dependency. This is the writer's half for every CLI door:
//! the store is the content service on the machine door, each original is
//! attached to the packet it is evidence on (so it is found beside the
//! packet, like any attachment), and every upload goes through
//! [`crate::attach::attach_at`], which already refuses a switched-off
//! store, a target it did not name, and bytes that do not read back.
//! `boss_core::evidence` then reads them back once more against the
//! reference it is about to hand out.

use async_trait::async_trait;
use boss_core::evidence::{EvidenceStore, JSON_MIME, PutRefusal, Stored};
use std::io::Write;
use uuid::Uuid;

use crate::identity;

pub(crate) struct FileStore<'a> {
    http: &'a crate::machine_http::MachineClient,
    content_base: String,
    signature: identity::Signature,
    /// The packet every original is attached to.
    packet: String,
}

impl<'a> FileStore<'a> {
    pub(crate) fn new(
        http: &'a crate::machine_http::MachineClient,
        content_base: &str,
        signature: identity::Signature,
        packet: &str,
    ) -> Self {
        Self {
            http,
            content_base: content_base.trim_end_matches('/').to_string(),
            signature,
            packet: packet.to_string(),
        }
    }
}

#[async_trait]
impl EvidenceStore for FileStore<'_> {
    async fn put(&self, bytes: &[u8], mime: &str) -> Result<Stored, PutRefusal> {
        let refused = |said: String| PutRefusal::Refused(said);
        // `Part::file` names the part's mime from the extension.
        let suffix = if mime == JSON_MIME { ".json" } else { ".bin" };
        let mut file = tempfile::Builder::new()
            .prefix("evidence-")
            .suffix(suffix)
            .tempfile()
            .map_err(|e| refused(format!("staging the original: {e}")))?;
        file.write_all(bytes)
            .and_then(|()| file.flush())
            .map_err(|e| refused(format!("staging the original: {e}")))?;
        let short = self.packet.get(..8).unwrap_or(&self.packet);
        let attached = crate::attach::attach_at(
            self.http,
            &self.content_base,
            &crate::attach::Target {
                kind: "job",
                id: self.packet.clone(),
                label: format!("packet {short}"),
            },
            file.path(),
            self.signature.clone(),
        )
        .await
        .map_err(|e| {
            // The one refusal told apart from the rest, by type: the
            // store's 409 for these very bytes held under another
            // attachment (review 17c64e1a B1). Every other refusal, a
            // 409 of any other shape included, refuses as before.
            match e.downcast_ref::<crate::attach::HeldElsewhere>() {
                Some(held) => PutRefusal::HeldElsewhere(format!(
                    "sha256 {}: {held}; it could not also be attached to packet {short}",
                    held.sha256
                )),
                None => refused(format!("{e:#}")),
            }
        })?;
        let file_id = Uuid::parse_str(&attached.file_id).map_err(|e| {
            refused(format!(
                "the store named file {:?}, not a uuid: {e}",
                attached.file_id
            ))
        })?;
        Ok(Stored {
            file_id,
            sha256: attached.sha256,
            size_bytes: attached.size_bytes,
        })
    }

    async fn get(&self, file_id: Uuid) -> Result<Vec<u8>, String> {
        let signer = identity::apply(self.signature.clone()).map_err(|e| format!("{e:#}"))?;
        let url = format!("{}/api/files/{file_id}", self.content_base);
        let mut response = self
            .http
            .get(&url)
            .header("x-boss-user", identity::header(&signer))
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e:#}"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("GET {url} -> {status}"));
        }
        // Bounded by what the store can hold: a reference's own count is
        // checked by the caller, and no answer may exhaust memory first.
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("GET {url}: reading the body: {e:#}"))?
        {
            if bytes.len() as u64 + chunk.len() as u64 > crate::attach::largest_file() {
                return Err(format!(
                    "GET {url} served more than the {} bytes the store can hold",
                    crate::attach::largest_file()
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::evidence::{EvidenceRef, externalise_large_values, resolve};
    use serde_json::{Value, json};

    const PACKET: &str = "6cd6c935-30b9-4f74-a776-40c22860c3f8";

    /// The specimen's largest value: 146,766 bytes of one prose string.
    fn receipt() -> Value {
        json!({"diagnostic": "é — original receipt line\r\n".repeat(5_500)})
    }

    #[tokio::test]
    async fn a_large_value_is_attached_to_its_packet_read_back_and_referenced() {
        let http = crate::sor_client::machine_client().unwrap();
        let base = crate::attach::tests::store().await;
        let store = FileStore::new(
            &http,
            &base,
            identity::Signature::As("agent-test".into()),
            PACKET,
        );
        let object = json!({"note": "short", "receipt": receipt()});
        let out = externalise_large_values(&store, object.as_object().unwrap())
            .await
            .unwrap();
        let sent = out.object;
        assert_eq!(out.by_reference.len(), 1);
        assert_eq!(out.by_reference[0].0, "receipt");
        assert!(out.kept_inline.is_empty());
        assert_eq!(sent["note"], json!("short"));
        let reference = EvidenceRef::from_value(&sent["receipt"]).unwrap().unwrap();
        // The original, whole, through the real files router.
        assert_eq!(resolve(&store, &sent["receipt"]).await.unwrap(), receipt());
        // Attached to the packet it is evidence on.
        let listed: Value = http
            .get(format!(
                "{base}/api/files?target_kind=job&target_id={PACKET}"
            ))
            .header("x-boss-user", identity::header("agent-test"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            listed.to_string().contains(&reference.file_id.to_string()),
            "{listed}"
        );
    }

    #[tokio::test]
    async fn a_switched_off_store_is_refused_by_name_and_returns_no_object() {
        let router = axum::Router::new().route(
            "/api/files",
            axum::routing::post(|_: axum::body::Bytes| async {
                axum::Json(json!({"kind": "unconfigured"}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = crate::sor_client::machine_client().unwrap();
        let store = FileStore::new(
            &http,
            &base,
            identity::Signature::As("agent-test".into()),
            PACKET,
        );
        let object = json!({"receipt": receipt()});
        let err = externalise_large_values(&store, object.as_object().unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("\"receipt\""), "{err}");
        assert!(err.contains("not switched on"), "{err}");
    }

    /// Review 17c64e1a B1, told apart PRECISELY: only the store's 409
    /// for these very bytes held elsewhere keeps a value inline. A 409
    /// of any other shape — here, the same words about OTHER bytes —
    /// refuses as before.
    #[tokio::test]
    async fn a_conflict_that_is_not_these_bytes_held_elsewhere_still_refuses() {
        let other = boss_content::files::http::held_elsewhere_refusal(&"0".repeat(64));
        let router = axum::Router::new().route(
            "/api/files",
            axum::routing::post(move |_: axum::body::Bytes| async move {
                (axum::http::StatusCode::CONFLICT, format!("{other} held"))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = crate::sor_client::machine_client().unwrap();
        let store = FileStore::new(
            &http,
            &base,
            identity::Signature::As("agent-test".into()),
            PACKET,
        );
        let object = json!({"receipt": receipt()});
        let err = externalise_large_values(&store, object.as_object().unwrap())
            .await
            .unwrap_err();
        let boss_core::evidence::EvidenceError::AtKey { error, .. } = &err else {
            panic!("expected a refusal at the key, got {err}");
        };
        assert!(
            matches!(**error, boss_core::evidence::EvidenceError::StoreRefused(_)),
            "{err}"
        );
        assert!(err.to_string().contains("409"), "{err}");
    }

    #[tokio::test]
    async fn an_unnamed_writer_is_refused_before_the_socket() {
        let http = crate::sor_client::machine_client().unwrap();
        let store = FileStore::new(
            &http,
            "http://127.0.0.1:9",
            identity::Signature::Refused("name yourself first".into()),
            PACKET,
        );
        let PutRefusal::Refused(err) = store.put(b"{}", JSON_MIME).await.unwrap_err() else {
            panic!("an unnamed writer is a refusal, not a value held elsewhere");
        };
        assert!(err.contains("name yourself first"), "{err}");
        let err = store.get(Uuid::nil()).await.unwrap_err();
        assert!(err.contains("name yourself first"), "{err}");
    }
}
