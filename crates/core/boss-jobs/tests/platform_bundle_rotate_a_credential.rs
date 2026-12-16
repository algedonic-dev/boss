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
    // The host names what it installed by its sha256 fingerprint, never
    // by its last eight (backlog 0d9a9b86 car 2, design c55a1862).
    let evidence = delivered
        .fields
        .iter()
        .find(|f| f.name == "delivered_fingerprint")
        .expect("the host records the fingerprint of what it installed");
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

/// A forge token is named for revocation by its name AND its numeric id,
/// both on the step a person signs (design aa8eea32, David 2026-12-14).
/// Both are optional, because a first issue and an issuer with no such id
/// name neither, and the id is text, because the step page sends every box
/// as text. The step says where a person reads the number, and completes
/// with both, or with neither.
#[test]
fn the_signed_scope_step_names_the_old_token_by_name_and_numeric_id() {
    let rot = bundled("rotate-a-credential");
    let subject = Subject::new("custom", "boss-dev-forge-token");
    let steps = materialize_steps(&rot, &subject, JobId::new(), &json!({}), StepId::new);
    let scope = steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some("scope"))
        .expect("a scope step");
    assert!(
        boss_jobs::human_only::declared(&scope.metadata),
        "a person's passkey completes the step that names the token"
    );
    for name in ["old_token", "old_token_id"] {
        let field = scope
            .fields
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("the scope step asks for {name}"));
        assert_eq!(
            (field.field_type.as_str(), field.required),
            ("string", false)
        );
    }
    let procedure = scope.metadata["procedure"]
        .as_str()
        .expect("the scope step says how to fill these in");
    for says in [
        "old_token_id",
        "issue step",
        "(id <number>)",
        "digits",
        "Leave both empty",
        "abandoned = \"true\"",
    ] {
        assert!(procedure.contains(says), "{says}: {procedure}");
    }

    let registry = StepRegistry::v1();
    for named in [
        json!({}),
        json!({"old_token": "boss-dev-forge-token-1a2b3c4d", "old_token_id": "17"}),
    ] {
        let mut done = scope.metadata.clone();
        done["reason"] = json!("age");
        for (k, v) in named.as_object().unwrap() {
            done[k] = v.clone();
        }
        assert!(registry.validate_metadata(&scope.kind, &done).is_ok());
        assert!(StepRegistry::validate_authored_fields(&scope.fields, &done).is_ok());
    }
}

/// No step of the row asks for a credential's last eight characters, or
/// tells a person to use them (backlog 0d9a9b86, design c55a1862 D3 and
/// D4). What a person types on a step is immutable, and eight characters
/// of a live value are part of it: the scope step names the old token by
/// `old_token`, its name at the forge, which is not secret, and a host
/// names what it installed by `delivered_fingerprint`. Read over the
/// whole row as the registry stores it, so a field, a procedure, a
/// description or a predicate that brings the name back is refused.
#[test]
fn no_step_asks_for_the_last_eight_of_a_credential() {
    let rot = bundled("rotate-a-credential");
    let declared: Vec<String> = rot
        .steps
        .iter()
        .flat_map(|s| {
            s.fields
                .iter()
                .map(move |f| format!("{}.{}", s.title, f.name))
        })
        .collect();
    // The read reached the two steps this is about.
    for field in ["scope.old_token", "delivered.delivered_fingerprint"] {
        assert!(declared.iter().any(|d| d == field), "{field}: {declared:?}");
    }
    let row = serde_json::to_string(&rot).expect("the row serializes");
    let row = row.to_lowercase();
    for name in ["last_eight", "last eight", "last8"] {
        assert!(
            !row.contains(name),
            "the rotate-a-credential row still says {name:?}; its declared fields are \
             {declared:?}"
        );
    }
}

/// A delivery record needs the installed value's fingerprint and not
/// its last eight (backlog 0d9a9b86 car 2, design c55a1862). Every
/// writer — credential-delivery.sh for the forge deposits and
/// runner-delivery-ack.sh for the runner credential, on the forge and
/// on boss-gcp — has written `delivered_fingerprint` beside the last
/// eight since car 97f9697e, alone since car d34cbfd3, and the broker
/// reads nothing else off a delivery since 2026-12-12. So the record is
/// required to carry the fingerprint, and a record carrying ONLY the
/// fingerprint completes under both validators the step PUT runs — the
/// kind's and the step's own fields. That is what let the writers stop
/// recording the last eight once this row was published. A record with
/// the last eight alone no longer completes.
/// The fixture fingerprint is a literal in the D1 shape; no value is
/// fingerprinted here.
#[test]
fn a_delivery_completes_on_its_fingerprint_without_the_last_eight() {
    let rot = bundled("rotate-a-credential");
    let subject = Subject::new("custom", "ops-runner-credential-forge");
    let steps = materialize_steps(&rot, &subject, JobId::new(), &json!({}), StepId::new);
    let delivered = steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some("delivered"))
        .expect("a delivered step");
    let registry = StepRegistry::v1();
    let fields_refused = |done: &serde_json::Value| {
        let kind = registry
            .validate_metadata(&delivered.kind, done)
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|e| e.field);
        let own = StepRegistry::validate_authored_fields(&delivered.fields, done)
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|e| e.field);
        kind.chain(own).collect::<Vec<_>>()
    };

    let mut by_fingerprint = delivered.metadata.clone();
    by_fingerprint["delivered_fingerprint"] = json!("sha256:3f9a0c41b2d7");
    by_fingerprint["delivered_to"] = json!("forge:/etc/boss/runner-credential");
    assert_eq!(
        fields_refused(&by_fingerprint),
        Vec::<String>::new(),
        "a delivery named by its fingerprint alone must complete"
    );

    let mut by_last_eight = delivered.metadata.clone();
    by_last_eight["delivered_last_eight"] = json!("ab12cd34");
    by_last_eight["delivered_to"] = json!("forge:/etc/boss/runner-credential");
    let refused = fields_refused(&by_last_eight);
    assert_eq!(
        refused,
        vec!["delivered_fingerprint".to_string()],
        "a delivery named only by its last eight must be refused for the \
         missing fingerprint by the step's own fields (the unversioned \
         kind bundle only loosens, steptype-bundle-ratchet.sh): {refused:?}"
    );
}
