//! `infra/platform/workflows/rotate-a-credential.toml` keeps its decided
//! shape. One pin file per kind file (see `platform_bundle.rs`), so a
//! new protocol touches no shared line.

use boss_core::job::{JobId, StepId, Subject};
use boss_jobs::registry::{WorkflowSpec, materialize_steps, platform_bundle_path};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::step_registry::StepRegistry;
use serde_json::json;

fn bundled(kind: &str) -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == kind)
        .unwrap_or_else(|| panic!("{kind} ships in the platform bundle"))
}

/// Ending a rotation early is two acts that the self-issued handler
/// reads differently, and until backlog 06e5195b only its code said so
/// (`how_closed` in credential_rotate_self_issued.rs; review f4d06e74).
/// A value half-promoted by a packet CLOSED on its `abandoned` terminal
/// is finished by the next rotation; one left by a packet CANCELLED (or
/// closed any other way) refuses that rotation for a person. A person
/// choosing between the two reads the protocol, not the handler, so the
/// abandoned step's procedure names both, how each is done and what the
/// next rotation does after it, and the description sends anyone ending
/// a rotation there before they choose.
#[test]
fn ending_a_rotation_says_what_abandoned_and_cancelled_leave_the_next_one() {
    let rot = bundled("rotate-a-credential");
    let abandoned = rot
        .steps
        .iter()
        .find(|s| s.title == "abandoned")
        .expect("an abandoned outcome step");
    // The key the procedure tells a person to set is the one the step
    // goes ready on and the one the handler reads (`/metadata/abandoned`).
    assert!(
        abandoned
            .ready_when
            .contains("job.metadata.abandoned = \"true\""),
        "the abandoned terminal goes ready on job.metadata.abandoned: {}",
        abandoned.ready_when
    );
    let procedure = abandoned
        .metadata_defaults
        .get("procedure")
        .and_then(|v| v.as_str())
        .expect("the abandoned step carries a procedure telling a person which ending to choose");
    for needle in [
        "abandoned = \"true\"",
        "cancel",
        "half-promoted",
        "rolls it forward",
        "refused for a person",
    ] {
        assert!(
            procedure.contains(needle),
            "the abandoned step's procedure must say {needle:?}: {procedure}"
        );
    }
    let description = rot.description.as_deref().unwrap_or_default();
    assert!(
        description.contains("abandoned step's procedure"),
        "the protocol's description sends a person ending a rotation to the abandoned step: \
         {description}"
    );
}

/// The rotation protocol ships as data, shaped the way David's review
/// of the maiden rotation decided (packet 7ee101aa; v3). The broker
/// handler (`credential.rotate.forgejo`) completes the machine steps
/// by SLUG and the events by phase — this test pins the spec side of
/// that contract so a bundle reshape cannot silently strand the
/// handler.
#[test]
fn the_rotation_protocol_keeps_its_decided_shape() {
    let rot = bundled("rotate-a-credential");

    // The scope step is the dedicated StepType the broker rule
    // targets, and v3 surfaces `old_token` inline — optional, so a
    // scoper who cannot name the kill target leaves the revoke to a
    // human; NEVER required, because forcing it would invite guesses.
    let scope = rot
        .steps
        .iter()
        .find(|s| s.title == "scope")
        .expect("a scope step");
    assert_eq!(scope.kind, "credential-rotation");
    let old_token = scope
        .fields
        .iter()
        .find(|f| f.name == "old_token")
        .expect("v3 surfaces old_token inline on the scope step");
    assert!(!old_token.required, "old_token is optional by decision");

    // The four machine slugs the broker completes, in protocol order —
    // the destructive one LAST.
    for (slug, depends_on) in [
        ("issue", "scope"),
        ("install", "issue"),
        ("verify", "install"),
        ("revoke", "verify"),
    ] {
        let step = rot
            .steps
            .iter()
            .find(|s| s.title == slug)
            .unwrap_or_else(|| panic!("the broker completes a `{slug}` step; it is gone"));
        assert!(
            step.ready_when
                .contains(&format!("steps.{depends_on}.done")),
            "`{slug}` must gate on `{depends_on}` — order is the protocol"
        );
    }

    // Design 1c90d183 (David, 2026-09-26): the scoper may name the old
    // token by its LAST EIGHT, computed on the host that holds it — also
    // optional, for the same reason as old_token.
    let by_last8 = scope
        .fields
        .iter()
        .find(|f| f.name == "old_token_last_eight")
        .expect("the scope step surfaces old_token_last_eight inline");
    assert!(!by_last8.required, "old_token_last_eight is optional");

    // An OFF-HOST credential is delivered by its host after the install,
    // and the revoke waits for that record. The `delivered` step is its
    // own kind so the broker's second rule targets exactly it; it goes
    // ready only for a rotation whose install said `off-host` (the
    // handler writes `delivery` on every install), so a mount-delivered
    // rotation never shows a step nobody will complete.
    let delivered = rot
        .steps
        .iter()
        .find(|s| s.title == "delivered")
        .expect("a delivered step for off-host credentials");
    assert_eq!(delivered.kind, "credential-delivery");
    assert!(
        delivered.ready_when.contains("steps.install.done")
            && delivered
                .ready_when
                .contains("steps.install.metadata.delivery = \"off-host\""),
        "delivered goes ready after an off-host install and only then: {}",
        delivered.ready_when
    );
    let evidence = delivered
        .fields
        .iter()
        .find(|f| f.name == "delivered_last_eight")
        .expect("the host records the last eight it installed");
    assert!(
        evidence.required,
        "a delivery without its evidence is a claim, not a record"
    );
    let revoke = rot.steps.iter().find(|s| s.title == "revoke").unwrap();
    assert!(
        revoke.ready_when.contains("steps.delivered.done")
            && revoke
                .ready_when
                .contains("steps.install.metadata.delivery != \"off-host\""),
        "an off-host revoke waits for delivery; a mount one keeps today's order: {}",
        revoke.ready_when
    );

    // v3's revoke runbook: the human path when no old_token was named.
    let revoke = rot.steps.iter().find(|s| s.title == "revoke").unwrap();
    let procedure = revoke
        .metadata_defaults
        .get("procedure")
        .and_then(|v| v.as_str())
        .expect("v3 puts the human runbook on the revoke step as `procedure`");
    assert!(
        procedure.contains("issue step"),
        "the runbook identifies the old token via the issue step's recorded name"
    );
    assert!(
        procedure.contains("boss-credential-broker-root"),
        "the runbook must warn off the broker's root credential"
    );
}

/// The scoper is asked for a judgement, never to retype the registry
/// row (backlog 8dab12d0). Measured 2026-09-26 on rotation d8a24f4f:
/// David completed `scope` and got `invalid step metadata: credential …
/// locations … consumers … missing`, three fields that restate the
/// credentials row the packet's Subject already names, and the operator
/// prefilled them by hand. Now `credential` is stamped from the Subject
/// when the packet opens (the rotate handlers and the transport and
/// installation checks require it to restate the Subject, so it stays
/// required and present), and `locations` / `consumers` are optional notes: the
/// row at /api/credentials is their one source. What is left for the
/// person is `reason` — so a completion carrying only that passes both
/// validators the step PUT runs, the kind's and the step's own fields.
#[test]
fn a_scoper_supplies_only_the_reason() {
    let rot = bundled("rotate-a-credential");
    let subject = Subject::new("custom", "boss-dev-forge-token");
    let steps = materialize_steps(&rot, &subject, JobId::new(), &json!({}), StepId::new);
    let scope = steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some("scope"))
        .expect("a scope step");

    assert_eq!(
        scope.metadata.get("credential"),
        Some(&json!("boss-dev-forge-token")),
        "the scope step names the Subject's credential when the packet opens"
    );

    let mut done = scope.metadata.clone();
    done["reason"] = json!("age");
    let registry = StepRegistry::v1();
    assert_eq!(
        registry
            .validate_metadata(&scope.kind, &done)
            .map_err(|e| e.into_iter().map(|e| e.field).collect::<Vec<_>>()),
        Ok(()),
        "the credential-rotation kind asks the scoper for nothing the registry row holds"
    );
    assert_eq!(
        StepRegistry::validate_authored_fields(&scope.fields, &done)
            .map_err(|e| e.into_iter().map(|e| e.field).collect::<Vec<_>>()),
        Ok(()),
        "the scope step's own fields ask the scoper for nothing the registry row holds"
    );

    // Not vacuous: the reason is still the person's to give.
    let without_reason = scope.metadata.clone();
    assert!(
        registry
            .validate_metadata(&scope.kind, &without_reason)
            .is_err(),
        "a scope with no reason must still refuse"
    );
}
