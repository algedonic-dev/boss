use boss_core::evidence::{
    EvidenceError, EvidenceStore, GetRefusal, JSON_MIME, PutRefusal, Stored, externalise_json,
    sha256_hex,
};
use boss_jobs::externalise::{Disagreement, judge, judge_for_write};
use serde_json::{Value, json};
use uuid::Uuid;

struct KnownOriginal {
    bytes: &'static [u8],
    id: Uuid,
}

#[async_trait::async_trait]
impl EvidenceStore for KnownOriginal {
    async fn put(&self, bytes: &[u8], mime: &str) -> Result<Stored, PutRefusal> {
        assert_eq!(bytes, self.bytes);
        assert_eq!(mime, JSON_MIME);
        Ok(Stored {
            file_id: self.id,
            sha256: sha256_hex(self.bytes),
            size_bytes: self.bytes.len() as u64,
        })
    }

    async fn get(&self, id: Uuid) -> Result<Vec<u8>, GetRefusal> {
        assert_eq!(id, self.id);
        Ok(self.bytes.to_vec())
    }
}

#[tokio::test]
async fn the_evidence_writer_and_job_judges_agree_on_exact_json_v1_bytes() {
    // Keep literal input, ordering and escaping independent of serde's own output.
    let original: Value =
        serde_json::from_str(r#"{"z":[3,{"b":null,"a":true}],"a":"café\r\n\"\\","n":-12.5}"#)
            .unwrap();
    let expected = r#"{"a":"café\r\n\"\\","n":-12.5,"z":[3,{"a":true,"b":null}]}"#.as_bytes();
    let store = KnownOriginal {
        bytes: expected,
        id: Uuid::new_v4(),
    };
    let reference = externalise_json(&store, &original).await.unwrap();
    assert_eq!(reference.file_id, store.id);

    let mut equivalent_bytes = expected.to_vec();
    equivalent_bytes.push(b'\n');
    assert_eq!(
        serde_json::from_slice::<Value>(&equivalent_bytes).unwrap(),
        original
    );

    let before = json!({"receipt": original, "kept": true});
    let after = json!({"receipt": reference.to_value(), "kept": true});
    let moved = vec!["receipt".to_owned()];
    assert_eq!(
        judge_for_write(&Value::Null, &before, &after, &moved),
        Ok(())
    );
    assert_eq!(judge(&before, &after, &moved), Ok(()));

    let mut different_reference = reference;
    different_reference.sha256 = sha256_hex(&equivalent_bytes);
    different_reference.size_bytes = equivalent_bytes.len() as u64;
    let alternate = json!({"receipt": different_reference.to_value(), "kept": true});
    for result in [
        judge_for_write(&Value::Null, &before, &alternate, &moved),
        judge(&before, &alternate, &moved),
    ] {
        assert!(matches!(
            result,
            Err(Disagreement::Mismatch {
                key,
                error: EvidenceError::Mismatch { .. },
            }) if key == "receipt"
        ));
    }
}
