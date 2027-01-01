//! Workflow actor requirements, independent of permission and presence.
//!
//! Design 347d14ee defines the declaration and the evidence supplied by
//! an authoritative resolver. This reader judges a supplied snapshot. It
//! neither authenticates an actor nor changes any action's assurance.

use boss_expr::{BinaryOp, Context, Expr, NoHelpers};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

pub const KEY: &str = "actor_requirements";
const MAX_PREDICATE_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub enum Requirement {
    Absent,
    ExplicitlyUnrestricted,
    LegacyHuman,
    PredicateV1(Predicate),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Predicate {
    source: String,
    expr: Expr,
}

impl Predicate {
    pub fn source(&self) -> &str {
        &self.source
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    schema: u32,
    predicate: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DeclarationError {
    #[error("human_only must be a boolean or a legacy boolean string")]
    MalformedLegacy,
    #[error("actor_requirements and human_only cannot both be declared")]
    Conflicting,
    #[error("actor_requirements must contain only an integer schema and a text predicate")]
    Malformed,
    #[error("unsupported actor_requirements schema {0}")]
    UnsupportedSchema(u32),
    #[error("actor requirement predicate exceeds {MAX_PREDICATE_BYTES} bytes")]
    TooLong,
    #[error("invalid actor requirement predicate: {0}")]
    Parse(String),
    #[error("schema 1 requires a boolean predicate over actor.human without helpers")]
    UnsupportedPredicate,
}

impl Requirement {
    /// Read the metadata channel common to workflow defaults and pinned steps.
    pub fn read(metadata: &Value) -> Result<Self, DeclarationError> {
        let legacy = crate::human_only::declaration(metadata);
        if legacy.is_none()
            && metadata
                .get(crate::human_only::KEY)
                .is_some_and(|v| !v.is_null())
        {
            return Err(DeclarationError::MalformedLegacy);
        }
        let Some(authored) = metadata.get(KEY) else {
            return Ok(match legacy {
                Some(true) => Self::LegacyHuman,
                Some(false) => Self::ExplicitlyUnrestricted,
                None => Self::Absent,
            });
        };
        if legacy.is_some() {
            return Err(DeclarationError::Conflicting);
        }
        let declaration =
            Declaration::deserialize(authored).map_err(|_| DeclarationError::Malformed)?;
        if declaration.schema != 1 {
            return Err(DeclarationError::UnsupportedSchema(declaration.schema));
        }
        let source = declaration.predicate;
        if source.len() > MAX_PREDICATE_BYTES {
            return Err(DeclarationError::TooLong);
        }
        let expr = boss_expr::parse(&source)
            .map_err(|error| DeclarationError::Parse(error.to_string()))?;
        if !is_boolean(&expr) || boss_expr::references(&expr).is_empty() {
            return Err(DeclarationError::UnsupportedPredicate);
        }
        Ok(Self::PredicateV1(Predicate { source, expr }))
    }

    /// The historical coupling applies only while the old spelling is pinned.
    pub fn legacy_requires_presence(&self) -> bool {
        matches!(self, Self::LegacyHuman)
    }

    pub fn decide(&self, evidence: &HumanEvidence, at: DateTime<Utc>) -> Eligibility {
        if matches!(self, Self::Absent | Self::ExplicitlyUnrestricted) {
            return Eligibility::Eligible;
        }
        let fact = match evidence {
            HumanEvidence::Resolved(fact) => fact,
            HumanEvidence::Unavailable(gap) => return Eligibility::Unknown(*gap),
        };
        if fact.canonical_actor.trim().is_empty() || fact.basis.trim().is_empty() {
            return Eligibility::Unknown(FactGap::IncompleteEvidence);
        }
        if fact.observed_at > at || fact.valid_until.is_some_and(|expiry| at >= expiry) {
            return Eligibility::Unknown(FactGap::StaleSnapshot);
        }
        let matches = match self {
            Self::LegacyHuman => Some(fact.human),
            Self::PredicateV1(predicate) => {
                let payload = json!({"actor": {"human": fact.human}});
                let context = Context {
                    payload: &payload,
                    helpers: &NoHelpers,
                };
                match boss_expr::eval(&predicate.expr, &context) {
                    Ok(boss_expr::Value::Bool(result)) => Some(result),
                    _ => None,
                }
            }
            Self::Absent | Self::ExplicitlyUnrestricted => Some(true),
        };
        match matches {
            Some(true) => Eligibility::Eligible,
            Some(false) => Eligibility::Ineligible,
            None => Eligibility::Unknown(FactGap::EvaluationFailed),
        }
    }
}

fn is_boolean(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(boss_expr::Value::Bool(_)) => true,
        Expr::Identifier(path) => {
            matches!(path.as_slice(), [root, fact] if root == "actor" && fact == "human")
        }
        Expr::UnaryOp(_, inner) => is_boolean(inner),
        Expr::BinaryOp(
            BinaryOp::And | BinaryOp::Or | BinaryOp::Eq | BinaryOp::Neq,
            left,
            right,
        ) => is_boolean(left) && is_boolean(right),
        _ => false,
    }
}

/// Admission adapters resolve facts through existing authoritative registries.
/// An ID-shaped string or a caller-written attribute is not evidence.
#[async_trait::async_trait]
pub trait ActorFactSource: Send + Sync {
    async fn human_evidence(&self, actor: &str) -> HumanEvidence;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactSnapshot {
    pub canonical_actor: String,
    pub basis: String,
    pub observed_at: DateTime<Utc>,
    pub valid_until: Option<DateTime<Utc>>,
    pub human: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HumanEvidence {
    Resolved(FactSnapshot),
    Unavailable(FactGap),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactGap {
    RegistryUnread,
    AmbiguousIdentity,
    IncompleteEvidence,
    StaleSnapshot,
    EvaluationFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eligibility {
    Eligible,
    Ineligible,
    Unknown(FactGap),
}

#[cfg(test)]
mod tests;
