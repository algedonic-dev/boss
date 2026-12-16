//! Wire vocabulary of the rotate-a-credential verify step.

use boss_dispatcher::rules::handler::HandlerError;

// The workflow equality test must see every variant, including the
// accepted browser and log evidence that broker handlers do not emit.
macro_rules! verify_methods {
    ($($variant:ident => $label:literal),+ $(,)?) => {
        #[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
        pub(super) enum VerifyMethod {
            $(#[serde(rename = $label)] $variant),+
        }

        impl VerifyMethod {
            #[cfg(test)]
            pub(super) const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub(super) const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $label),+
                }
            }
        }
    };
}

verify_methods! {
    Browser => "browser",
    Api => "api",
    Log => "log",
    RegistryPush => "registry-push",
}

pub(super) fn verify_fields(verified: String, method: VerifyMethod) -> [(&'static str, String); 2] {
    [("verified", verified), ("method", method.as_str().into())]
}

#[derive(serde::Serialize)]
struct VerificationEvent {
    method: VerifyMethod,
    #[serde(flatten)]
    evidence: serde_json::Value,
}

pub(super) fn verification_event(
    method: VerifyMethod,
    evidence: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!(VerificationEvent { method, evidence })
}

/// The packet metadata key a rotate handler sets once its
/// `credential.verified` event has landed (backlog f82a6534). The
/// verify step cannot say so alone: it flips after the event, and a
/// flip the jobs API refuses leaves it open, so a guard on the step
/// proved and recorded again on every redelivery — one rotation
/// recorded sixteen (review 16374d06). The mark lands right after the
/// event, so a mark that fails to land costs one duplicate, not one per
/// redelivery.
pub(super) const VERIFIED_RECORDED_KEY: &str = "verified_recorded";

/// Whether this packet's `credential.verified` is already on the log:
/// its verify step is completed (a step lands after its event), or the
/// packet carries [`VERIFIED_RECORDED_KEY`].
pub(super) fn verified_recorded(
    verify_done: bool,
    packet: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    verify_done
        || packet
            .get(VERIFIED_RECORDED_KEY)
            .is_some_and(|v| !v.is_null())
}

/// Mark packet `job_id` as holding its `credential.verified`, through
/// the job merge door. A failure says the event already landed.
pub(super) async fn mark_verified_recorded(
    client: &boss_core::machine_token::Client,
    jobs: &str,
    job_id: &str,
    method: VerifyMethod,
    rule_name: &str,
) -> Result<(), HandlerError> {
    let url = format!("{jobs}/api/jobs/{job_id}/metadata");
    let body = serde_json::json!({ VERIFIED_RECORDED_KEY: { "method": method } });
    super::common::write_json(client, reqwest::Method::PATCH, &url, &body, rule_name)
        .await
        .map_err(|e| {
            let landed = format!(
                "credential.verified is recorded for packet {job_id}, but marking it on the \
                 packet failed, so a redelivery records it once more: "
            );
            match e {
                HandlerError::Permanent(m) => HandlerError::Permanent(landed + &m),
                HandlerError::Downstream(m) => HandlerError::Downstream(landed + &m),
                other => other,
            }
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn rotate_handlers_leave_the_method_key_to_the_typed_writers() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/handlers");
        let mut handlers_read = 0;
        let mut direct_keys = Vec::new();
        for entry in std::fs::read_dir(dir).expect("handler sources") {
            let path = entry.expect("handler source").path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !name.starts_with("credential_rotate_") || !name.ends_with(".rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("rotation handler source");
            handlers_read += 1;
            // Handlers put their test module last. Test assertions can
            // name the wire key when checking captured payloads.
            let (handler, _) = source
                .split_once("\n#[cfg(test)]\nmod tests")
                .unwrap_or((&source, ""));
            for (index, line) in handler.lines().enumerate() {
                if line.contains(r#""method""#) {
                    direct_keys.push(format!("{name}:{}", index + 1));
                }
            }
        }
        assert!(handlers_read > 0, "no credential rotation handlers found");
        direct_keys.sort();
        assert!(
            direct_keys.is_empty(),
            "the verification helpers own the method key, found it in {direct_keys:?}"
        );
    }
}
