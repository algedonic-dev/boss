use super::{Outcome, Shell};
use crate::door_env::NoTokenInReach;
use crate::probe_reader::{self, Guard, ReadTiming};
use boss_jobs::probe::{KEY_SAMPLE_ROWS, SOR_READER, record_kinds_read, unproduced_keys};
use serde_json::{Value, json};
use std::io::Read;
use std::path::Path;
use std::process::Stdio;

fn sample_keys(
    probe: &str,
    reads: &[ReadTiming],
    mut read: impl FnMut(&str) -> Option<Value>,
) -> Option<Value> {
    let kinds = record_kinds_read(probe);
    if kinds.is_empty() {
        return None;
    }
    let samples: Vec<_> = kinds
        .iter()
        .filter(|kind| {
            reads.iter().any(|entry| {
                entry.status == Some(200)
                    && entry.path.strip_prefix("/api/jobs?").is_some_and(|query| {
                        query
                            .split('&')
                            .any(|arg| arg.strip_prefix("kind=") == Some(kind.as_str()))
                    })
            })
        })
        .filter_map(|kind| {
            let path =
                format!("/api/jobs?kind={kind}&order=newest&limit={KEY_SAMPLE_ROWS}&full=true");
            let body = read(&path)?;
            let rows = body.get("data")?.as_array()?;
            rows.iter()
                .all(|row| row.get("kind").and_then(Value::as_str) == Some(kind.as_str()))
                .then_some((kind.as_str(), body))
        })
        .collect();
    let readable: Vec<_> = samples.iter().map(|(kind, body)| (*kind, body)).collect();
    Some(json!(unproduced_keys(probe, &readable)))
}

/// Use the already-open reader socket and the same account and token
/// boundary as the completed attempt. A closed or refused door, truncated
/// response, wrong-kind page or empty list is unread. Sample bodies are
/// consumed in memory and never copied to the recorded attempt.
pub(super) fn for_attempt(
    probe: &str,
    outcome: &Outcome,
    shell: &Shell,
    reader: Option<&Guard>,
    no_token: &NoTokenInReach,
) -> Option<Value> {
    let reads = outcome
        .timing
        .as_ref()
        .map_or(&[][..], |t| t.reads.as_slice());
    sample_keys(probe, reads, |path| {
        read_sample(path, shell, reader?.socket(), no_token)
    })
}

fn read_sample(
    path: &str,
    shell: &Shell,
    socket: &Path,
    no_token: &NoTokenInReach,
) -> Option<Value> {
    const MAX_SAMPLE_BYTES: usize = 2 * 1024 * 1024;
    const SAMPLE_TIMEOUT_SECS: u64 = 3;
    // Run the same reader beside its route table, without a shell
    // interpreting the path or a fallback to another program on PATH.
    let program = shell.path_prefix.as_ref()?.join(SOR_READER);
    let mut argv = shell.command_prefix(super::running_as_root(), Some(SAMPLE_TIMEOUT_SECS));
    argv.extend([program.to_str()?.to_owned(), path.to_owned()]);
    let mut command = shell.command(&argv);
    command
        .env_remove(probe_reader::CREDENTIAL_ENV)
        .env(probe_reader::DOOR_ENV, socket);
    no_token.token_only(&mut command);
    let mut child = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut body = Vec::new();
    let received = child.stdout.take().map(|stream| {
        stream
            .take((MAX_SAMPLE_BYTES + 1) as u64)
            .read_to_end(&mut body)
    });
    let exit = child.wait().ok()?;
    if !matches!(received, Some(Ok(_))) || !exit.success() || body.len() > MAX_SAMPLE_BYTES {
        return None;
    }
    serde_json::from_slice(&body).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unattended_key_samples_only_read_observed_kinds_and_keep_fresh_empty_and_unread_distinct() {
        let path = "/api/jobs?kind=maintenance-forge-converge&limit=40";
        let probe = format!("boss-sor-read '{path}' | jq '.data[].metadata.exit_status'");
        let observed = ReadTiming {
            path: path.into(),
            ms: 2,
            status: Some(200),
        };
        let only_query = |requested: &str| {
            assert_eq!(
                requested,
                "/api/jobs?kind=maintenance-forge-converge&order=newest&limit=40&full=true"
            );
        };
        let unread = json!([{"kind": "maintenance-forge-converge", "key": null, "sampled": 0}]);
        assert_eq!(
            sample_keys("git show HEAD:README.md", &[], |_| panic!("unchecked")),
            None
        );
        assert_eq!(
            sample_keys(&probe, &[], |_| panic!("unobserved")),
            Some(unread.clone())
        );
        let check = |body: Value| {
            sample_keys(&probe, std::slice::from_ref(&observed), |path| {
                only_query(path);
                Some(body.clone())
            })
        };
        assert_eq!(
            check(
                json!({"data": [{"kind":"maintenance-forge-converge", "metadata":{"result": "ok"}}]})
            ),
            Some(
                json!([{"kind": "maintenance-forge-converge", "key": "exit_status", "sampled": 1}])
            )
        );
        assert_eq!(
            check(
                json!({"data": [{"kind":"maintenance-forge-converge", "metadata":{"exit_status": null}}]})
            ),
            Some(json!([]))
        );
        assert_eq!(
            check(json!({"data": [{"kind":"wrong-kind"}]})),
            Some(unread.clone())
        );
        assert_eq!(check(json!({"data": []})), Some(unread.clone()));
        assert_eq!(sample_keys(&probe, &[observed], |_| None), Some(unread));
    }
}
