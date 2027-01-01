//! One privilege change, as a `change-a-privilege` packet carries it
//! (design 71f1113a, David 2026-11-30; backlog dfe749f9).
//!
//! A change is ONE rule or ONE user override, with a reason. This module
//! is what everybody who touches such a packet must agree on, as pure
//! functions of the packet's own words:
//!
//! - [`Change::judge`] checks the change is one change and works out from
//!   the before and after rows whether it widens or narrows, and what a
//!   person should read before signing it;
//! - [`Change::metadata`] is the metadata a filing carries;
//! - [`from_signed`] reads a change back off the step a person signs and
//!   refuses one whose words do not follow from its rows. A packet filed
//!   by hand can say "narrows" over a row that widens; a reader that goes
//!   through here cannot act on it;
//! - [`moved`] says how the live row differs from the row that was signed.
//!
//! It reads nothing and writes nothing. `boss policy change` files
//! through it, and the policy service's `POST /api/policy/changes`
//! (backlog 844aa03d) reads a signed change back through it: the SIGNED
//! STEP, with [`from_signed`], never the packet's own metadata, which no
//! passkey covers.
//!
//! THE EFFECT IS ABOUT REACH, computed from the rows alone (David,
//! 2026-11-30, 616f60bb): a rule's reach is its scope while it is active
//! and nothing otherwise; an override's is its own scope while it stands
//! and the person's role rule once it is gone. Two scopes neither of which
//! contains the other both widen and narrow, and that is said as it is.
//!
//! TWO GRANTS MAY ANSWER ONE QUESTION (backlog 3845a405). Opening a packet
//! asks Create on `job`, every kind, and then on `job:<kind>`
//! (`boss_jobs::open_authority`). So a change to one kind's row carries
//! what stands on `job` too ([`EveryKind`]), and the effect is judged on
//! the answer the door gives with both. Where the other grants are not one
//! row to carry, the words judge the row alone and say so
//! ([`answered_elsewhere_too`]). A rule's words speak of the role, never of
//! each person who holds it, because a person's own override answers first.
//!
//! A change that moves no answer today may still be asked for when it
//! changes the row itself: a row that is gone no longer answers once what
//! stands behind it changes. It is `changes-nothing-today`, and says so.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::controls::{CREATE_JOB, Pair, READ_WORKFLOW_DRAFT};
use crate::types::{Action, PolicyRule, Resource, Scope, UserOverride, rule_id};

/// The protocol's kind.
pub const KIND: &str = "change-a-privilege";
/// The step a person signs. Its metadata is the change.
pub const SIGNED_STEP: &str = "authorise";
/// The step that waits for the write.
pub const APPLY_STEP: &str = "apply";
/// The rule the apply step's `written_by` names: the one caller the policy
/// service writes a signed change for.
pub const WRITER: &str = "rule:apply-a-signed-privilege-change";

/// The longest reason a packet takes, in characters.
pub const REASON_MAX: usize = 2000;
/// The most holders of a role a packet names; the count is always whole.
pub const HOLDERS_MAX: usize = 40;
/// The most holders the words name before saying how many more there are.
const HOLDERS_SAID: usize = 12;

/// The five changes an ordinary packet may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Op {
    RuleCreate,
    RuleEdit,
    RuleRetire,
    OverrideCreate,
    OverrideDelete,
}

impl Op {
    pub const ALL: [Self; 5] = [
        Self::RuleCreate,
        Self::RuleEdit,
        Self::RuleRetire,
        Self::OverrideCreate,
        Self::OverrideDelete,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RuleCreate => "rule-create",
            Self::RuleEdit => "rule-edit",
            Self::RuleRetire => "rule-retire",
            Self::OverrideCreate => "override-create",
            Self::OverrideDelete => "override-delete",
        }
    }

    pub fn is_rule(self) -> bool {
        matches!(self, Self::RuleCreate | Self::RuleEdit | Self::RuleRetire)
    }
}

/// What stands on Create on `job`, which opens a packet of every kind and
/// is asked before the grant on one kind. Carried by a change to a
/// `job:<kind>` create row and by no other ([`counts_every_kind`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EveryKind {
    /// The person's own live override on `job`; `null` in a rule's change,
    /// which is about no one person.
    #[serde(rename = "override")]
    pub row: Option<UserOverride>,
    /// The role's rule on `job`.
    pub role_rule: Option<PolicyRule>,
}

/// Whether Create on `job` answers for this row's question too.
pub fn counts_every_kind(resource: &Resource, action: Action) -> bool {
    action == CREATE_JOB.action() && resource.as_str().starts_with("job:")
}

/// What stands before the change, as it was read when the packet was filed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Before {
    Rule {
        /// The row under the rule's id, `null` when there is none.
        rule: Option<PolicyRule>,
        /// Who the registries say holds the role, at most [`HOLDERS_MAX`].
        role_holders: Vec<String>,
        role_holder_count: usize,
        /// Absent unless [`counts_every_kind`]. A packet that owes it and
        /// lacks it is refused, never read as "no such grant".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        every_kind: Option<EveryKind>,
    },
    Override {
        /// The live override, `null` when the person has none here.
        #[serde(rename = "override")]
        row: Option<UserOverride>,
        /// The person's role, which answers for them where no override does.
        role: Option<String>,
        /// That role's rule for the same action and resource.
        role_rule: Option<PolicyRule>,
        /// As in a rule's change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        every_kind: Option<EveryKind>,
    },
}

/// The one row the change leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum After {
    Rule {
        rule: PolicyRule,
    },
    Override {
        #[serde(rename = "override")]
        row: Option<UserOverride>,
    },
}

/// One privilege change and why it is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub op: Op,
    pub reason: String,
    pub before: Before,
    pub after: After,
}

/// Which way the change moves what somebody may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    Widens,
    Narrows,
    WidensAndNarrows,
    /// The row changes and the answer does not: the row that goes says what
    /// stands behind it, or `job` answers before it.
    ChangesNothingToday,
}

impl Effect {
    pub const ALL: [Self; 4] = [
        Self::Widens,
        Self::Narrows,
        Self::WidensAndNarrows,
        Self::ChangesNothingToday,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Widens => "widens",
            Self::Narrows => "narrows",
            Self::WidensAndNarrows => "widens-and-narrows",
            Self::ChangesNothingToday => "changes-nothing-today",
        }
    }

    fn sentence(self) -> &'static str {
        match self {
            Self::Widens => "This WIDENS access: it allows something refused today.",
            Self::Narrows => "This NARROWS access: it refuses something allowed today.",
            Self::WidensAndNarrows => {
                "This both WIDENS and NARROWS access: it allows some rows refused today and \
                 refuses some allowed today."
            }
            Self::ChangesNothingToday => {
                "This changes NO ANSWER today: what is allowed or refused now is the same after. \
                 Only the row changes."
            }
        }
    }
}

/// What [`Change::judge`] works out from the rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judged {
    pub effect: Effect,
    /// The one row the change names: a rule's id, or
    /// `<user>:<resource>:<action>` for an override.
    pub target: String,
    /// One plain sentence: who gains or loses what.
    pub headline: String,
    /// What the signer reads, as markdown.
    pub words: String,
}

impl Change {
    /// The one judgement of a change. Refuses anything that is not
    /// exactly one change with a reason and an effect.
    pub fn judge(&self) -> Result<Judged, String> {
        let reason = self.reason.trim();
        if reason.is_empty() {
            return Err("a privilege change needs a reason, and none was given".into());
        }
        if reason.chars().count() > REASON_MAX {
            return Err(format!("the reason is longer than {REASON_MAX} characters"));
        }
        match (&self.before, &self.after) {
            (
                Before::Rule {
                    rule,
                    role_holders,
                    role_holder_count,
                    every_kind,
                },
                After::Rule { rule: after },
            ) if self.op.is_rule() => {
                if role_holders.len() != (*role_holder_count).min(HOLDERS_MAX) {
                    return Err(
                        "the packet's list of who holds the role disagrees with its \
                                own count"
                            .into(),
                    );
                }
                self.judge_rule(
                    rule.as_ref(),
                    after,
                    (role_holders, *role_holder_count),
                    every_kind.as_ref(),
                )
            }
            (
                Before::Override {
                    row,
                    role,
                    role_rule,
                    every_kind,
                },
                After::Override { row: after },
            ) if !self.op.is_rule() => self.judge_override(
                row.as_ref(),
                role.as_deref(),
                role_rule.as_ref(),
                after.as_ref(),
                every_kind.as_ref(),
            ),
            _ => Err(format!(
                "`{}` names one kind of row and the packet's before and after hold another; a \
                 packet carries one change, to one rule or to one user override",
                self.op.as_str()
            )),
        }
    }

    fn judge_rule(
        &self,
        before: Option<&PolicyRule>,
        after: &PolicyRule,
        (holders, count): (&[String], usize),
        every_kind: Option<&EveryKind>,
    ) -> Result<Judged, String> {
        for rule in before.into_iter().chain([after]) {
            well_formed_rule(rule)?;
        }
        if before.is_some_and(|b| b.id != after.id) {
            return Err(
                "the before and after rows are two different rules; file one packet for each"
                    .into(),
            );
        }
        for id in holders {
            plain_name("role holder", id)?;
        }
        let live = before.filter(|b| b.active);
        let id = &after.id;
        match self.op {
            Op::RuleCreate if live.is_some() => {
                return Err(format!(
                    "rule {id} already exists; ask for `rule-edit` or `rule-retire`"
                ));
            }
            Op::RuleEdit | Op::RuleRetire if live.is_none() => {
                return Err(format!(
                    "there is no active rule {id} to change; ask for `rule-create`"
                ));
            }
            Op::RuleCreate | Op::RuleEdit if !after.active => {
                return Err(format!(
                    "`{}` leaves rule {id} inactive; ask for `rule-retire`",
                    self.op.as_str()
                ));
            }
            Op::RuleRetire
                if live.is_none_or(|b| {
                    after
                        != &PolicyRule {
                            active: false,
                            ..b.clone()
                        }
                }) =>
            {
                return Err(format!(
                    "`rule-retire` turns rule {id} off and changes nothing else about it"
                ));
            }
            _ => {}
        }
        if every_kind.is_some_and(|e| e.row.is_some()) {
            return Err("a rule's change carries one person's override on `job`".into());
        }
        let every_kind = every_kind_reach(
            every_kind,
            (&after.resource, after.action),
            None,
            Some(&after.role),
        )?;
        let row = (rule_reach(before), rule_reach(Some(after)));
        let (now, then) = (answered(&every_kind, &row.0), answered(&every_kind, &row.1));
        let effect = self.effect(&row, &now, &then)?;
        let written = match self.op {
            Op::RuleCreate => "is created",
            Op::RuleEdit => "is edited",
            _ => "is retired",
        };
        let held = match count {
            0 => "Nobody in the registries holds this role today".to_string(),
            n => {
                let said: Vec<String> = holders
                    .iter()
                    .take(HOLDERS_SAID)
                    .map(|h| format!("`{h}`"))
                    .collect();
                let more = n - said.len();
                let more = if more == 0 {
                    String::new()
                } else {
                    format!(", and {more} more")
                };
                format!("{n} hold this role today: {}{more}", said.join(", "))
            }
        };
        let now_words = match live {
            None => "no rule, so it is refused".to_string(),
            Some(_) => answer(&row.0),
        };
        let then_words = match self.op {
            Op::RuleRetire => "no rule, so it is refused".to_string(),
            _ => answer(&row.1),
        };
        Ok(self.said(
            effect,
            id.clone(),
            headline(
                &format!("Role {}", after.role),
                after.action,
                &after.resource,
                &now,
                &then,
            ),
            &[
                format!(
                    "Who: everyone whose role is `{}`, except a person whose own override answers \
                     instead. {}.",
                    after.role, held
                ),
                what(after.action, &after.resource, &every_kind),
                format!("Today: {}.", with_every_kind(&every_kind, &now_words)),
                format!("After: {}.", with_every_kind(&every_kind, &then_words)),
                effect_said(effect, after.action, &after.resource),
                format!(
                    "The one row written: rule `{id}` {written}. It holds until another change."
                ),
            ],
        ))
    }

    fn judge_override(
        &self,
        before: Option<&UserOverride>,
        role: Option<&str>,
        role_rule: Option<&PolicyRule>,
        after: Option<&UserOverride>,
        every_kind: Option<&EveryKind>,
    ) -> Result<Judged, String> {
        let row = match (self.op, before, after) {
            (Op::OverrideCreate, None, Some(row)) | (Op::OverrideDelete, Some(row), None) => row,
            (Op::OverrideCreate, Some(old), _) => {
                return Err(format!(
                    "{} already has an override for {} on {} (`{}`); delete it with its own \
                     packet first",
                    old.user_id,
                    old.action.as_str(),
                    old.resource,
                    old.id
                ));
            }
            (Op::OverrideDelete, None, _) => {
                return Err("there is no live override to delete".into());
            }
            _ => {
                return Err(format!(
                    "`{}` and the packet's before and after rows do not describe one change",
                    self.op.as_str()
                ));
            }
        };
        plain_name("user", &row.user_id)?;
        plain_name("override id", &row.id)?;
        plain_name("resource", row.resource.as_str())?;
        plain_scope(&row.scope)?;
        if self.op == Op::OverrideCreate && row.reason != self.reason {
            return Err("the override's reason is not the packet's reason".into());
        }
        if let Some(role) = role {
            plain_name("role", role)?;
        }
        if let Some(rule) = role_rule {
            well_formed_rule(rule)?;
            if role.map(|r| rule_id(r, &row.resource, row.action)) != Some(rule.id.clone()) {
                return Err(format!(
                    "rule {} is not what {}'s role holds for {} on {}",
                    rule.id,
                    row.user_id,
                    row.action.as_str(),
                    row.resource
                ));
            }
        }
        let by_role = rule_reach(role_rule);
        let own_ends = every_kind_ends(every_kind, after, &by_role);
        let every_kind = every_kind_reach(
            every_kind,
            (&row.resource, row.action),
            Some(&row.user_id),
            role,
        )?;
        let reach = |o: Option<&UserOverride>| o.map_or(by_role.clone(), |o| o.scope.clone());
        let rows = (reach(before), reach(after));
        let (now, then) = (
            answered(&every_kind, &rows.0),
            answered(&every_kind, &rows.1),
        );
        let effect = self.effect(&rows, &now, &then)?;
        let role_words = match role {
            None => "it has no role, so it is refused".to_string(),
            Some(role) if by_role == Scope::None => {
                format!("its role `{role}` does not allow this, so it is refused")
            }
            Some(role) => format!("its role `{role}` answers: {}", answer(&by_role)),
        };
        let until = |o: &UserOverride| {
            o.expires_at.map_or_else(
                || "with no end date".to_string(),
                |at| format!("until {}", at.to_rfc3339()),
            )
        };
        let own = |o: &UserOverride| format!("its own override answers: {}", answer(&o.scope));
        let written = match self.op {
            Op::OverrideCreate => format!("is created, {}", until(row)),
            _ => format!("is deleted; it stood {}", until(row)),
        };
        Ok(self.said(
            effect,
            format!("{}:{}:{}", row.user_id, row.resource, row.action.as_str()),
            headline(&row.user_id, row.action, &row.resource, &now, &then),
            &[
                format!("Who: `{}`, and nobody else.", row.user_id),
                what(row.action, &row.resource, &every_kind) + &own_ends,
                format!(
                    "Today: {}.",
                    with_every_kind(&every_kind, &before.map_or(role_words.clone(), own))
                ),
                format!(
                    "After: {}.",
                    with_every_kind(&every_kind, &after.map_or(role_words, own))
                ),
                effect_said(effect, row.action, &row.resource),
                format!("The one row written: override `{}` {written}.", row.id),
            ],
        ))
    }

    /// The effect of the row's change, from the answer before and after it.
    /// An unmoved answer is a change only when the row goes or says
    /// something else: anything less asks for nothing.
    fn effect(&self, row: &(Scope, Scope), now: &Scope, then: &Scope) -> Result<Effect, String> {
        let goes = matches!(self.op, Op::RuleRetire | Op::OverrideDelete);
        match (then.contains(now), now.contains(then)) {
            (true, true) if goes || row.0 != row.1 => Ok(Effect::ChangesNothingToday),
            (true, true) => Err(format!(
                "this changes nothing anyone may do: the answer today and after is the same ({})",
                answer(now)
            )),
            (true, false) => Ok(Effect::Widens),
            (false, true) => Ok(Effect::Narrows),
            (false, false) => Ok(Effect::WidensAndNarrows),
        }
    }

    fn said(&self, effect: Effect, target: String, headline: String, lines: &[String]) -> Judged {
        let mut words = format!("**{headline}.**\n\n");
        for line in lines {
            words.push_str(&format!("- {line}\n"));
        }
        // The filer's text, drawn as text: one line, in a code span, so it
        // can add no line, link or emphasis of its own to what is signed.
        let reason: Vec<&str> = self.reason.split_whitespace().collect();
        words.push_str(&format!(
            "- Why, in the filer's words: `{}`",
            reason.join(" ").replace('`', "'")
        ));
        Judged {
            effect,
            target,
            headline,
            words,
        }
    }

    /// The metadata a filing carries. Judged first, so nothing that is not
    /// one change can be rendered.
    pub fn metadata(&self) -> Result<Value, String> {
        let judged = self.judge()?;
        Ok(json!({
            "op": self.op,
            "target": judged.target,
            "effect": judged.effect,
            "reason": self.reason,
            "before": self.before,
            "after": self.after,
            "headline": judged.headline,
            "context_md": judged.words,
        }))
    }
}

/// Every key [`Change::metadata`] writes. The protocol copies each one onto
/// the step a person signs when the packet is filed.
pub const KEYS: [&str; 8] = [
    "op",
    "target",
    "effect",
    "reason",
    "before",
    "after",
    "headline",
    "context_md",
];

/// Read a change off the metadata of the step a person signs, and refuse
/// one whose words are not the words its rows make. Strict: an extra key
/// inside a row, a list of rows, or a missing part is refused.
pub fn from_signed(metadata: &Value) -> Result<(Change, Judged), String> {
    fn part<T: Serialize + for<'de> Deserialize<'de>>(md: &Value, key: &str) -> Result<T, String> {
        let raw = md
            .get(key)
            .ok_or_else(|| format!("the step carries no `{key}`"))?;
        let read: T = serde_json::from_value(raw.clone())
            .map_err(|_| format!("`{key}` is not one row or one word this protocol takes"))?;
        // A key serde drops without a word is a key the signer read and
        // nobody applies.
        if serde_json::to_value(&read).ok().as_ref() != Some(raw) {
            return Err(format!("`{key}` holds more than the one change it may"));
        }
        Ok(read)
    }
    let change = Change {
        op: part(metadata, "op")?,
        reason: part(metadata, "reason")?,
        before: part(metadata, "before")?,
        after: part(metadata, "after")?,
    };
    let judged = change.judge()?;
    for (key, is) in [
        ("target", judged.target.as_str()),
        ("effect", judged.effect.as_str()),
        ("headline", judged.headline.as_str()),
        ("context_md", judged.words.as_str()),
    ] {
        if metadata.get(key).and_then(Value::as_str) != Some(is) {
            return Err(format!(
                "`{key}` does not say what the before and after rows do; the rows make it: {is}"
            ));
        }
    }
    Ok((change, judged))
}

/// How the live row differs from the one that was signed, or `None` when
/// it stands as it was. Who holds a role may change without moving the
/// rule, so the holder list is not compared.
pub fn moved(signed: &Before, live: &Before) -> Option<String> {
    let row = |v: Option<Value>| v.map_or("no row".to_string(), |v| v.to_string());
    let differs = |what: &str, was: Option<Value>, is: Option<Value>| {
        (was != is).then(|| format!("{what} was {} and is now {}", row(was), row(is)))
    };
    let every_kind = |was: &Option<EveryKind>, is: &Option<EveryKind>| {
        differs(
            "what answers for every kind",
            was.as_ref().map(|r| json!(r)),
            is.as_ref().map(|r| json!(r)),
        )
    };
    match (signed, live) {
        (
            Before::Rule {
                rule: was,
                every_kind: was_every,
                ..
            },
            Before::Rule {
                rule: is,
                every_kind: is_every,
                ..
            },
        ) => differs(
            "the rule",
            was.as_ref().map(|r| json!(r)),
            is.as_ref().map(|r| json!(r)),
        )
        .or_else(|| every_kind(was_every, is_every)),
        (
            Before::Override {
                row: was,
                role: was_role,
                role_rule: was_rule,
                every_kind: was_every,
            },
            Before::Override {
                row: is,
                role: is_role,
                role_rule: is_rule,
                every_kind: is_every,
            },
        ) => differs(
            "the override",
            was.as_ref().map(|r| json!(r)),
            is.as_ref().map(|r| json!(r)),
        )
        .or_else(|| {
            differs(
                "the role",
                was_role.as_ref().map(|r| json!(r)),
                is_role.as_ref().map(|r| json!(r)),
            )
        })
        .or_else(|| {
            differs(
                "the role's rule",
                was_rule.as_ref().map(|r| json!(r)),
                is_rule.as_ref().map(|r| json!(r)),
            )
        })
        .or_else(|| every_kind(was_every, is_every)),
        _ => Some("the packet is about one kind of row and the live read is of another".into()),
    }
}

fn rule_reach(rule: Option<&PolicyRule>) -> Scope {
    rule.filter(|r| r.active)
        .map_or(Scope::None, |r| r.scope.clone())
}

/// What Create on `job` allows here, or `None` for a row it does not answer
/// for. A packet that owes the reading and lacks it is refused: "not read"
/// is not "no such grant".
fn every_kind_reach(
    carried: Option<&EveryKind>,
    (resource, action): (&Resource, Action),
    user: Option<&str>,
    role: Option<&str>,
) -> Result<Option<Scope>, String> {
    let every = match (counts_every_kind(resource, action), carried) {
        (false, None) => return Ok(None),
        (true, Some(every)) => every,
        (true, None) => {
            return Err(format!(
                "the packet does not carry what `create` on `job`, every kind, allows, and that \
                 opens {resource} too; file a new one"
            ));
        }
        (false, Some(_)) => {
            return Err(format!(
                "`create` on `job`, every kind, does not answer for {} on {resource}",
                action.as_str()
            ));
        }
    };
    if let Some(own) = &every.row {
        plain_name("override id", &own.id)?;
        plain_scope(&own.scope)?;
        if Some(own.user_id.as_str()) != user
            || own.resource != CREATE_JOB.resource()
            || own.action != CREATE_JOB.action()
        {
            return Err(format!(
                "override {} is not this person's for create on job",
                own.id
            ));
        }
    }
    if let Some(rule) = &every.role_rule {
        well_formed_rule(rule)?;
        if role.map(|r| rule_id(r, &CREATE_JOB.resource(), CREATE_JOB.action()))
            != Some(rule.id.clone())
        {
            return Err(format!(
                "rule {} is not this role's for create on job",
                rule.id
            ));
        }
    }
    let by_role = rule_reach(every.role_rule.as_ref());
    Ok(Some(
        every.row.as_ref().map_or(by_role, |o| o.scope.clone()),
    ))
}

/// When the person's own override on `job` ends, and what answers then
/// (backlog 758902bf): the packet knows the date, and a signer who is not
/// told it reads a grant or a refusal for a while as one that stays. Empty
/// where there is no such override, or it has no end date. `after` is the
/// row this packet leaves, which has an end date of its own, and `by_role`
/// what the role allows on this kind where no row stands.
fn every_kind_ends(
    carried: Option<&EveryKind>,
    after: Option<&UserOverride>,
    by_role: &Scope,
) -> String {
    let own = carried.and_then(|every| Some((every, every.row.as_ref()?)));
    let Some((every, own, at)) = own.and_then(|(e, o)| Some((e, o, o.expires_at?))) else {
        return String::new();
    };
    // Where the role holds no kind, what is left to answer is the row this
    // packet leaves, while it stands: a row that ended by then, or that this
    // packet deletes, answers nothing.
    let standing = after.filter(|row| row.is_active_at(at));
    let from_then = match (rule_reach(every.role_rule.as_ref()), standing) {
        (Scope::None, Some(row)) => {
            let until = row.expires_at.map_or(String::new(), |ends| {
                format!(" until {}", ends.to_rfc3339())
            });
            format!("no grant on every kind is left, so this row answers{until}")
        }
        (Scope::None, None) => format!(
            "no grant on every kind is left and this row does not stand, so their role answers \
             for this kind: {}",
            answer(by_role)
        ),
        (scope, _) => format!("their role answers for every kind: {}", answer(&scope)),
    };
    format!(
        " This person's own override on `job`, which says {}, ends {}; from then {from_then}.",
        answer(&own.scope),
        at.to_rfc3339(),
    )
}

/// The door's answer: Create on `job` when it allows, else the row.
fn answered(every_kind: &Option<Scope>, row: &Scope) -> Scope {
    match every_kind {
        Some(scope) if *scope != Scope::None => scope.clone(),
        _ => row.clone(),
    }
}

/// `Today:` and `After:`, with the grant that answers named first.
fn with_every_kind(every_kind: &Option<Scope>, row: &str) -> String {
    match every_kind {
        Some(scope) if *scope != Scope::None => {
            format!(
                "`create` on `job` answers: {}. Without that grant: {row}",
                answer(scope)
            )
        }
        _ => row.to_string(),
    }
}

/// The other grants that answer a row's question where no one row holds
/// them, so the packet cannot carry what they say today.
fn answered_elsewhere_too(resource: &Resource, action: Action) -> Option<&'static str> {
    let is = |pair: Pair| *resource == pair.resource() && action == pair.action();
    if is(CREATE_JOB) {
        return Some(
            "This judges the grant on every kind alone. A kind granted by its own `job:<kind>` \
             row is opened by that row too, and stays open where this says refused.",
        );
    }
    is(READ_WORKFLOW_DRAFT).then_some(
        "This judges this grant alone. Whoever holds `create`, `update` or `publish` on \
         `workflow` reads a draft too, and may where this says refused.",
    )
}

fn what(action: Action, resource: &Resource, every_kind: &Option<Scope>) -> String {
    let what = format!("What: `{}` on `{resource}`.", action.as_str());
    let also = match every_kind {
        Some(Scope::None) => Some(
            "`create` on `job`, which would open this kind too, is not held here, so this row \
             answers.",
        ),
        Some(_) => Some(
            "`create` on `job` opens every kind, is held here and is asked first, so this row \
             does not answer while that grant stands.",
        ),
        None => answered_elsewhere_too(resource, action),
    };
    also.map_or(what.clone(), |also| format!("{what} {also}"))
}

fn effect_said(effect: Effect, action: Action, resource: &Resource) -> String {
    match answered_elsewhere_too(resource, action) {
        Some(_) => format!("By this grant alone: {}", effect.sentence()),
        None => effect.sentence().to_string(),
    }
}

/// What a caller is told at this scope.
fn answer(scope: &Scope) -> String {
    match scope {
        Scope::None => "refused".to_string(),
        other => format!("allowed, {}", rows(other)),
    }
}

fn rows(scope: &Scope) -> String {
    match scope {
        Scope::None => "no rows".into(),
        Scope::Self_ => "only rows the caller owns".into(),
        Scope::Territory => "rows of accounts on the caller's account team".into(),
        Scope::Team => "rows the caller or a direct report owns".into(),
        Scope::Department(d) => format!("rows of the {d} department"),
        Scope::All => "every row".into(),
    }
}

fn headline(who: &str, action: Action, resource: &Resource, now: &Scope, then: &Scope) -> String {
    let what = format!("{} on {resource}", action.as_str());
    match (now, then) {
        (now, then) if now == then => {
            format!(
                "{who}: {what} is the same today and after ({})",
                answer(now)
            )
        }
        (Scope::None, then) => format!("{who} gains {what}: {}", rows(then)),
        (now, Scope::None) => format!("{who} loses {what} (today: {})", rows(now)),
        (now, then) => format!("{who}: {what} goes from {} to {}", rows(now), rows(then)),
    }
}

fn well_formed_rule(rule: &PolicyRule) -> Result<(), String> {
    crate::types::refuse_ambiguous_role(&rule.role)?;
    plain_name("role", &rule.role)?;
    plain_name("resource", rule.resource.as_str())?;
    plain_scope(&rule.scope)?;
    let derived = rule_id(&rule.role, &rule.resource, rule.action);
    if rule.id != derived {
        return Err(format!(
            "rule id {} is not {derived}, the role, resource and action it carries",
            rule.id
        ));
    }
    Ok(())
}

fn plain_scope(scope: &Scope) -> Result<(), String> {
    match scope {
        Scope::Department(d) => plain_name("department", d),
        _ => Ok(()),
    }
}

/// A name a person can read and that cannot carry text of its own into
/// the words: the characters every id, role and resource here is made of.
fn plain_name(what: &str, name: &str) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_.:@+".contains(c);
    if name.is_empty() || name.len() > 200 || !name.chars().all(plain) {
        return Err(format!(
            "{what} {name:?} is not a plain name: letters, digits and - _ . : @ + only, at most \
             200 of them"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHY: &str = "A recorded car probe reads the active pool rows, never their history";

    fn rule(role: &str, scope: Scope, active: bool) -> PolicyRule {
        PolicyRule {
            active,
            ..PolicyRule::new(role, Resource::new("pool-active"), Action::Read, scope)
        }
    }

    fn before_rule(rule: Option<PolicyRule>) -> Before {
        Before::Rule {
            rule,
            role_holders: vec!["emp-audit".into()],
            role_holder_count: 1,
            every_kind: None,
        }
    }

    fn over(scope: Scope) -> UserOverride {
        UserOverride {
            id: "probe-reader-reads-active-pools".into(),
            user_id: "automation:run-car-probe-reader".into(),
            resource: Resource::new("pool-active"),
            action: Action::Read,
            scope,
            reason: WHY.into(),
            expires_at: None,
        }
    }

    fn before_override(row: Option<UserOverride>, role_rule: Option<PolicyRule>) -> Before {
        Before::Override {
            row,
            role: Some("audit-readonly".into()),
            role_rule,
            every_kind: None,
        }
    }

    /// The first real packet's shape (backlog 32258e45).
    fn probe_reader() -> Change {
        Change {
            op: Op::OverrideCreate,
            reason: WHY.into(),
            before: before_override(None, None),
            after: After::Override {
                row: Some(over(Scope::All)),
            },
        }
    }

    fn on_rule(op: Op, before: Option<PolicyRule>, after: PolicyRule) -> Change {
        Change {
            op,
            reason: WHY.into(),
            before: before_rule(before),
            after: After::Rule { rule: after },
        }
    }

    #[test]
    fn the_probe_readers_grant_says_who_gains_what() {
        let judged = probe_reader().judge().unwrap();
        assert_eq!(judged.effect, Effect::Widens);
        assert_eq!(
            judged.target,
            "automation:run-car-probe-reader:pool-active:read"
        );
        assert_eq!(
            judged.headline,
            "automation:run-car-probe-reader gains read on pool-active: every row"
        );
        for line in [
            "- Who: `automation:run-car-probe-reader`, and nobody else.",
            "- Today: its role `audit-readonly` does not allow this, so it is refused.",
            "- After: its own override answers: allowed, every row.",
            "- This WIDENS access",
            "is created, with no end date.",
            WHY,
        ] {
            assert!(judged.words.contains(line), "{line}\n{}", judged.words);
        }
    }

    #[test]
    fn a_rule_change_says_its_effect_from_the_rows() {
        use Scope::{All, Department, Self_, Team};
        let role = "audit-readonly";
        for (op, now, then, effect) in [
            (Op::RuleCreate, None, rule(role, All, true), Effect::Widens),
            // An inactive row is no grant, so writing over it is a create.
            (
                Op::RuleCreate,
                Some(rule(role, All, false)),
                rule(role, Self_, true),
                Effect::Widens,
            ),
            (
                Op::RuleEdit,
                Some(rule(role, Self_, true)),
                rule(role, Team, true),
                Effect::Widens,
            ),
            (
                Op::RuleEdit,
                Some(rule(role, All, true)),
                rule(role, Scope::None, true),
                Effect::Narrows,
            ),
            (
                Op::RuleEdit,
                Some(rule(role, Department("legal".into()), true)),
                rule(role, Department("it".into()), true),
                Effect::WidensAndNarrows,
            ),
            (
                Op::RuleRetire,
                Some(rule(role, All, true)),
                rule(role, All, false),
                Effect::Narrows,
            ),
        ] {
            let judged = on_rule(op, now, then).judge().unwrap();
            assert_eq!(judged.effect, effect, "{op:?}: {}", judged.words);
            assert!(judged.words.contains("1 hold this role today: `emp-audit`"));
        }
    }

    /// An override is judged against what the person's ROLE answers, so
    /// ending a deny widens and a scope below the role's narrows.
    #[test]
    fn an_override_is_judged_against_the_role_behind_it() {
        let role_allows = || Some(rule("audit-readonly", Scope::All, true));
        let deny = Change {
            after: After::Override {
                row: Some(over(Scope::None)),
            },
            before: before_override(None, role_allows()),
            ..probe_reader()
        };
        assert_eq!(deny.judge().unwrap().effect, Effect::Narrows);
        let below = Change {
            after: After::Override {
                row: Some(over(Scope::Self_)),
            },
            before: before_override(None, role_allows()),
            ..probe_reader()
        };
        assert_eq!(below.judge().unwrap().effect, Effect::Narrows);
        let end_the_deny = Change {
            op: Op::OverrideDelete,
            before: before_override(Some(over(Scope::None)), role_allows()),
            after: After::Override { row: None },
            ..probe_reader()
        };
        let judged = end_the_deny.judge().unwrap();
        assert_eq!(judged.effect, Effect::Widens);
        assert!(judged.words.contains("is deleted"), "{}", judged.words);
    }

    #[test]
    fn no_reason_and_no_effect_are_refused() {
        let blank = Change {
            reason: " \n".into(),
            ..probe_reader()
        };
        assert!(blank.judge().unwrap_err().contains("needs a reason"));
        let same = on_rule(
            Op::RuleEdit,
            Some(rule("r", Scope::All, true)),
            rule("r", Scope::All, true),
        );
        assert!(same.judge().unwrap_err().contains("changes nothing"));
        let already = Change {
            before: before_override(None, Some(rule("audit-readonly", Scope::All, true))),
            ..probe_reader()
        };
        assert!(already.judge().unwrap_err().contains("changes nothing"));
    }

    fn opens(resource: Resource) -> PolicyRule {
        PolicyRule::new("filer", resource, Action::Create, Scope::All)
    }

    /// A change to who may open packets of one kind, over the role's rule
    /// on `job`.
    fn on_kind(op: Op, on_job: Option<PolicyRule>) -> Change {
        let row = opens(Resource::job_of_kind("x"));
        let (before, after) = match op {
            Op::RuleCreate => (None, row),
            _ => {
                let off = PolicyRule {
                    active: false,
                    ..row.clone()
                };
                (Some(row), off)
            }
        };
        Change {
            op,
            reason: WHY.into(),
            before: Before::Rule {
                rule: before,
                role_holders: vec![],
                role_holder_count: 0,
                every_kind: Some(EveryKind {
                    row: None,
                    role_rule: on_job,
                }),
            },
            after: After::Rule { rule: after },
        }
    }

    /// Create on `job` opens every kind and is asked first, so one kind's
    /// row neither gives nor takes anything beside it (backlog 3845a405).
    /// `boss-jobs` holds the same words to the door's own answer.
    #[test]
    fn one_kinds_row_is_judged_with_the_grant_on_every_kind() {
        for (op, effect) in [
            (Op::RuleCreate, Effect::Widens),
            (Op::RuleRetire, Effect::Narrows),
        ] {
            let alone = on_kind(op, None).judge().unwrap();
            assert_eq!(alone.effect, effect);
            let line = "is not held here, so this row answers";
            assert!(alone.words.contains(line), "{}", alone.words);

            let both = on_kind(op, Some(opens(Resource::job())));
            let judged = both.judge().unwrap();
            assert_eq!(judged.effect, Effect::ChangesNothingToday);
            assert_eq!(
                judged.headline,
                "Role filer: create on job:x is the same today and after (allowed, every row)"
            );
            for line in [
                "is held here and is asked first",
                "`create` on `job` answers: allowed, every row. Without that grant: no rule, so \
                 it is refused.",
                "This changes NO ANSWER today",
            ] {
                assert!(judged.words.contains(line), "{line}\n{}", judged.words);
            }
            assert_eq!(from_signed(&both.metadata().unwrap()).unwrap().0, both);
        }
    }

    /// A packet that does not say what `job` allows is refused, never read
    /// as one where it allows nothing; nor may it carry another's row, or
    /// one that does not answer for the change.
    #[test]
    fn a_missing_or_foreign_grant_on_every_kind_is_refused() {
        let good = on_kind(Op::RuleRetire, None).metadata().unwrap();
        let mut older = good.clone();
        let before = older["before"].as_object_mut().unwrap();
        before.remove("every_kind").expect("the packet carries it");
        let why = from_signed(&older).unwrap_err();
        assert!(
            why.contains("does not carry what `create` on `job`"),
            "{why}"
        );
        let mut null = good.clone();
        null["before"]["every_kind"] = Value::Null;
        assert!(from_signed(&null).unwrap_err().contains("`before`"));

        let mut elsewhere = probe_reader().metadata().unwrap();
        elsewhere["before"]["every_kind"] = good["before"]["every_kind"].clone();
        let why = from_signed(&elsewhere).unwrap_err();
        assert!(
            why.contains("does not answer for read on pool-active"),
            "{why}"
        );

        let other_role = PolicyRule::new("other", Resource::job(), Action::Create, Scope::All);
        for foreign in [other_role, opens(Resource::new("asset"))] {
            let why = on_kind(Op::RuleRetire, Some(foreign)).judge().unwrap_err();
            assert!(why.contains("is not this role's"), "{why}");
        }

        let own = |user: &str, resource, action| UserOverride {
            user_id: user.into(),
            resource,
            action,
            ..over(Scope::All)
        };
        let reader = "automation:run-car-probe-reader";
        let deny_one = |on_job: UserOverride| Change {
            op: Op::OverrideCreate,
            reason: WHY.into(),
            before: Before::Override {
                row: None,
                role: None,
                role_rule: None,
                every_kind: Some(EveryKind {
                    row: Some(on_job),
                    role_rule: None,
                }),
            },
            after: After::Override {
                row: Some(own(reader, Resource::job_of_kind("x"), Action::Create)),
            },
        };
        let held = own(reader, Resource::job(), Action::Create);
        let judged = deny_one(held.clone()).judge().unwrap();
        assert_eq!(judged.effect, Effect::ChangesNothingToday);
        for foreign in [
            own("emp-else", Resource::job(), Action::Create),
            own(reader, Resource::new("asset"), Action::Create),
            own(reader, Resource::job(), Action::Read),
        ] {
            let why = deny_one(foreign).judge().unwrap_err();
            assert!(why.contains("is not this person's"), "{why}");
        }
        // A rule's change is about no one person.
        let mut personal = on_kind(Op::RuleRetire, None);
        if let Before::Rule {
            every_kind: Some(every),
            ..
        } = &mut personal.before
        {
            every.row = Some(held);
        }
        assert!(personal.judge().unwrap_err().contains("one person's"));
    }

    /// Backlog 758902bf: a person's own override on `job` may be for a while,
    /// a grant or a refusal, and the signer is told when it ends and what
    /// answers after it.
    #[test]
    fn the_end_of_a_standing_override_on_every_kind_is_said() {
        let words = |scope: Scope, expires_at, by_role: Option<Scope>| {
            let own = |resource, scope, expires_at| UserOverride {
                resource,
                action: Action::Create,
                expires_at,
                ..over(scope)
            };
            let before = Before::Override {
                row: None,
                role: Some("audit-readonly".into()),
                role_rule: None,
                every_kind: Some(EveryKind {
                    row: Some(own(Resource::job(), scope, expires_at)),
                    role_rule: by_role.map(|scope| {
                        PolicyRule::new("audit-readonly", Resource::job(), Action::Create, scope)
                    }),
                }),
            };
            Change {
                op: Op::OverrideCreate,
                reason: WHY.into(),
                before,
                after: After::Override {
                    row: Some(own(Resource::job_of_kind("x"), Scope::All, None)),
                },
            }
            .judge()
            .unwrap()
            .words
        };
        let ends = "2027-01-18T00:00:00Z".parse().unwrap();
        for scope in [Scope::All, Scope::None] {
            let said = words(scope.clone(), Some(ends), Some(Scope::Self_));
            let line = format!(
                "own override on `job`, which says {}, ends 2027-01-18T00:00:00+00:00; from then \
                 their role answers for every kind: {}.",
                answer(&scope),
                answer(&Scope::Self_)
            );
            assert!(said.contains(&line), "{said}");
            assert!(!words(scope.clone(), None, None).contains("own override on `job`"));
            // A lasting grant is not told as a refusal.
            for by_role in [None, Some(Scope::None)] {
                let said = words(scope.clone(), Some(ends), by_role);
                assert!(
                    said.contains("from then no grant on every kind is left, so this row answers."),
                    "{said}"
                );
            }
        }
    }

    /// Two clocks (review 64769139 of car a1be4f98): the row being signed
    /// has an end date too, so what answers when the wider override ends is
    /// this row only while this row stands, and never once it is deleted.
    #[test]
    fn the_row_is_said_to_answer_only_while_it_stands() {
        let wide_ends: chrono::DateTime<chrono::Utc> = "2027-01-18T00:00:00Z".parse().unwrap();
        let day = chrono::Duration::days(1);
        let words =
            |op, row_ends: Option<chrono::DateTime<chrono::Utc>>, on_kind: Option<Scope>| {
                let kind = Resource::job_of_kind("x");
                let own = |resource, expires_at| UserOverride {
                    resource,
                    action: Action::Create,
                    expires_at,
                    ..over(Scope::All)
                };
                let row = own(kind.clone(), row_ends);
                let (before, after) = match op {
                    Op::OverrideCreate => (None, Some(row)),
                    _ => (Some(row), None),
                };
                Change {
                    op,
                    reason: WHY.into(),
                    before: Before::Override {
                        row: before,
                        role: Some("audit-readonly".into()),
                        role_rule: on_kind.map(|scope| {
                            PolicyRule::new("audit-readonly", kind, Action::Create, scope)
                        }),
                        every_kind: Some(EveryKind {
                            row: Some(own(Resource::job(), Some(wide_ends))),
                            role_rule: None,
                        }),
                    },
                    after: After::Override { row: after },
                }
                .judge()
                .unwrap()
                .words
            };
        let stands = "is left, so this row answers";
        let gone = |scope: &Scope| {
            format!(
                "is left and this row does not stand, so their role answers for this kind: {}.",
                answer(scope)
            )
        };
        for op in [Op::OverrideCreate, Op::OverrideDelete] {
            for (row_ends, line) in [
                (None, "answers."),
                (
                    Some(wide_ends + day),
                    "answers until 2027-01-19T00:00:00+00:00.",
                ),
                (Some(wide_ends), ""),
                (Some(wide_ends - day), ""),
            ] {
                for on_kind in [None, Some(Scope::Self_)] {
                    let said = words(op, row_ends, on_kind.clone());
                    if op == Op::OverrideCreate && !line.is_empty() {
                        assert!(said.contains(&format!("so this row {line}")), "{said}");
                    } else {
                        assert!(!said.contains(stands), "{said}");
                        let left = on_kind.unwrap_or(Scope::None);
                        assert!(said.contains(&gone(&left)), "{said}");
                    }
                }
            }
        }
    }

    /// Where the other grants are not one row the packet can carry, the
    /// words say they judge this one alone.
    #[test]
    fn a_grant_others_answer_beside_is_judged_alone_and_says_so() {
        for (resource, action, also) in [
            (Resource::job(), Action::Create, "its own `job:<kind>` row"),
            (
                Resource::workflow_draft(),
                Action::Read,
                "`create`, `update` or `publish` on `workflow`",
            ),
        ] {
            let row = PolicyRule::new("filer", resource, action, Scope::All);
            let words = on_rule(Op::RuleCreate, None, row).judge().unwrap().words;
            for line in [also, "- By this grant alone: This WIDENS access"] {
                assert!(words.contains(line), "{line}\n{words}");
            }
        }
        for (resource, action) in [
            (Resource::job(), Action::Read),
            (Resource::job_of_kind("x"), Action::Read),
            (Resource::workflow_draft(), Action::Update),
        ] {
            let row = PolicyRule::new("filer", resource, action, Scope::All);
            let words = on_rule(Op::RuleCreate, None, row).judge().unwrap().words;
            assert!(!words.contains("alone"), "{words}");
        }
    }

    /// A person's own override answers before their role's rule, so a
    /// rule's words are about the role.
    #[test]
    fn a_rules_words_do_not_speak_for_a_person_with_an_override() {
        let retire = on_rule(
            Op::RuleRetire,
            Some(rule("bookkeeper", Scope::All, true)),
            rule("bookkeeper", Scope::All, false),
        );
        let judged = retire.judge().unwrap();
        assert_eq!(
            judged.headline,
            "Role bookkeeper loses read on pool-active (today: every row)"
        );
        let who = "- Who: everyone whose role is `bookkeeper`, except a person whose own \
                   override answers instead. 1 hold this role today: `emp-audit`.";
        assert!(judged.words.contains(who), "{}", judged.words);
    }

    /// An override equal to its role's rule still answers once the role is
    /// narrowed, so it can go while it changes nothing; writing it cannot
    /// be asked for, because that asks for nothing (backlog 3845a405).
    #[test]
    fn a_row_that_moves_no_answer_can_go_and_not_come() {
        let role = || Some(rule("audit-readonly", Scope::All, true));
        let delete = Change {
            op: Op::OverrideDelete,
            before: before_override(Some(over(Scope::All)), role()),
            after: After::Override { row: None },
            ..probe_reader()
        };
        let judged = delete.judge().unwrap();
        assert_eq!(judged.effect, Effect::ChangesNothingToday);
        assert_eq!(
            judged.headline,
            "automation:run-car-probe-reader: read on pool-active is the same today and after \
             (allowed, every row)"
        );
        for line in [
            "- Today: its own override answers: allowed, every row.",
            "- After: its role `audit-readonly` answers: allowed, every row.",
            "- This changes NO ANSWER today",
            "is deleted",
        ] {
            assert!(judged.words.contains(line), "{line}\n{}", judged.words);
        }
        assert_eq!(from_signed(&delete.metadata().unwrap()).unwrap().0, delete);

        let deny = |active| rule("r", Scope::None, active);
        let retire = on_rule(Op::RuleRetire, Some(deny(true)), deny(false));
        let judged = retire.judge().unwrap();
        assert_eq!(judged.effect, Effect::ChangesNothingToday);
        assert!(
            judged.headline.ends_with("(refused)"),
            "{}",
            judged.headline
        );
        let write = on_rule(Op::RuleCreate, None, deny(true));
        assert!(write.judge().unwrap_err().contains("changes nothing"));
    }

    #[test]
    fn an_op_that_does_not_fit_the_row_is_refused() {
        let all = |active| rule("r", Scope::All, active);
        for (op, now, then, says) in [
            (Op::RuleCreate, Some(all(true)), all(true), "already exists"),
            (Op::RuleEdit, None, all(true), "no active rule"),
            (
                Op::RuleRetire,
                Some(all(false)),
                all(false),
                "no active rule",
            ),
            (Op::RuleEdit, Some(all(true)), all(false), "rule-retire"),
            (
                Op::RuleRetire,
                Some(all(true)),
                rule("r", Scope::Self_, false),
                "nothing else",
            ),
        ] {
            let why = on_rule(op, now, then).judge().unwrap_err();
            assert!(why.contains(says), "{op:?}: {why}");
        }
        let twice = Change {
            before: before_override(Some(over(Scope::Self_)), None),
            ..probe_reader()
        };
        assert!(twice.judge().unwrap_err().contains("already has"));
    }

    #[test]
    fn two_changes_in_one_packet_are_refused() {
        let two_rules = on_rule(
            Op::RuleEdit,
            Some(rule("a", Scope::All, true)),
            rule("b", Scope::Self_, true),
        );
        assert!(
            two_rules
                .judge()
                .unwrap_err()
                .contains("one packet for each")
        );
        let mixed = Change {
            after: After::Override {
                row: Some(over(Scope::All)),
            },
            ..on_rule(Op::RuleCreate, None, rule("a", Scope::All, true))
        };
        assert!(mixed.judge().unwrap_err().contains("one change"));

        let good = probe_reader().metadata().unwrap();
        let both = json!({
            "override": over(Scope::All), "rule": rule("a", Scope::All, true),
        });
        for after in [json!([good["after"], good["after"]]), both] {
            let mut md = good.clone();
            md["after"] = after;
            assert!(from_signed(&md).unwrap_err().contains("`after`"));
        }
        // A second thing hidden inside the one row.
        let mut md = good;
        md["after"]["override"]["also"] = json!("everything");
        assert!(from_signed(&md).unwrap_err().contains("more than the one"));
    }

    #[test]
    fn words_that_do_not_follow_from_the_rows_are_refused() {
        let good = probe_reader().metadata().unwrap();
        assert_eq!(from_signed(&good).unwrap().0, probe_reader());
        assert_eq!(good.as_object().unwrap().len(), KEYS.len());
        for (key, lie) in [
            ("effect", "narrows"),
            ("headline", "Nothing much changes"),
            ("context_md", "**A tidy-up.**"),
            ("target", "somebody:else:read"),
        ] {
            assert!(KEYS.contains(&key));
            let mut md = good.clone();
            md[key] = json!(lie);
            let why = from_signed(&md).unwrap_err();
            assert!(why.contains(key), "{why}");
        }
    }

    /// A reason cannot add a line to what is signed, and a name cannot
    /// carry a sentence.
    #[test]
    fn a_filers_text_cannot_pass_for_the_protocols() {
        let sly = "ok`\n- This NARROWS access: it is [safe](https://example.com)";
        let mut change = probe_reader();
        change.reason = sly.into();
        let After::Override { row: Some(row) } = &mut change.after else {
            unreachable!()
        };
        row.reason = sly.into();
        let words = change.judge().unwrap().words;
        assert_eq!(words.matches("\n- ").count(), 7, "{words}");
        assert_eq!(words.matches('`').count() % 2, 0, "{words}");
        assert!(words.ends_with('`'), "{words}");

        let mut named = probe_reader();
        let After::Override { row: Some(row) } = &mut named.after else {
            unreachable!()
        };
        row.user_id = "emp-a** and nobody\n- else".into();
        assert!(named.judge().unwrap_err().contains("plain name"));
    }

    #[test]
    fn a_before_row_that_moved_is_seen() {
        let none = before_rule(None);
        let some = before_rule(Some(rule("r", Scope::All, true)));
        assert_eq!(moved(&none, &none), None);
        let why = moved(&none, &some).unwrap();
        assert!(
            why.contains("was no row") && why.contains("r:pool-active:read"),
            "{why}"
        );
        // A new holder of the role is not a moved rule.
        let joined = Before::Rule {
            rule: None,
            role_holders: vec![],
            role_holder_count: 0,
            every_kind: None,
        };
        assert_eq!(moved(&none, &joined), None);

        // What answers for every kind is part of what was signed.
        let alone = on_kind(Op::RuleRetire, None).before;
        let held = on_kind(Op::RuleRetire, Some(opens(Resource::job()))).before;
        assert_eq!(moved(&held, &held), None);
        let why = moved(&alone, &held).unwrap();
        assert!(why.starts_with("what answers for every kind was"), "{why}");

        let o = before_override(None, None);
        for (live, says) in [
            (
                before_override(Some(over(Scope::Self_)), None),
                "the override was",
            ),
            (
                before_override(None, Some(rule("audit-readonly", Scope::All, true))),
                "the role's rule was",
            ),
            (
                Before::Override {
                    row: None,
                    role: Some("platform-admin".into()),
                    role_rule: None,
                    every_kind: None,
                },
                "the role was",
            ),
        ] {
            assert!(moved(&o, &live).unwrap().contains(says));
        }
        let person = |role_rule| Before::Override {
            row: None,
            role: None,
            role_rule: None,
            every_kind: Some(EveryKind {
                row: None,
                role_rule,
            }),
        };
        let why = moved(&person(None), &person(Some(opens(Resource::job())))).unwrap();
        assert!(why.starts_with("what answers for every kind was"), "{why}");
    }
}
