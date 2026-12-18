//! Metadata reader port and bounded retention of its observed HTTP response.
use async_trait::async_trait;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CacheError {
    InvalidBinding,
    StaleReplacement(ReplacementRefusal),
    Unavailable,
    Conflict,
    Quarantined,
}

/// Fixed diagnostic codes only: no provider bytes, claims or private
/// response text can travel in a replacement refusal (34f6b449).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ReplacementRefusal {
    IdTokenUnchanged,
    AccessTokenUnchanged,
    RefreshTokenUnchanged,
    IdTokenIssuedBeforeRefresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    Job,
    Pod,
    Workspace,
    ControllerAccount,
    CollectorAccount,
    StoppedJob,
    StoppedPod,
}
#[async_trait]
pub trait Metadata: Send + Sync {
    async fn run(&self, run: uuid::Uuid) -> Result<Value, CacheError>;
    async fn credential(&self, id: &str) -> Result<Value, CacheError>;
    async fn native(&self, resource: Resource, name: &str) -> Result<Value, CacheError>;
    async fn observe(&self, query: Query) -> Observation {
        let result = match query {
            Query::Run(run) => self.run(run).await,
            Query::Credential(id) => self.credential(&id).await,
            Query::Native(resource, name) => self.native(resource, &name).await,
        };
        Observation {
            original: json!({"kind":"port-result","result":result}),
            result,
        }
    }
}
pub enum Query {
    Run(uuid::Uuid),
    Credential(String),
    Native(Resource, String),
}
/// No Debug or public serialization: full response originals belong only to
/// the broker's private descriptor archive, not metadata IPC diagnostics.
#[derive(Clone)]
pub struct Observation {
    pub result: Result<Value, CacheError>,
    pub(crate) original: Value,
}
impl Observation {
    pub fn not_requested(error: CacheError) -> Self {
        Self {
            result: Err(error),
            original: json!({"kind":"not-requested","error":error}),
        }
    }

    pub fn check_absence(&mut self, name: &str, plural: &str) {
        self.result = judge_absence(&self.original, name, plural);
    }
}

pub async fn observe_response(result: anyhow::Result<reqwest::Response>) -> Observation {
    use base64::Engine;
    let mut response = match result {
        Ok(response) => response,
        Err(error) => {
            return Observation {
                result: Err(CacheError::Unavailable),
                original: json!({"kind":"http","status":null,"headers":[],"body_base64":"","complete":false,"error":error.to_string()}),
            };
        }
    };
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            json!({"name":name.as_str(),
                "value_base64":base64::engine::general_purpose::STANDARD.encode(value.as_bytes())})
        })
        .collect::<Vec<_>>();
    let mut bytes = Vec::new();
    let mut complete = false;
    let mut error = None;
    loop {
        match response.chunk().await {
            Ok(None) => {
                complete = true;
                break;
            }
            Err(failure) => {
                error = Some(failure.to_string());
                break;
            }
            Ok(Some(chunk)) => {
                let remaining = 256 * 1024 - bytes.len();
                if chunk.len() > remaining {
                    bytes.extend_from_slice(&chunk[..remaining]);
                    error = Some("native_body_bound_exceeded".into());
                    break;
                }
                bytes.extend_from_slice(&chunk);
            }
        }
    }
    let result = if status == reqwest::StatusCode::OK && complete {
        serde_json::from_slice(&bytes).map_err(|_| CacheError::InvalidBinding)
    } else {
        Err(CacheError::Unavailable)
    };
    Observation {
        result,
        original: json!({"kind":"http","status":status.as_u16(),"headers":headers,"body_base64":base64::engine::general_purpose::STANDARD.encode(&bytes),"complete":complete,"error":error}),
    }
}

pub(crate) fn judge_absence(
    observed: &Value,
    name: &str,
    plural: &str,
) -> Result<Value, CacheError> {
    use base64::Engine;
    if observed["status"].as_u64() != Some(404) || observed["complete"] != true {
        return Err(CacheError::Unavailable);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(
            observed["body_base64"]
                .as_str()
                .ok_or(CacheError::Unavailable)?,
        )
        .map_err(|_| CacheError::Unavailable)?;
    let original: Value = serde_json::from_slice(&bytes).map_err(|_| CacheError::Unavailable)?;
    if original["apiVersion"] != "v1"
        || original["kind"] != "Status"
        || original["reason"] != "NotFound"
        || original["code"].as_u64() != Some(404)
        || original["details"]["name"] != name
        || original["details"]["kind"] != plural
    {
        return Err(CacheError::InvalidBinding);
    }
    Ok(original)
}
