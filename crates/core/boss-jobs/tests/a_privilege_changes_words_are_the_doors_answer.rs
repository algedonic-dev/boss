//! The words a person signs for a change to who may open one kind of
//! packet are the opening door's own answer, before and after (backlog
//! 3845a405). The door asks Create on `job` and then on `job:<kind>`
//! (`boss_jobs::open_authority`); the words once judged the second alone
//! and said access was refused, or cut, where the first still allowed it.
//!
//! Every shape of the rows is put to both: the real [`may_open`] over the
//! real engine, and [`Change::judge`].

use std::sync::Arc;

use boss_jobs::open_authority::may_open;
use boss_policy_client::privilege_change::{After, Before, Change, Effect, EveryKind, Op};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, InMemoryPolicy, PolicyRepository, PolicyRule, Resource,
    Scope, User, UserOverride,
};

const KIND: &str = "ops-request";
const ROLE: &str = "filer";
const USER: &str = "emp-1";
const WHY: &str = "the door and the words agree";

/// No row, a row turned off, a deny, and a grant.
fn rules(resource: &Resource) -> [Option<PolicyRule>; 4] {
    let row = |scope| PolicyRule::new(ROLE, resource.clone(), Action::Create, scope);
    let off = PolicyRule {
        active: false,
        ..row(Scope::All)
    };
    [
        None,
        Some(off),
        Some(row(Scope::None)),
        Some(row(Scope::All)),
    ]
}

/// No override, a deny, and a grant.
fn overrides(resource: &Resource) -> [Option<UserOverride>; 3] {
    let row = |scope| UserOverride {
        id: format!("one-{resource}").replace(':', "-"),
        user_id: USER.into(),
        resource: resource.clone(),
        action: Action::Create,
        scope,
        reason: WHY.into(),
        expires_at: None,
    };
    [None, Some(row(Scope::None)), Some(row(Scope::All))]
}

async fn opens(rules: &[&Option<PolicyRule>], own: &[&Option<UserOverride>]) -> bool {
    let repo = Arc::new(InMemoryPolicy::with_rules(
        rules.iter().filter_map(|r| (*r).clone()),
    ));
    for o in own.iter().filter_map(|o| o.as_ref()) {
        repo.upsert_user_override(o, "test").await.unwrap();
    }
    let user = User {
        id: USER.into(),
        role: ROLE.into(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    };
    may_open(&FakePolicyClient::from_repository(repo), &user, Some(KIND))
        .await
        .unwrap()
        .is_allowed()
}

fn agrees(change: &Change, today: bool, after: bool) {
    let judged = change.judge().unwrap();
    let (effect, headline) = match (today, after) {
        (false, true) => (Effect::Widens, " gains "),
        (true, false) => (Effect::Narrows, " loses "),
        _ => (
            Effect::ChangesNothingToday,
            " is the same today and after (",
        ),
    };
    let said = format!("{change:?}\n{}", judged.words);
    assert_eq!(judged.effect, effect, "{said}");
    assert!(judged.headline.contains(headline), "{said}");
    for (line, allowed) in [("- Today: ", today), ("- After: ", after)] {
        let line = judged.words.lines().find(|l| l.starts_with(line)).unwrap();
        // Up to what would answer if the grant on every kind were gone.
        let answer = line.split(" Without that grant").next().unwrap();
        assert_eq!(answer.contains("allowed"), allowed, "{line}\n{said}");
        assert_eq!(answer.contains("refused"), !allowed, "{line}\n{said}");
    }
}

#[tokio::test]
async fn a_rule_on_one_kind_is_judged_as_the_door_judges_it() {
    let mut judged = 0;
    for on_job in rules(&Resource::job()) {
        for before in rules(&Resource::job_of_kind(KIND)) {
            for after in rules(&Resource::job_of_kind(KIND)).into_iter().flatten() {
                let live = before.as_ref().is_some_and(|b| b.active);
                let (op, after) = match (live, after.active) {
                    (true, true) if before.as_ref() == Some(&after) => continue,
                    (true, true) => (Op::RuleEdit, after),
                    (true, false) => {
                        let row = before.clone().unwrap();
                        let off = PolicyRule {
                            active: false,
                            ..row
                        };
                        (Op::RuleRetire, off)
                    }
                    (false, true) if after.scope == Scope::None => continue,
                    (false, true) => (Op::RuleCreate, after),
                    (false, false) => continue,
                };
                let change = Change {
                    op,
                    reason: WHY.into(),
                    before: Before::Rule {
                        rule: before.clone(),
                        role_holders: vec![USER.into()],
                        role_holder_count: 1,
                        every_kind: Some(EveryKind {
                            row: None,
                            role_rule: on_job.clone(),
                        }),
                    },
                    after: After::Rule {
                        rule: after.clone(),
                    },
                };
                let today = opens(&[&on_job, &before], &[]).await;
                let then = opens(&[&on_job, &Some(after)], &[]).await;
                agrees(&change, today, then);
                judged += 1;
            }
        }
    }
    // Two creates, two edits and two retirements over four `job` rows.
    assert_eq!(judged, 24);
}

#[tokio::test]
async fn an_override_on_one_kind_is_judged_as_the_door_judges_it() {
    let mut judged = 0;
    let (job, kind) = (Resource::job(), Resource::job_of_kind(KIND));
    for on_job in rules(&job) {
        for own_job in overrides(&job) {
            for on_kind in rules(&kind) {
                for row in overrides(&kind).into_iter().flatten() {
                    let by_role = opens(&[&on_job, &on_kind], &[&own_job]).await;
                    let by_own = Some(row.clone());
                    let by_own = opens(&[&on_job, &on_kind], &[&own_job, &by_own]).await;
                    let before = |live: Option<UserOverride>| Before::Override {
                        row: live,
                        role: Some(ROLE.into()),
                        role_rule: on_kind.clone(),
                        every_kind: Some(EveryKind {
                            row: own_job.clone(),
                            role_rule: on_job.clone(),
                        }),
                    };
                    let role_says = match &on_kind {
                        Some(r) if r.active => r.scope.clone(),
                        _ => Scope::None,
                    };
                    let create = Change {
                        op: Op::OverrideCreate,
                        reason: WHY.into(),
                        before: before(None),
                        after: After::Override {
                            row: Some(row.clone()),
                        },
                    };
                    // Saying again what the role says asks for nothing.
                    if role_says == row.scope {
                        assert!(create.judge().unwrap_err().contains("changes nothing"));
                    } else {
                        agrees(&create, by_role, by_own);
                    }
                    let delete = Change {
                        op: Op::OverrideDelete,
                        reason: WHY.into(),
                        before: before(Some(row)),
                        after: After::Override { row: None },
                    };
                    agrees(&delete, by_own, by_role);
                    judged += 1;
                }
            }
        }
    }
    assert_eq!(judged, 96);
}
