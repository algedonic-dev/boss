//! The gate requests already accepted and waiting for capacity, read so
//! the host a new request is bound to counts them (backlog 7fe00359).
//!
//! A request carries its node in its retained bytes and nowhere else on
//! the packet, so the node is read there. The cost, only when more than
//! one host is offered: the open gate-runs (one page of 50 as a rule) and
//! one file of about 6 KB for each request still waiting.
//!
//! EVERY ERROR HERE MEANS UNREAD, never "nobody waits": the caller then
//! chooses on the running gates alone. Part of a line is not returned.

use super::{Doors, LaunchIntent, launch_target_refusal, model, request_bytes, supervisor};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

/// How long each half of the read may take. A silent service is an unread
/// line, not a held gate.
const READ_LIMIT: Duration = Duration::from_secs(30);
/// How many requests' bytes are read at once.
const READS_AT_ONCE: usize = 8;

/// Every open gate-run. `packet` is the control: it is the open gate-run
/// being submitted, so a list without it is a denied or wrong read that
/// answered, not an empty line.
pub(super) async fn open_gate_runs(doors: &Doors<'_>, packet: &str) -> Result<Vec<Value>> {
    let mut report = supervisor::Report::default();
    let rows = tokio::time::timeout(
        READ_LIMIT,
        supervisor::pages(doors, "kind=gate-run&status=open", &mut report),
    )
    .await
    .context("the open gate-runs were not answered in time")??;
    ensure!(
        rows.iter().any(|row| row["id"] == packet),
        "the open gate-runs do not list this request's own packet {packet}"
    );
    Ok(rows)
}

/// The requests of `open` that wait for capacity in `namespace`, as the
/// Jobs they will make. `shown` is every gate-run the native census
/// already counts.
pub(super) async fn waiting(
    doors: &Doors<'_>,
    namespace: &str,
    packet: &str,
    open: &[Value],
    shown: &HashSet<&str>,
) -> Result<Vec<Value>> {
    let intents = unlaunched(open, shown, namespace, packet)?;
    let read = async {
        let mut requests = Vec::new();
        for some in intents.chunks(READS_AT_ONCE) {
            let reads = some.iter().map(|intent| request(doors, intent));
            requests.extend(futures::future::try_join_all(reads).await?);
        }
        Ok(requests)
    };
    tokio::time::timeout(READ_LIMIT, read)
        .await
        .context("the waiting requests were not answered in time")?
}

async fn request(doors: &Doors<'_>, intent: &LaunchIntent) -> Result<Value> {
    let bytes = request_bytes(doors, intent)
        .await
        .with_context(|| format!("the request of gate-run {}", intent.packet))?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// PURE: the accepted requests of `open` the census does not already show.
/// One it shows is counted there, and its packet says it launched only
/// once the launch is recorded: counted here too, it would be two loads.
/// One whose guarded negative claim is recorded never launches, so it is
/// no load on its host either (a moved request, design ba7d80d1).
fn unlaunched(
    open: &[Value],
    shown: &HashSet<&str>,
    namespace: &str,
    packet: &str,
) -> Result<Vec<LaunchIntent>> {
    let mut found = Vec::new();
    for row in open {
        let id = row["id"].as_str().context("a gate-run has no id")?;
        let metadata = row
            .get("metadata")
            .with_context(|| format!("gate-run {id} has no metadata"))?;
        if id == packet
            || shown.contains(id)
            || !model::waiting_for_native(metadata)
            || metadata.get("gate_orphan_claim").is_some()
            || launch_target_refusal(id, row).is_some()
        {
            continue;
        }
        let submission = model::submission(metadata)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("gate-run {id}"))?
            .with_context(|| format!("gate-run {id} lost its submission"))?;
        if submission.intent.namespace == namespace {
            found.push(submission.intent);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, routing::get};
    use serde_json::json;

    const A: &str = "a0000000-0000-4000-8000-000000000001";
    const OWN: &str = "a0000000-0000-4000-8000-0000000000ff";

    /// An accepted request that has not launched.
    fn accepted(id: &str, namespace: &str) -> Value {
        let submission = json!({
            "contract_version": 1, "command": "b0000000-0000-4000-8000-000000000001",
            "submitted_by": "agent-test", "supervisor": "automation:train-conductor",
            "intent": {"contract_version": 1, "packet": id, "namespace": namespace,
                "name": "gate-x", "head": "0".repeat(40), "mode": "--auto",
                "file_id": "f", "sha256": "0".repeat(64), "size_bytes": 1},
            "source": {"branch": "b"},
        });
        json!({"id": id, "status": "open", "metadata": {"gate_submission": submission,
            "_immutable_metadata": {"gate_submission": submission}}})
    }

    fn found(open: &[Value], shown: &[&str]) -> Vec<String> {
        unlaunched(open, &shown.iter().copied().collect(), "boss-dev", OWN)
            .unwrap()
            .into_iter()
            .map(|intent| intent.packet)
            .collect()
    }

    /// A REQUEST IS ONE LOAD, NOT TWO (backlog 7fe00359): one the native
    /// census already shows is counted there.
    #[test]
    fn a_request_the_census_already_shows_is_not_counted_again() {
        let open = [accepted(A, "boss-dev")];
        assert_eq!(found(&open, &[]), [A]);
        assert_eq!(found(&open, &[OWN]), [A]);
        assert!(found(&open, &[OWN, A]).is_empty());
    }

    /// Only a request waiting here counts: not the one being submitted,
    /// another namespace's, a closed one, one whose guarded claim says it
    /// never launches, or a gate-run never submitted.
    /// A submission that cannot be read is an error, never zero.
    #[test]
    fn only_a_request_waiting_in_this_namespace_counts() {
        let mut closed = accepted(A, "boss-dev");
        closed["status"] = json!("closed");
        let mut moved = accepted(A, "boss-dev");
        moved["metadata"]["gate_orphan_claim"] = json!({"packet": A});
        for other in [
            accepted(OWN, "boss-dev"),
            accepted(A, "elsewhere"),
            closed,
            moved,
            json!({"id": A, "status": "open", "metadata": {"branch": "b"}}),
        ] {
            assert!(
                found(std::slice::from_ref(&other), &[]).is_empty(),
                "{other}"
            );
        }
        let mut unbound = accepted(A, "boss-dev");
        unbound["metadata"]["_immutable_metadata"] = json!({});
        let error = unlaunched(&[unbound], &HashSet::new(), "boss-dev", OWN).unwrap_err();
        assert!(format!("{error:#}").contains(A), "{error:#}");
    }

    /// An answer that is not the line is an error: a list without the
    /// packet being submitted, and a waiting request whose bytes the file
    /// store does not give.
    #[tokio::test]
    async fn a_line_that_cannot_be_read_is_an_error_not_an_empty_line() {
        let listed = accepted(A, "boss-dev");
        let app = Router::new()
            .route(
                "/api/jobs",
                get(|| async move { Json(json!({"total": 1, "data": [listed]})) }),
            )
            .route(
                "/api/files/{id}",
                get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = Doors {
            http: &http,
            jobs_base: base.clone(),
            content_base: base,
            caller: None,
            native_args: vec![],
            create_program: None,
        };
        let error = open_gate_runs(&doors, OWN).await.unwrap_err();
        assert!(format!("{error:#}").contains(OWN), "{error:#}");
        let open = open_gate_runs(&doors, A).await.unwrap();
        let error = waiting(&doors, "boss-dev", OWN, &open, &HashSet::new())
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains(A), "{error:#}");
    }
}
