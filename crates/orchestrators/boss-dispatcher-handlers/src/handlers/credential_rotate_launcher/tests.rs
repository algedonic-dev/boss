//! The launcher credential's first mint, driven against the REAL launcher
//! credential door through the observer handler's fixtures. The walk is
//! one definition and its whole matrix (redelivery, phases recorded once,
//! recovery, partitions) is pinned in the observer's tests; here is what
//! the launcher's door changes, and the refusals its trust boundary rests
//! on, seen through this handler.

use super::*;
use crate::handlers::credential_rotate_lifecycle_observer::tests::{
    ADAPTER, FRESH, Family, JOB, Jobs, MountedSecret, NO_WAIT, OLD, OTHER_JOB, args_of, ctx_of,
    jobs_of, refusal, refused_for_good, registry_row_of,
};
use serde_json::json;

static FAMILY: Family = Family {
    secret: "launcher-credential",
    credential: "launcher-credential-factory-loop",
    kind: "launcher-credential",
    principal: "launcher:factory-loop",
    rule: "broker-mints-the-factory-loop-launcher-credential",
    mount: launcher_credential::mount,
};

const MACHINE_STEPS: [&str; 4] = ["issue", "install", "verify", "revoke"];

async fn fire(jobs: &Jobs, secrets: &Arc<MountedSecret>) -> Result<(), HandlerError> {
    CredentialRotateLauncher::with_poll(jobs.url.clone(), secrets.clone(), NO_WAIT)
        .invoke(
            &args_of(&FAMILY, ADAPTER),
            &ctx_of(&FAMILY, "credential-rotation"),
        )
        .await
}

/// A refused firing wrote nothing: not to the Secret, not to the record.
fn nothing_minted(what: &str, jobs: &Jobs, secrets: &MountedSecret) {
    assert_eq!(secrets.writes(), 0, "{what}");
    assert!(jobs.phases().is_empty(), "{what}");
    assert_eq!(jobs.status("issue"), "ready", "{what}");
}

/// The whole walk on an empty Secret: the REAL launcher door resolves the
/// minted value to `launcher:factory-loop` at `current`, the observer's
/// door resolves it to no one, the record names the launcher, and the
/// value is nowhere but in the Secret.
#[tokio::test]
async fn a_person_scoped_first_mint_is_the_launchers_and_no_observers() {
    let secrets = MountedSecret::of(&FAMILY, "first-mint");
    let jobs = jobs_of(&FAMILY, secrets.dir.clone(), FRESH).await;
    fire(&jobs, &secrets).await.unwrap();

    let value = secrets.get("factory-loop.current").expect("minted");
    assert_eq!(value.len(), 43, "32 bytes, base64url, unpadded");
    assert_eq!(
        secrets.get("factory-loop.current.minted-for").as_deref(),
        Some(JOB)
    );
    assert_eq!(secrets.writes(), 1, "one conditional write");

    let launcher = launcher_credential::authenticate(&secrets.dir, &value).expect("resolves");
    assert_eq!(launcher.principal, "launcher:factory-loop");
    assert_eq!(
        launcher.actor.to_string(),
        "automation:launcher:factory-loop"
    );
    assert_eq!(launcher.slot, "current");

    assert_eq!(
        jobs.phases(),
        ["minted", "installed", "verified", "revoked"]
            .map(|p| format!("{}/{p}", FAMILY.credential))
    );
    for slug in MACHINE_STEPS {
        assert_eq!(jobs.status(slug), "completed", "{slug}");
    }
    assert_eq!(
        jobs.step_fields("install")["permissions"],
        json!("principal launcher:factory-loop")
    );
    let written = jobs.everything_written();
    assert!(
        written.contains("GET /api/jobs/launcher-credential"),
        "verified through the launcher's door: {written}"
    );
    assert!(
        !written.contains("observer"),
        "the launcher's record names no observer: {written}"
    );
    assert!(!written.contains(&value), "the value entered the record");
}

/// The mount has not refreshed (or the jobs API mounts no launcher Secret
/// yet): "not yet", retried, and the retry finishes on the same value.
#[tokio::test]
async fn an_unmounted_value_is_not_verified_and_a_retry_mints_nothing_new() {
    let secrets = MountedSecret::of(&FAMILY, "lag");
    *secrets.lag.lock().unwrap() = true;
    let jobs = jobs_of(&FAMILY, secrets.dir.clone(), FRESH).await;
    let first = fire(&jobs, &secrets).await;
    assert!(
        first.as_ref().is_err_and(|e| !e.is_permanent()),
        "{first:?}"
    );
    assert_eq!(jobs.status("verify"), "pending");
    let value = secrets.get("factory-loop.current");

    secrets.propagate();
    fire(&jobs, &secrets).await.unwrap();
    assert_eq!(secrets.writes(), 1);
    assert_eq!(secrets.get("factory-loop.current"), value);
    assert_eq!(jobs.status("revoke"), "completed");
}

/// The first mint is a person's act: no agent, rule or unstamped scope
/// starts one.
#[tokio::test]
async fn a_scope_no_person_completed_mints_nothing() {
    for (what, by) in [
        ("agent", Some("agent-claude".to_string())),
        (
            "rule",
            Some(boss_core::actor::ActorId::automation("rule:x").to_string()),
        ),
        ("unstamped", None),
    ] {
        let secrets = MountedSecret::of(&FAMILY, &format!("no-person-{what}"));
        let jobs = jobs_of(&FAMILY, secrets.dir.clone(), FRESH).await;
        *jobs.scope_by.lock().unwrap() = by;
        let result = fire(&jobs, &secrets).await;
        assert!(refused_for_good(&result), "{what}: {result:?}");
        assert!(refusal(&result).contains("launcher"), "{what}: {result:?}");
        nothing_minted(what, &jobs, &secrets);
    }
}

/// The two powers stay apart in the registry: an observer's row, kind or
/// principal receives no launcher credential, and neither does a missing
/// or retired row.
#[tokio::test]
async fn only_a_live_launcher_row_receives_a_launcher_credential() {
    for what in ["absent", "observer-kind", "observer-principal", "retired"] {
        let secrets = MountedSecret::of(&FAMILY, &format!("registry-{what}"));
        let jobs = jobs_of(&FAMILY, secrets.dir.clone(), FRESH).await;
        let mut row = registry_row_of(&FAMILY);
        match what {
            "observer-kind" => row["kind"] = json!("lifecycle-observer-credential"),
            "observer-principal" => row["principal"] = json!("observer:factory-loop"),
            "retired" => row["retired_at"] = json!("2026-12-01T00:00:00Z"),
            _ => {}
        }
        *jobs.registry.lock().unwrap() = (what != "absent").then_some(row);
        let result = fire(&jobs, &secrets).await;
        assert!(refused_for_good(&result), "{what}: {result:?}");
        nothing_minted(what, &jobs, &secrets);
    }
}

/// A held value is a rotation: refused for a person, untouched, and the
/// refusal names the launcher's credential and never the value.
#[tokio::test]
async fn a_launcher_that_already_holds_a_value_is_refused() {
    let secrets = MountedSecret::of(&FAMILY, "rotation");
    secrets.seed("factory-loop.current", OLD);
    secrets.seed("factory-loop.current.minted-for", OTHER_JOB);
    let jobs = jobs_of(&FAMILY, secrets.dir.clone(), FRESH).await;
    let before = secrets.snapshot();
    let result = fire(&jobs, &secrets).await;
    assert!(refused_for_good(&result), "{result:?}");
    nothing_minted("rotation", &jobs, &secrets);
    assert_eq!(secrets.snapshot(), before);
    let refused = jobs.step_fields("issue")["issue_refused"].to_string();
    assert!(
        refused.contains("first launcher credential") && !refused.contains("observer"),
        "{refused}"
    );
    assert!(!jobs.everything_written().contains(OLD));
}

/// No Secret at all (the converge has not created it): a retry that mints
/// nothing.
#[tokio::test]
async fn an_absent_secret_mints_nothing() {
    let secrets = MountedSecret::of(&FAMILY, "absent");
    *secrets.absent.lock().unwrap() = true;
    let jobs = jobs_of(&FAMILY, secrets.dir.clone(), FRESH).await;
    let result = fire(&jobs, &secrets).await;
    assert!(
        result.as_ref().is_err_and(|e| !e.is_permanent()),
        "{result:?}"
    );
    nothing_minted("absent", &jobs, &secrets);
}
