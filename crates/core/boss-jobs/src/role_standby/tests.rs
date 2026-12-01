use super::*;
use chrono::TimeZone;

fn coordinator() -> RoleStandbyPolicy {
    toml::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../infra/platform/agent-role-standbys/coordinator.toml"
    )))
    .unwrap()
}

fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, hour, 0, 0).unwrap()
}

fn primary(availability: Availability) -> AgentAccount<'static> {
    AgentAccount {
        agent: "agent-claude-b",
        account: "account:anthropic:claude-b",
        provider: "anthropic",
        availability,
        preserves_review_independence: true,
    }
}

fn standby() -> AgentAccount<'static> {
    AgentAccount {
        agent: "agent-claude",
        account: "account:anthropic:claude-a",
        ..primary(Availability::Available)
    }
}

#[test]
fn coordinator_shifts_to_the_first_configured_eligible_standby() {
    let mut policy = coordinator();
    policy.standby_agents.push("second-standby".into());
    let second = AgentAccount {
        agent: "second-standby",
        account: "account:anthropic:second",
        ..standby()
    };
    let primary = primary(Availability::Resting { until: at(6) });
    let RoleDecision::Shift(assignment) =
        decide(&policy, &[second, primary, standby()], None, None, at(4))
    else {
        panic!("expected the configured standby to take the role");
    };
    assert_eq!(assignment.role, "coordinator");
    assert_eq!(assignment.policy_version, policy.version);
    assert_eq!(assignment.acting_for, primary.agent);
    assert_eq!(assignment.primary_account, primary.account);
    assert_eq!(assignment.acting_agent, "agent-claude");
    assert_eq!(assignment.standby_account, standby().account);
    assert_eq!(assignment.return_at, at(6));

    let RoleDecision::Shift(fallback) = decide(&policy, &[primary, second], None, None, at(4))
    else {
        panic!("expected the next configured standby when the first is unread");
    };
    assert_eq!(fallback.acting_agent, second.agent);
}

#[test]
fn coordinator_never_uses_another_provider_lends_an_account_or_breaks_review_independence() {
    let mut policy = coordinator();
    policy.standby_agents.insert(0, "agent-codex".into());
    let primary = primary(Availability::Resting { until: at(6) });
    let codex = AgentAccount {
        agent: "agent-codex",
        account: "account:openai:codex",
        provider: "openai",
        ..standby()
    };
    assert_eq!(
        decide(&policy, &[primary, codex], None, None, at(4)),
        RoleDecision::Keep
    );
    for ineligible in [
        AgentAccount {
            account: primary.account,
            ..standby()
        },
        AgentAccount {
            preserves_review_independence: false,
            ..standby()
        },
        AgentAccount {
            availability: Availability::Off,
            ..standby()
        },
        AgentAccount {
            account: "",
            ..standby()
        },
    ] {
        assert_eq!(
            decide(&policy, &[primary, ineligible], None, None, at(4)),
            RoleDecision::Keep
        );
    }
    assert_eq!(
        decide(&policy, &[primary, standby(), standby()], None, None, at(4)),
        RoleDecision::Keep
    );
}

#[test]
fn an_unread_or_expired_primary_window_cannot_open_an_assignment() {
    let policy = coordinator();
    assert_eq!(
        decide(&policy, &[standby()], None, None, at(4)),
        RoleDecision::Keep
    );
    let resting = primary(Availability::Resting { until: at(6) });
    assert_eq!(
        decide(&policy, &[resting, standby()], None, None, at(6)),
        RoleDecision::Keep
    );
}

#[test]
fn handback_carries_the_ordered_acts_after_reset_and_recovery() {
    let policy = coordinator();
    let resting = primary(Availability::Resting { until: at(6) });
    let RoleDecision::Shift(assignment) = decide(&policy, &[resting, standby()], None, None, at(4))
    else {
        panic!("expected a standby assignment");
    };
    let active = primary(Availability::Available);
    let other_account = AgentAccount {
        account: "unrelated-account",
        ..active
    };
    let acts = [Uuid::from_u128(2), Uuid::from_u128(1)];
    for (accounts, evidence, now) in [
        (&[active][..], Some(&acts[..]), at(5)),
        (&[resting][..], Some(&acts[..]), at(6)),
        (&[other_account][..], Some(&acts[..]), at(6)),
        (&[active][..], None, at(6)),
    ] {
        assert_eq!(
            decide(&policy, accounts, Some(&assignment), evidence, now),
            RoleDecision::Keep
        );
    }
    for act_ids in [&acts[..], &[]] {
        assert_eq!(
            decide(&policy, &[active], Some(&assignment), Some(act_ids), at(6)),
            RoleDecision::HandBack {
                assignment: &assignment,
                act_ids
            }
        );
    }
}
