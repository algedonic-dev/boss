//! The inert protocol reader for packet translation (429cf74a, f375ae85).
//! A declaration describes a possible translation; it grants no authority
//! and executes nothing. No HTTP writer or active protocol uses it yet.
//! Future callers must also share ordinary admission, check policy/scope,
//! and reconcile an immutable full-request/actor witness before a retry.
use super::Translation;
use crate::port::StepVersion;
use crate::registry::{StepSpec, WorkflowSpec};
use crate::step_registry::{ConditionalCompletion, StepRegistry};
use boss_core::job::{Assurance, Job, Step};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const KEY: &str = "packet_translations";
const MAX_BYTES: usize = 16_384;
const MAX_TRANSLATIONS: usize = 16;
const MAX_FIELDS: usize = 64;
const MAX_NAME_BYTES: usize = 128;

/// Stored in WorkflowSpec.metadata, so old rows retain their wire shape.
/// The new nested shape is closed; unrelated metadata remains opaque.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declarations {
    pub contract_version: u32,
    pub translations: Vec<Declaration>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub name: String,
    pub terminal: String,
    pub unsigned_steps: Vec<String>,
    pub source_fields: Vec<String>,
    pub successor_kind: String,
    pub successor_field: String,
    pub provenance_field: String,
}

fn name_ok(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_NAME_BYTES && !name.chars().any(char::is_control)
}

fn unique_names(names: &[String]) -> bool {
    !names.is_empty()
        && names.len() <= MAX_FIELDS
        && names
            .iter()
            .enumerate()
            .all(|(i, name)| name_ok(name) && !names[..i].contains(name))
}

fn field_ok(name: &str) -> bool {
    name_ok(name) && !super::RESERVED_EDGES.contains(&name)
}

fn spec_step<'a>(spec: &'a WorkflowSpec, slug: &str) -> Result<(usize, &'a StepSpec), String> {
    let mut matches = spec
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| step.title == slug);
    let found = matches
        .next()
        .ok_or_else(|| format!("translation step {slug} is missing"))?;
    if matches.next().is_some() {
        return Err(format!("translation step {slug} is ambiguous"));
    }
    Ok(found)
}

impl Declaration {
    fn validate(&self, spec: &WorkflowSpec, types: &StepRegistry) -> Result<(), String> {
        if !name_ok(&self.name)
            || !name_ok(&self.successor_kind)
            || !unique_names(&self.unsigned_steps)
            || !unique_names(&self.source_fields)
            || !field_ok(&self.successor_field)
            || !field_ok(&self.provenance_field)
            || self.successor_field == self.provenance_field
            || self
                .source_fields
                .iter()
                .any(|f| !field_ok(f) || f == &self.successor_field || f == &self.provenance_field)
        {
            return Err(
                "translation names, guards and edge fields must be bounded, unique and unreserved"
                    .into(),
            );
        }
        let (_, terminal) = spec_step(spec, &self.terminal)?;
        let terminal_type = types
            .get(&terminal.kind)
            .ok_or("translation terminal has an unknown step type")?;
        if terminal
            .terminal
            .as_ref()
            .is_none_or(|t| !name_ok(&t.outcome))
            || !terminal_type.completes_itself_when_ready()
            || terminal_type.conditional_completion != ConditionalCompletion::RowAndOutbox
            || !terminal.sign_offs_required.is_empty()
            || terminal.assurance_required == Some(Assurance::Presence)
            || terminal.executor_class == Some(crate::registry::ExecutorClass::Human)
            || terminal.agent.is_some()
            || terminal_type.assurance_floor == Assurance::Presence
            || crate::human_only::declared(&terminal.metadata_defaults)
        {
            return Err("translation terminal must be a declared automatic row-and-outbox marker without human approval".into());
        }
        for slug in &self.unsigned_steps {
            let (_, step) = spec_step(spec, slug)?;
            if step.terminal.is_some() || slug == &self.terminal {
                return Err("translation unsigned guard must name a nonterminal step".into());
            }
        }
        Ok(())
    }

    /// Structural checks on a NEW command's observed rows. This is not a
    /// policy grant, admission validator, replay receipt or execution door.
    /// A caller must resolve any earlier uncertain command before treating
    /// a changed basis as evidence that its original command did not commit.
    pub fn validate_request(
        &self,
        pinned: &WorkflowSpec,
        types: &StepRegistry,
        source: &Job,
        rows: &[(Step, StepVersion)],
        translation: &Translation,
    ) -> Result<(), String> {
        if read(pinned, types)?.is_none_or(|declarations| !declarations.translations.contains(self))
        {
            return Err(
                "translation capability is absent or differs from its pinned declaration".into(),
            );
        }
        self.validate(pinned, types)?;
        let basis = &translation.basis;
        if source.kind != pinned.kind
            || source.workflow_version != pinned.version
            || basis.workflow_kind != pinned.kind
            || basis.workflow_version != pinned.version
            || !basis.matches(source, rows)
        {
            return Err(
                "translation requires its exact pinned protocol and unchanged source basis".into(),
            );
        }
        translation.validate().map_err(str::to_string)?;
        let actual = |slug: &str| -> Result<&Step, String> {
            let (index, declared) = spec_step(pinned, slug)?;
            let mut found = rows
                .iter()
                .filter(|(step, _)| step.spec_slug.as_deref() == Some(slug));
            let (step, _) = found
                .next()
                .ok_or_else(|| format!("translation row {slug} is missing"))?;
            if found.next().is_some()
                || step.job_id != source.id
                || usize::try_from(step.sort_order).ok() != Some(index)
                || step.kind != declared.kind
                || !basis.steps.iter().any(|e| e.id == step.id)
            {
                return Err(format!(
                    "translation row {slug} is foreign, ambiguous or unobserved"
                ));
            }
            Ok(step)
        };
        let terminal = actual(&self.terminal)?;
        let (_, declared) = spec_step(pinned, &self.terminal)?;
        if !terminal.sign_offs_required.is_empty()
            || terminal.assurance_required == Some(Assurance::Presence)
            || crate::human_only::declared(&terminal.metadata)
            || terminal.id != translation.terminal.step
            || declared.terminal.as_ref().map(|t| t.outcome.as_str())
                != Some(translation.terminal.outcome.as_str())
            || translation.successor.kind != self.successor_kind
        {
            return Err(
                "translation terminal, outcome or successor kind differs from its declaration"
                    .into(),
            );
        }
        for slug in &self.unsigned_steps {
            // The stamp and step completion are separate writes. An
            // open row may already attest a current sign-off.
            if actual(slug)?.live_stamps().next().is_some() {
                return Err(format!(
                    "translation unsigned row {slug} has a live sign-off"
                ));
            }
        }
        if self
            .source_fields
            .iter()
            .any(|key| !basis.metadata.contains_key(key))
            || translation.edges.len() != 2
            || translation.edges.get(&self.successor_field)
                != Some(&Value::String(translation.successor.id.to_string()))
            || translation
                .edges
                .get(&self.provenance_field)
                .is_none_or(|v| !v.is_object())
        {
            return Err("translation requires declared source guards and exactly its successor/provenance edges".into());
        }
        Ok(())
    }
}

/// Read only this supplied protocol version. Absence is unsupported,
/// never an inferred translation or a metadata-PATCH fallback.
pub fn read(spec: &WorkflowSpec, types: &StepRegistry) -> Result<Option<Declarations>, String> {
    let Some(value) = spec.metadata.get(KEY) else {
        return Ok(None);
    };
    if serde_json::to_vec(value).map_err(|e| e.to_string())?.len() > MAX_BYTES {
        return Err("packet translation declaration exceeds 16384 bytes".into());
    }
    let declarations: Declarations = serde_json::from_value(value.clone())
        .map_err(|e| format!("invalid packet translation declaration: {e}"))?;
    if declarations.contract_version != 1
        || declarations.translations.is_empty()
        || declarations.translations.len() > MAX_TRANSLATIONS
    {
        return Err("packet translations require version1 and 1..=16 declarations".into());
    }
    for (i, declaration) in declarations.translations.iter().enumerate() {
        if declarations.translations[..i]
            .iter()
            .any(|d| d.name == declaration.name)
        {
            return Err("duplicate packet translation name".into());
        }
        declaration.validate(spec, types)?;
    }
    Ok(Some(declarations))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conditional_metadata::Expected;
    use crate::packet_translation::{StepExpectation, Terminal, TranslationBasis};
    use crate::registry::Terminal as SpecTerminal;
    use boss_core::job::{JobStatus, Priority, StepStatus, Subject};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn spec() -> WorkflowSpec {
        let mut spec = WorkflowSpec::platform_seed(
            "fixture",
            "Fixture",
            "test",
            vec!["custom".into()],
            vec![
                StepSpec {
                    title: "decision".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "replaced".into(),
                    kind: "outcome".into(),
                    ready_when: "steps.decision.done".into(),
                    terminal: Some(SpecTerminal {
                        outcome: "withdrawn".into(),
                    }),
                    ..Default::default()
                },
            ],
        );
        spec.metadata = json!({KEY: {"contract_version":1,"translations":[{
            "name":"replace","terminal":"replaced","unsigned_steps":["decision"],
            "source_fields":["reading"],"successor_kind":"next",
            "successor_field":"successor","provenance_field":"translation"
        }]},"opaque":{"anything":true}});
        spec
    }

    fn declaration(spec: &WorkflowSpec) -> Declaration {
        read(spec, &StepRegistry::v1())
            .unwrap()
            .unwrap()
            .translations[0]
            .clone()
    }

    fn world() -> (WorkflowSpec, Job, Vec<(Step, StepVersion)>, Translation) {
        let spec = spec();
        let mut source = Job::new(
            "fixture",
            Subject::new("custom", "fixture"),
            "Source",
            "test",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 23).unwrap(),
        );
        source.status = JobStatus::Open;
        source.metadata = json!({"reading":"observed"});
        let rows: Vec<_> = spec
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut step = Step::new(source.id, s.kind.clone(), s.title.clone(), i as i32);
                step.spec_slug = Some(s.title.clone());
                step.status = StepStatus::Ready;
                (step, StepVersion::new(1))
            })
            .collect();
        let mut successor = source.clone();
        successor.id = boss_core::job::JobId::new();
        successor.kind = "next".into();
        let translation = Translation {
            basis: TranslationBasis {
                source: source.id,
                workflow_kind: source.kind.clone(),
                workflow_version: source.workflow_version,
                steps: rows
                    .iter()
                    .map(|(s, v)| StepExpectation {
                        id: s.id,
                        status: s.status,
                        assignee_id: s.assignee_id.clone(),
                        version: v.scoped_token(&s.job_id, &s.id),
                    })
                    .collect(),
                metadata: BTreeMap::from([
                    (
                        "reading".into(),
                        Expected {
                            present: true,
                            value: json!("observed"),
                        },
                    ),
                    (
                        "successor".into(),
                        Expected {
                            present: false,
                            value: Value::Null,
                        },
                    ),
                    (
                        "translation".into(),
                        Expected {
                            present: false,
                            value: Value::Null,
                        },
                    ),
                ]),
            },
            terminal: Terminal {
                step: rows[1].0.id,
                outcome: "withdrawn".into(),
            },
            edges:
                json!({"successor":successor.id.to_string(),"translation":{"command":"fixture"}})
                    .as_object()
                    .unwrap()
                    .clone(),
            successor,
            successor_steps: vec![],
        };
        (spec, source, rows, translation)
    }

    #[test]
    fn legacy_and_unrelated_metadata_are_unchanged_and_supply_no_capability() {
        let mut spec = spec();
        for metadata in [
            Value::Null,
            json!({}),
            json!({"opaque":{"packet_translations":"unrelated"}}),
        ] {
            spec.metadata = metadata.clone();
            assert_eq!(read(&spec, &StepRegistry::v1()), Ok(None));
            assert_eq!(spec.metadata, metadata);
        }
        let (mut spec, source, rows, translation) = world();
        let d = declaration(&spec);
        spec.metadata = json!({});
        assert!(
            d.validate_request(&spec, &StepRegistry::v1(), &source, &rows, &translation)
                .is_err()
        );
    }

    #[test]
    fn declaration_is_closed_bounded_and_requires_real_unique_protocol_references() {
        let original = spec();
        assert!(read(&original, &StepRegistry::v1()).unwrap().is_some());
        for value in [
            Value::Null,
            json!({}),
            json!({"contract_version":2,"translations":[]}),
            json!({"contract_version":1,"translations":[],"typo":true}),
        ] {
            let mut spec = original.clone();
            spec.metadata[KEY] = value;
            assert!(read(&spec, &StepRegistry::v1()).is_err());
        }
        for (key, value) in [
            ("terminal", json!("missing")),
            ("terminal", json!("decision")),
            ("unsigned_steps", json!([])),
            ("unsigned_steps", json!(["missing"])),
            ("unsigned_steps", json!(["decision", "decision"])),
            ("unsigned_steps", json!(["replaced"])),
            ("source_fields", json!([])),
            ("source_fields", json!(["reading", "reading"])),
            ("source_fields", json!(["successor"])),
            ("successor_field", json!("closed_at")),
            ("provenance_field", json!("successor")),
            ("name", json!("x".repeat(MAX_NAME_BYTES + 1))),
            ("unrecognized", json!(true)),
        ] {
            let mut spec = original.clone();
            spec.metadata[KEY]["translations"][0][key] = value;
            assert!(read(&spec, &StepRegistry::v1()).is_err(), "{key}");
        }
        let mut duplicate = original.clone();
        duplicate.metadata[KEY]["translations"]
            .as_array_mut()
            .unwrap()
            .push(original.metadata[KEY]["translations"][0].clone());
        assert!(read(&duplicate, &StepRegistry::v1()).is_err());
        let mut oversized = original.clone();
        oversized.metadata[KEY]["padding"] = json!("x".repeat(MAX_BYTES));
        assert!(
            read(&oversized, &StepRegistry::v1())
                .unwrap_err()
                .contains("16384")
        );
        let mut bounded = original.clone();
        let base = original.metadata[KEY]["translations"][0].clone();
        bounded.metadata[KEY]["translations"] = Value::Array(
            (0..MAX_TRANSLATIONS)
                .map(|i| {
                    let mut row = base.clone();
                    row["name"] = json!(format!("variant-{i}"));
                    row
                })
                .collect(),
        );
        assert!(read(&bounded, &StepRegistry::v1()).is_ok());
        let mut extra = base.clone();
        extra["name"] = json!("extra");
        bounded.metadata[KEY]["translations"]
            .as_array_mut()
            .unwrap()
            .push(extra);
        assert!(read(&bounded, &StepRegistry::v1()).is_err());
        let mut fields = original.clone();
        fields.metadata[KEY]["translations"][0]["source_fields"] = json!(
            (0..MAX_FIELDS)
                .map(|i| format!("field-{i}"))
                .collect::<Vec<_>>()
        );
        assert!(read(&fields, &StepRegistry::v1()).is_ok());
        fields.metadata[KEY]["translations"][0]["source_fields"]
            .as_array_mut()
            .unwrap()
            .push(json!("extra"));
        assert!(read(&fields, &StepRegistry::v1()).is_err());
    }

    #[test]
    fn a_declaration_cannot_turn_a_human_or_inline_effect_terminal_into_a_marker() {
        let original = spec();
        for variant in 0..6 {
            let mut spec = original.clone();
            let terminal = &mut spec.steps[1];
            match variant {
                0 => terminal.kind = "task".into(),
                1 => terminal.sign_offs_required.push("person".into()),
                2 => terminal.assurance_required = Some(Assurance::Presence),
                3 => terminal.metadata_defaults = json!({"human_only":true}),
                4 => terminal.kind = "unregistered".into(),
                _ => terminal.executor_class = Some(crate::registry::ExecutorClass::Human),
            }
            assert!(read(&spec, &StepRegistry::v1()).is_err(), "{variant}");
        }
        let types = StepRegistry::v1();
        for variant in 0..2 {
            let mut marker = types.get("outcome").unwrap().clone();
            if variant == 0 {
                marker.conditional_completion = ConditionalCompletion::InlineEffect;
            } else {
                marker.assurance_floor = Assurance::Presence;
            }
            let changed = StepRegistry::from_types(vec![marker]);
            assert!(read(&original, &changed).is_err());
        }
    }

    #[test]
    fn a_new_request_uses_the_exact_pinned_declaration_and_observed_rows() {
        let (spec, source, rows, translation) = world();
        let d = declaration(&spec);
        assert!(
            d.validate_request(&spec, &StepRegistry::v1(), &source, &rows, &translation)
                .is_ok()
        );
        let mut other = spec.clone();
        other.version += 1;
        assert!(
            d.validate_request(&other, &StepRegistry::v1(), &source, &rows, &translation)
                .is_err()
        );
        let mut removed = d.clone();
        removed.source_fields = vec!["different".into()];
        assert!(
            removed
                .validate_request(&spec, &StepRegistry::v1(), &source, &rows, &translation)
                .is_err()
        );
        for variant in 0..10 {
            let mut t = translation.clone();
            match variant {
                0 => t.basis.steps.retain(|s| s.id != rows[0].0.id),
                1 => t.basis.steps[0].version = "moved".into(),
                2 => t.basis.steps[0].assignee_id = Some("other".into()),
                3 => t.terminal.step = rows[0].0.id,
                4 => t.terminal.outcome = "done".into(),
                5 => t.successor.kind = "other".into(),
                6 => {
                    t.basis.metadata.remove("reading");
                }
                7 => {
                    t.edges.insert("extra".into(), json!(true));
                }
                8 => {
                    t.edges.insert("successor".into(), json!("foreign"));
                }
                _ => {
                    t.edges
                        .insert("translation".into(), json!("unstructured prose"));
                }
            }
            assert!(
                d.validate_request(&spec, &StepRegistry::v1(), &source, &rows, &t)
                    .is_err(),
                "{variant}"
            );
        }
    }

    #[test]
    fn foreign_missing_ambiguous_or_moved_rows_are_never_slug_substitutes() {
        let (spec, source, original, translation) = world();
        let d = declaration(&spec);
        for variant in 0..10 {
            let mut rows = original.clone();
            match variant {
                0 => rows[0].0.job_id = boss_core::job::JobId::new(),
                1 => rows[0].0.spec_slug = None,
                2 => rows[0].0.sort_order = 1,
                3 => rows[0].0.kind = "outcome".into(),
                4 => rows[0].0.status = boss_core::job::StepStatus::Completed,
                5 => {
                    rows.push(rows[0].clone());
                }
                6 => {
                    rows.remove(0);
                }
                7 => rows[1].0.sign_offs_required.push("human".into()),
                8 => rows[1].0.metadata = json!({"human_only":true}),
                _ => rows[1].0.assurance_required = Some(Assurance::Presence),
            }
            assert!(
                d.validate_request(&spec, &StepRegistry::v1(), &source, &rows, &translation)
                    .is_err(),
                "{variant}"
            );
        }
    }

    #[test]
    fn an_open_unsigned_guard_refuses_a_live_sign_off() {
        let (spec, source, mut rows, mut translation) = world();
        let declaration = declaration(&spec);
        let (guard, version) = &mut rows[0];
        // The sign-off door records the stamp before completion. Even a
        // fresh basis of that still-open row may no longer call it unsigned.
        guard.assurance_required = Some(Assurance::Presence);
        guard.sign_offs_required = vec!["reviewer".into()];
        guard.sign_offs.push(boss_core::job::SignOffStamp {
            authority_id: "fixture-reviewer".into(),
            role: "reviewer".into(),
            stamped_at: chrono::DateTime::UNIX_EPOCH,
            shape_hash: guard.shape_hash(),
            assurance: Assurance::Presence,
            presence_nonce: Some("fixture-nonce".into()),
            voided_at: None,
            voided_by_event: None,
        });
        *version = StepVersion::new(2);
        translation.basis.steps[0].version = version.scoped_token(&guard.job_id, &guard.id);

        assert_eq!(guard.status, StepStatus::Ready);
        assert!(translation.basis.matches(&source, &rows));
        let error = declaration
            .validate_request(&spec, &StepRegistry::v1(), &source, &rows, &translation)
            .unwrap_err();
        assert!(error.contains("live sign-off"), "{error}");

        let (guard, version) = &mut rows[0];
        guard.sign_offs[0].voided_at = Some(chrono::DateTime::UNIX_EPOCH);
        *version = StepVersion::new(3);
        translation.basis.steps[0].version = version.scoped_token(&guard.job_id, &guard.id);
        declaration
            .validate_request(&spec, &StepRegistry::v1(), &source, &rows, &translation)
            .expect("a voided stamp stays historical");
    }
}
