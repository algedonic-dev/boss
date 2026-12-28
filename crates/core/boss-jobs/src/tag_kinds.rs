//! Declared admission dimensions (backlog e5c3ed96, design 187ab077 D3).
//!
//! Job reads project tags from recorded metadata, a read model for
//! sorting. The registry also judges a filing: `create_job` refuses (422,
//! naming the kind, the value and the authority) a new backlog item whose
//! recorded tag value is outside its kind's registry. That is the only
//! check: a value written later through PATCH metadata, `boss mark` or
//! `boss triage` is served as recorded, and the registry admits nothing.
//! Admission duties and trust-boundary decisions are not judged here
//! (review b7479adf F1): a station's frame records a [`Finding`], and its
//! duty decides.
//!
//! Every registry is compiled in, each through a named rust-build-stage
//! COPY in infra/oss-quickstart/Dockerfile (design a1ccfebb D1), so a
//! malformed or empty one fails the car's gate, not the pod's boot. The
//! trust area's values are not parsed here: they are
//! [`crate::trust_areas::compiled`], the one parser of that list.

use std::collections::{BTreeMap, HashSet};

use boss_core::job::Job;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const REQUIRED_ADMISSION_TAG_KINDS: &str = "required_admission_tag_kinds";

const KINDS_PATH: &str = "infra/platform/admission-tag-kinds.toml";
const AREAS_PATH: &str = "infra/platform/admission-areas.toml";
const SIZES_PATH: &str = "infra/platform/admission-sizes.toml";
const KINDS: &str = include_str!("../../../../infra/platform/admission-tag-kinds.toml");
const AREAS: &str = include_str!("../../../../infra/platform/admission-areas.toml");
const SIZES: &str = include_str!("../../../../infra/platform/admission-sizes.toml");

fn parse<T: DeserializeOwned>(path: &str, text: &str) -> Result<T, String> {
    toml::from_str(text).map_err(|e| format!("{path}: {e}"))
}

/// A value registry with no row would refuse every filing that names its
/// kind, and read as the filer's typo: refused here, naming the file.
fn nonempty<T>(path: &str, rows: Vec<T>) -> Result<Vec<T>, String> {
    if rows.is_empty() {
        return Err(format!("{path}: declares no row"));
    }
    Ok(rows)
}

#[derive(Deserialize)]
struct Declarations {
    tag_kind: Vec<Declaration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    kind: String,
    metadata_key: String,
    metadata_member: Option<String>,
    source: Source,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Source {
    Area,
    CompanyOutcome,
    DefectClass,
    TrustArea,
    Size,
    #[serde(rename = "source-lane")]
    Lane,
}

#[derive(Deserialize)]
struct AreaRows {
    area: Vec<Named>,
}

#[derive(Deserialize)]
struct SizeRows {
    size: Vec<Named>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Serialize)]
pub(crate) struct Registry {
    data: Vec<TagKind>,
}

#[derive(Serialize)]
struct TagKind {
    kind: String,
    metadata_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata_member: Option<String>,
    #[serde(skip_serializing)]
    source: Source,
    authority: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    values: Option<Vec<String>>,
    /// The values that are paused company outcomes (backlog 4cefcaad):
    /// still accepted as tags, listed after the active ones, and taking
    /// no outcome share. Served only on the company-outcome kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    paused: Option<Vec<String>>,
}

pub(crate) type Values = BTreeMap<String, Option<String>>;

#[derive(Serialize)]
pub(crate) struct Refusal<'a> {
    error: &'static str,
    kind: &'a str,
    metadata_key: &'a str,
    /// The value as the filing recorded it, so a machine filer's dead
    /// letter says what it sent, not only which dimension refused it
    /// (review b7479adf F5). The accepted set is the authority's.
    value: &'a Value,
    authority: &'static str,
}

/// Which declared tag kinds a packet lacks, as a station's admission
/// frame records it (backlog 631e65d8). It names kinds and never values,
/// so its size is the registry's and not the packet's.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "read", rename_all = "kebab-case")]
pub(crate) enum Finding {
    /// `absent` is what the job reads serve as null. `unregistered` holds
    /// a value outside its kind's vocabulary. Filing refuses one, so it is
    /// left by a later metadata write, or the packet is older than that
    /// refusal or than the vocabulary it is read against.
    Judged {
        authority: &'static str,
        absent: Vec<String>,
        unregistered: Vec<String>,
    },
    /// The registry's kinds are declared for backlog items, so another
    /// kind of packet is not said to lack them.
    NotDeclaredForKind { kind: String },
    /// An unread registry is named, never recorded as nothing absent.
    Unread { why: String },
}

/// The required set comes from the pinned admission protocol. Both lists
/// name registry kinds only, in registry order, and contain no packet text.
#[derive(Serialize)]
pub(crate) struct Requirements {
    outcome: RequirementOutcome,
    blocking: Vec<String>,
    advisory: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum RequirementOutcome {
    Present,
    Missing,
    NotApplicable,
}

/// Check the declaration at publication with the same rules as admission.
pub(crate) fn validate_requirements(required: &Value) -> Result<(), String> {
    Registry::read()?.required_kind_names(required).map(|_| ())
}

impl Finding {
    pub(crate) fn measure(
        job: &Job,
        required: Option<&Value>,
    ) -> Result<(Self, Option<Requirements>), String> {
        let registry = match (Registry::read(), required) {
            (Ok(registry), _) => registry,
            (Err(why), None) => return Ok((Self::Unread { why }, None)),
            (Err(why), Some(_)) => return Err(why),
        };
        let finding = Self::of(job, &registry);
        let requirements = required
            .map(|required| registry.requirements(required, &finding))
            .transpose()?;
        Ok((finding, requirements))
    }

    fn of(job: &Job, registry: &Registry) -> Self {
        let Some(values) = registry.values(job) else {
            return Self::NotDeclaredForKind {
                kind: job.kind.clone(),
            };
        };
        // In the registry's order, through the same values a job read
        // serves, so the frame and the read cannot disagree.
        let kinds = |wanted: fn(&TagKind, Option<&str>) -> bool| {
            registry
                .data
                .iter()
                .filter(|tag| wanted(tag, values.get(&tag.kind).and_then(Option::as_deref)))
                .map(|tag| tag.kind.clone())
                .collect()
        };
        Self::Judged {
            authority: KINDS_PATH,
            absent: kinds(|_, value| value.is_none()),
            unregistered: kinds(|tag, value| value.is_some_and(|value| !tag.accepts(value))),
        }
    }
}

impl Registry {
    /// The registry, or an error naming the file that failed to parse —
    /// never an empty registry (the decision record: a parse failure is
    /// answered as an error naming the file, never an empty list).
    pub(crate) fn read() -> Result<Self, String> {
        let data = parse::<Declarations>(KINDS_PATH, KINDS)?
            .tag_kind
            .into_iter()
            .map(TagKind::read)
            .collect::<Result<_, _>>()?;
        Ok(Self { data })
    }

    fn required_kind_names<'a>(&self, required: &'a Value) -> Result<HashSet<&'a str>, String> {
        let entries = required
            .as_array()
            .filter(|entries| !entries.is_empty() && entries.len() <= self.data.len())
            .ok_or("required_admission_tag_kinds must name a nonempty set of registered kinds")?;
        let mut names = HashSet::new();
        for entry in entries {
            let name = entry
                .as_str()
                .filter(|name| self.data.iter().any(|tag| tag.kind == *name))
                .ok_or("required_admission_tag_kinds contains an unregistered kind")?;
            if !names.insert(name) {
                return Err("required_admission_tag_kinds repeats a kind".into());
            }
        }
        Ok(names)
    }

    fn requirements(&self, required: &Value, finding: &Finding) -> Result<Requirements, String> {
        let names = self.required_kind_names(required)?;
        match finding {
            Finding::Judged {
                absent,
                unregistered,
                ..
            } => {
                let (blocking, advisory): (Vec<_>, Vec<_>) = self
                    .data
                    .iter()
                    .filter(|tag| absent.contains(&tag.kind) || unregistered.contains(&tag.kind))
                    .map(|tag| tag.kind.clone())
                    .partition(|name| names.contains(name.as_str()));
                let outcome = if blocking.is_empty() {
                    RequirementOutcome::Present
                } else {
                    RequirementOutcome::Missing
                };
                Ok(Requirements {
                    outcome,
                    blocking,
                    advisory,
                })
            }
            Finding::NotDeclaredForKind { .. } => Ok(Requirements {
                outcome: RequirementOutcome::NotApplicable,
                blocking: Vec::new(),
                advisory: Vec::new(),
            }),
            Finding::Unread { why } => Err(why.clone()),
        }
    }

    pub(crate) fn values(&self, job: &Job) -> Option<Values> {
        (job.kind == "backlog-item").then(|| {
            self.data
                .iter()
                .map(|tag| {
                    let value = if matches!(tag.source, Source::CompanyOutcome) {
                        crate::company_outcome::effective(
                            &job.kind,
                            job.metadata.get(&tag.metadata_key),
                        )
                    } else {
                        tag.value(&job.metadata)
                    };
                    (tag.kind.clone(), value.map(str::to_owned))
                })
                .collect()
        })
    }

    /// Validate values supplied when a new backlog item is filed. An
    /// absent tag is legal here until the admission protocol requires it.
    pub(crate) fn refusal<'a>(&'a self, job: &'a Job) -> Option<Refusal<'a>> {
        if job.kind != "backlog-item" {
            return None;
        }
        self.data.iter().find_map(|tag| {
            // Legacy marks can carry a hold without naming an area.
            // Only a recorded area joins the sorting vocabulary.
            let recorded = tag.recorded(&job.metadata)?;
            if recorded.is_null() {
                return None;
            }
            (!tag
                .value(&job.metadata)
                .is_some_and(|value| tag.accepts(value)))
            .then_some(Refusal {
                error: "the supplied tag value is outside its declared vocabulary",
                kind: &tag.kind,
                metadata_key: &tag.metadata_key,
                value: recorded,
                authority: tag.authority,
            })
        })
    }
}

impl TagKind {
    fn read(row: Declaration) -> Result<Self, String> {
        let names = |rows: Vec<Named>| Some(rows.into_iter().map(|entry| entry.name).collect());
        let mut paused = None;
        let (authority, values) = match row.source {
            Source::Area => (
                AREAS_PATH,
                names(nonempty(
                    AREAS_PATH,
                    parse::<AreaRows>(AREAS_PATH, AREAS)?.area,
                )?),
            ),
            // Through the one parser the outcome share's rank is read
            // from: active outcomes by rank, then the paused ones, whose
            // tags stay valid (backlog 4cefcaad).
            Source::CompanyOutcome => {
                let rows = crate::company_outcome::compiled()?;
                paused = Some(
                    rows.iter()
                        .filter(|row| row.status == crate::company_outcome::OutcomeStatus::Paused)
                        .map(|row| row.slug.clone())
                        .collect(),
                );
                (
                    crate::company_outcome::REGISTRY_PATH,
                    Some(
                        rows.into_iter()
                            .map(|row| row.slug)
                            .chain([crate::company_outcome::UPKEEP.to_owned()])
                            .collect(),
                    ),
                )
            }
            Source::DefectClass => ("boss job file --defect-class", None),
            // The one trust-area list, through the one parser boss-cli's
            // marks use (6986138a, design a1ccfebb D1): a second parse of
            // the file here could read different rows out of it.
            Source::TrustArea => (
                crate::trust_areas::TRUST_AREAS_PATH,
                Some(
                    crate::trust_areas::compiled()?
                        .into_iter()
                        .map(|area| area.name)
                        .collect(),
                ),
            ),
            Source::Size => (
                SIZES_PATH,
                names(nonempty(
                    SIZES_PATH,
                    parse::<SizeRows>(SIZES_PATH, SIZES)?.size,
                )?),
            ),
            Source::Lane => (
                "boss job file --channel",
                Some(
                    crate::channels::FILEABLE_LANES
                        .into_iter()
                        .map(|lane| lane.label().to_owned())
                        .collect(),
                ),
            ),
        };
        Ok(Self {
            kind: row.kind,
            metadata_key: row.metadata_key,
            metadata_member: row.metadata_member,
            source: row.source,
            authority,
            values,
            paused,
        })
    }

    fn recorded<'a>(&self, metadata: &'a Value) -> Option<&'a Value> {
        let field = metadata.get(&self.metadata_key)?;
        match self.metadata_member.as_deref() {
            Some(member) => field.get(member),
            None => Some(field),
        }
    }

    fn value<'a>(&self, metadata: &'a Value) -> Option<&'a str> {
        self.recorded(metadata)?
            .as_str()
            .filter(|value| !value.is_empty())
    }

    fn accepts(&self, value: &str) -> bool {
        match &self.values {
            Some(values) => values.iter().any(|registered| registered == value),
            None => matches!(self.source, Source::DefectClass) && valid_defect_class(value),
        }
    }
}

/// Defect classes are chosen by the filer and grouped by an exact slug.
pub fn valid_defect_class(value: &str) -> bool {
    let mut words = value.split('-');
    (3..=80).contains(&value.len())
        && value.starts_with(|c: char| c.is_ascii_lowercase())
        && value.contains('-')
        && words.all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}
