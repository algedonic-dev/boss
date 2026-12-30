//! Read authored workflow changes from the exact candidate pair that the
//! gate resolved. This diagnostic supplies source evidence for design
//! 52b65a31. Publication and station-registry validation happen separately.

use std::fmt;
use std::path::Path;
use std::process::Command;

use boss_jobs::protocol_scope::{AUTHORED_PLATFORM_DIFF, MAX_OBSERVATION_BYTES};
use boss_jobs::seed_loader::{
    AuthoredWorkflowChange, AuthoredWorkflowScopeError, AuthoredWorkflowVersion,
    platform_workflow_scope,
};
use serde_json::{Value, json};

const DIR: &str = "infra/platform/workflows";
const MAX_CHANGES: usize = 64;
const MAX_BLOB_BYTES: usize = 1024 * 1024;

/// One spelling, shared with the auto-park handler that locates it from
/// the car (`boss_jobs::protocol_scope`, backlog b141b8e4).
pub(super) const OBSERVATION_KEY: &str = boss_jobs::protocol_scope::OBSERVATION;

#[derive(Debug)]
pub(super) enum ReadFailure {
    InvalidObjectId,
    GitUnavailable,
    InvalidGitResponse,
    DeclarationCountExceeded,
    BlobBytesExceeded,
    NonRegularFile,
    DeclarationNotUtf8,
    StagedDeclaration,
    InvalidDeclaration(AuthoredWorkflowScopeError),
}

impl ReadFailure {
    // This code is frozen into the submission. Keep it independent of Git
    // diagnostics, candidate paths, and text emitted by the declaration parser.
    fn reason(&self) -> &'static str {
        match self {
            Self::InvalidObjectId => "invalid-frozen-object-id",
            Self::GitUnavailable => "frozen-declarations-unreadable",
            Self::InvalidGitResponse => "frozen-git-response-invalid",
            Self::DeclarationCountExceeded => "declaration-count-exceeded",
            Self::BlobBytesExceeded => "declaration-blob-bytes-exceeded",
            Self::NonRegularFile => "declaration-not-regular-file",
            Self::DeclarationNotUtf8 => "declaration-not-utf8",
            Self::StagedDeclaration => "declaration-staged",
            Self::InvalidDeclaration(AuthoredWorkflowScopeError::KindMismatch(_)) => {
                "declaration-kind-mismatch"
            }
            Self::InvalidDeclaration(AuthoredWorkflowScopeError::InvalidOwner(_)) => {
                "declaration-owner-invalid"
            }
            Self::InvalidDeclaration(AuthoredWorkflowScopeError::InvalidPath(_)) => {
                "declaration-path-invalid"
            }
            Self::InvalidDeclaration(AuthoredWorkflowScopeError::NoChange) => {
                "declaration-unchanged"
            }
            Self::InvalidDeclaration(AuthoredWorkflowScopeError::InvalidDeclaration(_)) => {
                "declaration-invalid"
            }
        }
    }
}

impl fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}

/// Freeze the declaration read with the submission. It records authored
/// facts only. Published protocol identity, station ownership and proof
/// qualification all require separate validation (design 52b65a31).
pub(super) fn record_observation(
    base: &str,
    head: &str,
    result: Result<Vec<AuthoredWorkflowChange>, ReadFailure>,
) -> Value {
    let envelope = json!({
        "version": 1,
        "basis": AUTHORED_PLATFORM_DIFF,
        "base": is_object_id(base).then_some(base),
        "head": is_object_id(head).then_some(head),
    });
    let unknown = |reason: &str| {
        let mut observation = envelope.clone();
        observation["state"] = json!("unknown");
        observation["reason"] = json!(reason);
        observation
    };
    let changes = match result {
        Err(failure) => return unknown(failure.reason()),
        Ok(changes) if changes.is_empty() => return unknown("no-platform-declaration-changes"),
        Ok(changes) => changes,
    };
    let side = |declaration: AuthoredWorkflowVersion| {
        json!({
            "path": declaration.path,
            "kind": declaration.kind,
            "owner": declaration.owner,
            "content_sha256": declaration.content_sha256,
        })
    };
    let mut observation = envelope.clone();
    observation["state"] = json!("observed");
    observation["changes"] = Value::Array(
        changes
            .into_iter()
            .map(|change| {
                json!({"before": change.before.map(side), "after": change.after.map(side)})
            })
            .collect(),
    );
    if serde_json::to_vec(&observation).is_ok_and(|bytes| bytes.len() <= MAX_OBSERVATION_BYTES) {
        observation
    } else {
        unknown("observation-bytes-exceeded")
    }
}

fn is_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git_bytes(repo: &Path, args: &[&str]) -> Result<Vec<u8>, ReadFailure> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(args)
        .output()
        .map_err(|_| ReadFailure::GitUnavailable)?;
    if !output.status.success() {
        return Err(ReadFailure::GitUnavailable);
    }
    Ok(output.stdout)
}

fn read_blob(repo: &Path, mode: &str, oid: &str) -> Result<Option<String>, ReadFailure> {
    if !is_object_id(oid) {
        return Err(ReadFailure::InvalidGitResponse);
    }
    if mode == "000000" {
        if !oid.bytes().all(|b| b == b'0') {
            return Err(ReadFailure::InvalidGitResponse);
        }
        return Ok(None);
    }
    if !matches!(mode, "100644" | "100755") {
        return Err(ReadFailure::NonRegularFile);
    }
    let size_bytes = git_bytes(repo, &["cat-file", "-s", oid])?;
    let size: usize = std::str::from_utf8(&size_bytes)
        .map_err(|_| ReadFailure::InvalidGitResponse)?
        .trim()
        .parse()
        .map_err(|_| ReadFailure::InvalidGitResponse)?;
    if size > MAX_BLOB_BYTES {
        return Err(ReadFailure::BlobBytesExceeded);
    }
    let bytes = git_bytes(repo, &["cat-file", "blob", oid])?;
    if bytes.len() != size {
        return Err(ReadFailure::InvalidGitResponse);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| ReadFailure::DeclarationNotUtf8)
}

/// The path a row under `staged/` takes once it is published. A staged
/// row waits for that act, so it declares no live protocol yet.
fn published_path(path: &str) -> Option<String> {
    path.strip_prefix(DIR)?
        .strip_prefix("/staged/")
        .map(|name| format!("{DIR}/{name}"))
}

/// The diff encodes absence with its zero mode and object ID. A Git error,
/// invalid source, or a non-regular file leaves the entire scope unknown.
/// Move detection is disabled so the old path and new path are both read.
/// A row added or changed under `staged/` is read by the same rules and
/// then leaves the scope unknown as staged, not as invalid (backlog
/// ba3ed82d). A row that only leaves `staged/` changes no live protocol,
/// so publishing one is still observed as the live row it adds.
pub(super) fn read(
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<AuthoredWorkflowChange>, ReadFailure> {
    if !is_object_id(base) || !is_object_id(head) {
        return Err(ReadFailure::InvalidObjectId);
    }
    let output = git_bytes(
        repo,
        &[
            "diff",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
            base,
            head,
            "--",
            DIR,
        ],
    )?;
    let raw = std::str::from_utf8(&output).map_err(|_| ReadFailure::InvalidGitResponse)?;
    if !raw.is_empty() && !raw.ends_with('\0') {
        return Err(ReadFailure::InvalidGitResponse);
    }
    let fields: Vec<_> = raw.split_terminator('\0').collect();
    if !fields.len().is_multiple_of(2) {
        return Err(ReadFailure::InvalidGitResponse);
    }
    let mut changes = Vec::new();
    let mut staged = false;
    for pair in fields.chunks_exact(2) {
        let (header, path) = (pair[0], pair[1]);
        if !path.ends_with(".toml") {
            continue;
        }
        if changes.len() >= MAX_CHANGES {
            return Err(ReadFailure::DeclarationCountExceeded);
        }
        let header: Vec<_> = header
            .strip_prefix(':')
            .ok_or(ReadFailure::InvalidGitResponse)?
            .split_ascii_whitespace()
            .collect();
        let [before_mode, after_mode, before_oid, after_oid, _] = header.as_slice() else {
            return Err(ReadFailure::InvalidGitResponse);
        };
        let before = read_blob(repo, before_mode, before_oid)?;
        let after = read_blob(repo, after_mode, after_oid)?;
        let published = published_path(path);
        let declared = published.as_deref().unwrap_or(path);
        let change = platform_workflow_scope(
            before.as_deref().map(|source| (declared, source)),
            after.as_deref().map(|source| (declared, source)),
        )
        .map_err(ReadFailure::InvalidDeclaration)?;
        if published.is_none() {
            changes.push(change);
        } else {
            staged |= change.after.is_some();
        }
    }
    if staged {
        return Err(ReadFailure::StagedDeclaration);
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn git(repo: &Path, args: &[&str]) -> String {
        let result = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .expect("git runs");
        assert!(result.status.success(), "{args:?}: {:?}", result.stderr);
        String::from_utf8(result.stdout).unwrap().trim().into()
    }

    fn write_workflow(repo: &Path, kind: &str, owner: &str) {
        let declaration = format!(
            r#"[[workflow]]
kind = "{kind}"
label = "{kind}"
category = "platform"
subject_kinds = ["custom"]
metadata = {{ owner = "{owner}" }}
[[workflow.step]]
title = "opened"
kind = "trigger"
ready_when = "true"
[[workflow.step]]
title = "done"
kind = "outcome"
ready_when = "steps.opened.done"
terminal = {{ outcome = "completed" }}
"#
        );
        std::fs::write(repo.join(DIR).join(format!("{kind}.toml")), declaration).unwrap();
    }

    fn commit(repo: &Path, message: &str) -> String {
        git(repo, &["add", "."]);
        git(repo, &["commit", "-qm", message]);
        git(repo, &["rev-parse", "HEAD"])
    }

    #[test]
    fn reads_frozen_git_sides_even_when_the_checkout_is_newer() {
        let repo = boss_testing::scratch::scratch_dir("frozen-workflow-sides");
        git(&repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(DIR)).unwrap();
        write_workflow(&repo, "changed", "engineering");
        write_workflow(&repo, "former", "finance");
        let base = commit(&repo, "base");

        write_workflow(&repo, "changed", "operations");
        std::fs::remove_file(repo.join(DIR).join("former.toml")).unwrap();
        write_workflow(&repo, "successor", "finance");
        let head = commit(&repo, "gate head");
        write_workflow(&repo, "changed", "later");
        commit(&repo, "newer commit");

        let changes = read(&repo, &base, &head).unwrap();
        assert_eq!(changes.len(), 3);
        let before = changes[0].before.as_ref().unwrap();
        let after = changes[0].after.as_ref().unwrap();
        assert_eq!((&*before.kind, &*before.owner), ("changed", "engineering"));
        assert_eq!((&*after.kind, &*after.owner), ("changed", "operations"));
        assert_ne!(before.content_sha256, after.content_sha256);
        assert_eq!(changes[1].before.as_ref().unwrap().kind, "former");
        assert!(changes[1].after.is_none());
        assert!(changes[2].before.is_none());
        assert_eq!(changes[2].after.as_ref().unwrap().kind, "successor");
        assert!(read(&repo, &head, &head).unwrap().is_empty());
    }

    #[test]
    fn unreadable_frozen_scope_is_an_error() {
        let repo = boss_testing::scratch::scratch_dir("unread-frozen-workflow");
        git(&repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(DIR)).unwrap();
        write_workflow(&repo, "changed", "engineering");
        let base = commit(&repo, "base");
        std::fs::write(repo.join(DIR).join("changed.toml"), "[broken").unwrap();
        let head = commit(&repo, "broken declaration");
        assert!(read(&repo, &base, &head).is_err());
        assert!(read(&repo, &base, &"0".repeat(40)).is_err());
    }

    #[test]
    fn records_a_bounded_observation_of_the_frozen_diff_without_judging_scope() {
        let repo = boss_testing::scratch::scratch_dir("frozen-scope-observation");
        git(&repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(DIR)).unwrap();
        write_workflow(&repo, "changed", "engineering");
        let base = commit(&repo, "base");
        write_workflow(&repo, "changed", "operations");
        let head = commit(&repo, "candidate");
        let result = read(&repo, &base, &head);
        let observation = record_observation(&base, &head, result);
        assert_eq!(observation["version"], 1);
        assert_eq!(observation["base"], base);
        assert_eq!(observation["head"], head);
        assert_eq!(observation["state"], "observed");
        assert_eq!(observation["changes"][0]["before"]["owner"], "engineering");
        assert_eq!(observation["changes"][0]["after"]["owner"], "operations");
        assert_eq!(observation["changes"][0]["after"]["kind"], "changed");
        assert_eq!(
            observation["changes"][0]["after"]["path"],
            format!("{DIR}/changed.toml")
        );
        let before_digest = observation["changes"][0]["before"]["content_sha256"]
            .as_str()
            .unwrap();
        let after_digest = observation["changes"][0]["after"]["content_sha256"]
            .as_str()
            .unwrap();
        assert_eq!(after_digest.len(), 64);
        assert_ne!(before_digest, after_digest);
    }

    #[test]
    fn records_unknown_for_no_declarations_or_unread_evidence() {
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        for (result, reason) in [
            (Ok(vec![]), "no-platform-declaration-changes"),
            (
                Err(ReadFailure::GitUnavailable),
                "frozen-declarations-unreadable",
            ),
        ] {
            let observation = record_observation(&base, &head, result);
            assert_eq!(observation["state"], "unknown");
            assert_eq!(observation["reason"], reason);
            assert!(observation.get("changes").is_none());
        }
    }

    fn assert_unknown(repo: &Path, base: &str, head: &str, reason: &str) {
        assert_eq!(
            record_observation(base, head, read(repo, base, head)),
            json!({
                "version": 1,
                "basis": "authored-platform-workflow-diff",
                "base": base,
                "head": head,
                "state": "unknown",
                "reason": reason,
            }),
        );
    }

    #[test]
    fn records_a_distinct_cause_when_the_declaration_count_exceeds_its_bound() {
        let repo = boss_testing::scratch::scratch_dir("frozen-scope-count");
        git(&repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(DIR)).unwrap();
        git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        for index in 0..=MAX_CHANGES {
            write_workflow(&repo, &format!("workflow-{index}"), "engineering");
        }
        let head = commit(&repo, "too many declarations");
        assert_unknown(&repo, &base, &head, "declaration-count-exceeded");
    }

    #[test]
    fn records_a_distinct_cause_when_a_declaration_has_no_owner() {
        let repo = boss_testing::scratch::scratch_dir("frozen-scope-owner");
        git(&repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(DIR)).unwrap();
        write_workflow(&repo, "changed", "engineering");
        let base = commit(&repo, "base");
        let path = repo.join(DIR).join("changed.toml");
        let with_owner = std::fs::read_to_string(&path).unwrap();
        let without_owner = with_owner.replace(
            "metadata = { owner = \"engineering\" }",
            "metadata = { department = \"it\" }",
        );
        std::fs::write(&path, without_owner).unwrap();
        let head = commit(&repo, "legacy declaration");
        assert_unknown(&repo, &base, &head, "declaration-owner-invalid");

        write_workflow(&repo, "changed", " engineering ");
        let head = commit(&repo, "invalid owner station");
        assert_unknown(&repo, &base, &head, "declaration-owner-invalid");
    }

    #[test]
    fn records_why_a_frozen_declaration_could_not_be_read() {
        let repo = boss_testing::scratch::scratch_dir("frozen-scope-read-causes");
        git(&repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(DIR)).unwrap();
        write_workflow(&repo, "changed", "engineering");
        let base = commit(&repo, "base");
        assert_unknown(
            &repo,
            &base,
            &"0".repeat(40),
            "frozen-declarations-unreadable",
        );

        let path = repo.join(DIR).join("changed.toml");
        for (bytes, reason) in [
            (
                vec![b'#'; MAX_BLOB_BYTES + 1],
                "declaration-blob-bytes-exceeded",
            ),
            (vec![0xff], "declaration-not-utf8"),
            (b"[broken".to_vec(), "declaration-invalid"),
        ] {
            std::fs::write(&path, bytes).unwrap();
            let head = commit(&repo, reason);
            assert_unknown(&repo, &base, &head, reason);
        }

        write_workflow(&repo, "wrong-kind", "engineering");
        std::fs::rename(repo.join(DIR).join("wrong-kind.toml"), &path).unwrap();
        let head = commit(&repo, "wrong declaration kind");
        assert_unknown(&repo, &base, &head, "declaration-kind-mismatch");

        #[cfg(unix)]
        {
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink("example.toml", &path).unwrap();
            let head = commit(&repo, "non-regular declaration");
            assert_unknown(&repo, &base, &head, "declaration-not-regular-file");
        }
    }

    #[test]
    fn a_sound_staged_row_reads_as_staged_and_publishing_it_is_observed() {
        let repo = boss_testing::scratch::scratch_dir("frozen-scope-staged");
        git(&repo, &["init", "-q"]);
        let staged = repo.join(DIR).join("staged");
        std::fs::create_dir_all(&staged).unwrap();
        write_workflow(&repo, "live", "engineering");
        let base = commit(&repo, "base");

        write_workflow(&repo, "waiting", "engineering");
        let live_path = repo.join(DIR).join("waiting.toml");
        let staged_path = staged.join("waiting.toml");
        std::fs::rename(&live_path, &staged_path).unwrap();
        let waiting = commit(&repo, "stage a row");
        assert_unknown(&repo, &base, &waiting, "declaration-staged");

        write_workflow(&repo, "live", "operations");
        let beside = commit(&repo, "change a live row beside it");
        assert_unknown(&repo, &base, &beside, "declaration-staged");

        std::fs::rename(&staged_path, &live_path).unwrap();
        let published = commit(&repo, "publish the row");
        let changes = read(&repo, &beside, &published).unwrap();
        assert_eq!(changes.len(), 1);
        let after = changes[0].after.as_ref().unwrap();
        assert_eq!(after.kind, "waiting");
        assert_eq!(after.path, format!("{DIR}/waiting.toml"));
    }

    #[test]
    fn a_broken_staged_row_and_a_misplaced_one_name_their_own_faults() {
        let repo = boss_testing::scratch::scratch_dir("frozen-scope-staged-faults");
        git(&repo, &["init", "-q"]);
        let staged = repo.join(DIR).join("staged");
        std::fs::create_dir_all(&staged).unwrap();
        write_workflow(&repo, "live", "engineering");
        let base = commit(&repo, "base");

        std::fs::write(staged.join("waiting.toml"), "[broken").unwrap();
        let broken = commit(&repo, "stage a broken row");
        assert_unknown(&repo, &base, &broken, "declaration-invalid");

        std::fs::remove_file(staged.join("waiting.toml")).unwrap();
        let elsewhere = repo.join(DIR).join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::copy(
            repo.join(DIR).join("live.toml"),
            elsewhere.join("live.toml"),
        )
        .unwrap();
        let misplaced = commit(&repo, "a row in no known place");
        assert_unknown(&repo, &base, &misplaced, "declaration-path-invalid");
    }

    #[test]
    fn a_change_of_mode_alone_reads_as_unchanged() {
        let failure = ReadFailure::InvalidDeclaration(AuthoredWorkflowScopeError::NoChange);
        assert_eq!(failure.reason(), "declaration-unchanged");
    }

    #[test]
    fn bounded_observation_keeps_no_partial_declaration_list() {
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        let changes = (0..MAX_CHANGES)
            .map(|index| {
                let kind = format!("workflow-{index}");
                AuthoredWorkflowChange {
                    before: None,
                    after: Some(AuthoredWorkflowVersion {
                        path: format!("{DIR}/{kind}.toml"),
                        kind,
                        owner: "engineering".into(),
                        content_sha256: "c".repeat(64),
                    }),
                }
            })
            .collect();
        let observation = record_observation(&base, &head, Ok(changes));
        assert_eq!(observation["state"], "unknown");
        assert_eq!(observation["reason"], "observation-bytes-exceeded");
        assert!(observation.get("changes").is_none());
        assert!(serde_json::to_vec(&observation).unwrap().len() <= MAX_OBSERVATION_BYTES);
    }
}
