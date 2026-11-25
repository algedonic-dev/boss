//! Inert reader for a complete claim inventory, including claims before Pods.
//! No caller authenticates or publishes this input yet; it grants no admission.

use std::collections::BTreeSet;

use super::{
    BindingCut, Budget, ClaimBinding, Classification, ClockWindow, ExpectedObserver, Observation,
    ObservationInput, Resources, SchedulerProfile, Unavailable,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

/// Allowlisted demand from an immutable, fixed native launch template. The
/// adapter must prove that template and its admission-time resource modifiers
/// are known; parsing alone authenticates neither the intent nor the cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingDemand {
    launch_intent_id: Uuid,
    requests: Resources,
}

impl PendingDemand {
    pub fn from_template(
        _profile: &SchedulerProfile,
        launch_intent_id: Uuid,
        template: &serde_json::Value,
    ) -> Result<Self, Unavailable> {
        if launch_intent_id.is_nil() {
            return Err(Unavailable::Identity);
        }
        // RuntimeClass overhead and missing-request defaults are applied during
        // admission. A pre-Pod template cannot establish their effective demand.
        if template
            .pointer("/spec/runtimeClassName")
            .is_some_and(|v| !v.is_null())
        {
            return Err(Unavailable::Unsupported);
        }
        let (requests, unrequested) = super::demand(template)?;
        if unrequested {
            return Err(Unavailable::Unsupported);
        }
        Ok(Self {
            launch_intent_id,
            requests,
        })
    }
}

/// A recorded pre-Pod liability, not an inference from an absent Pod. `None`
/// means the controller positively records that no Job has been created yet;
/// an unknown creation outcome cannot be represented as this state.
#[derive(Debug, Clone, Serialize)]
pub struct PendingClaimBinding {
    pub claim_id: Uuid,
    pub run_id: Uuid,
    pub launch_intent_id: Uuid,
    pub node_uid: Uuid,
    pub job_uid: Option<Uuid>,
    pub reserved: Resources,
    pub planned: Option<PendingDemand>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum NativeClaim {
    Pending(PendingClaimBinding),
    Bound(ClaimBinding),
}

/// One complete authoritative inventory must supply both states. An adapter
/// must authenticate this cut and its controller facts before using the reader.
#[derive(Debug, Clone, Serialize)]
pub struct ClaimInventory {
    pub observation_id: Uuid,
    #[serde(serialize_with = "super::units")]
    pub generation: u64,
    pub expires_at: DateTime<Utc>,
    pub cut: BindingCut,
    pub claims: Vec<NativeClaim>,
}

/// Account for one complete claim cut without changing the legacy reader's
/// refusal of unmatched native bindings. These are scheduler liabilities, not
/// observed usage or permission to launch a worker.
pub fn assess_claim_inventory(
    mut input: ObservationInput,
    inventory: ClaimInventory,
    expected: &ExpectedObserver,
    clock: Option<ClockWindow>,
) -> Result<Budget, Unavailable> {
    if !input.bindings.is_empty() || input.bindings_cut.is_some() {
        return Err(Unavailable::Binding);
    }
    crate::resource_occupancy::check_rows(inventory.claims.len())
        .map_err(|_| Unavailable::Bounds)?;
    crate::resource_occupancy::bounded(&[&inventory]).map_err(|_| Unavailable::Bounds)?;
    if inventory.observation_id != input.id || inventory.generation != input.generation {
        return Err(Unavailable::Identity);
    }
    let clock = clock.ok_or(Unavailable::Clock)?;
    if inventory.expires_at <= input.observed_at
        || inventory.expires_at > input.expires_at
        || clock.latest >= inventory.expires_at
    {
        return Err(Unavailable::Clock);
    }
    let (mut claims, mut runs, mut jobs, mut intents) = (
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    let mut pending = Resources::default();
    for claim in inventory.claims {
        let (claim_id, run_id, node_uid, job_uid) = match &claim {
            NativeClaim::Pending(p) => (p.claim_id, p.run_id, p.node_uid, p.job_uid),
            NativeClaim::Bound(b) => (b.claim_id, b.run_id, b.node_uid, Some(b.job_uid)),
        };
        if [claim_id, run_id, node_uid].iter().any(Uuid::is_nil)
            || node_uid != input.node_uid
            || job_uid.is_some_and(|id| id.is_nil())
        {
            return Err(Unavailable::Identity);
        }
        if !claims.insert(claim_id)
            || !runs.insert(run_id)
            || job_uid.is_some_and(|id| !jobs.insert(id))
        {
            return Err(Unavailable::Binding);
        }
        match claim {
            NativeClaim::Pending(p) => {
                if p.launch_intent_id.is_nil() {
                    return Err(Unavailable::Identity);
                }
                let planned = p.planned.as_ref().ok_or(Unavailable::Binding)?;
                if planned.launch_intent_id != p.launch_intent_id {
                    return Err(Unavailable::Binding);
                }
                if !intents.insert(p.launch_intent_id)
                    || input.pod_facts.iter().any(|pod| {
                        p.job_uid.is_some_and(|job| pod.job_uid == Some(job))
                            || matches!(pod.classification.as_ref(),
                                Some(Classification::Worker { claim_id, .. }) if *claim_id == p.claim_id)
                    })
                {
                    return Err(Unavailable::Binding);
                }
                // Only a positively known fixed plan can supply demand before a
                // Pod exists. Neither absent plans nor defaults mean zero work.
                if p.reserved.millicores == 0 || p.reserved.bytes == 0 {
                    return Err(Unavailable::ReserveUnknown);
                }
                pending = pending.add(p.reserved.scheduler_units()?.max(planned.requests))?;
            }
            NativeClaim::Bound(binding) => input.bindings.push(binding),
        }
    }
    input.bindings_cut = Some(inventory.cut);
    let mut budget = Observation::new(input)?.assess(expected, Some(clock))?;
    budget.worker_liabilities = budget.worker_liabilities.add(pending)?;
    budget.remainder = budget.remainder.subtract(pending)?;
    Ok(budget)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_platform::*;
    use chrono::{Duration, TimeZone, Utc};
    use serde_json::json;
    use uuid::Uuid;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }
    fn res(cpu: u64, bytes: u64) -> Resources {
        Resources {
            millicores: cpu,
            bytes,
        }
    }
    fn profile() -> SchedulerProfile {
        SchedulerProfile::for_server(
            "v1.36.2",
            "24e2b02af5543d7910c2bb074c7264df5a8f0467",
            "1.36",
        )
        .unwrap()
    }
    fn plan(intent: u128, cpu: &str, memory: Option<&str>) -> PendingDemand {
        let mut requests = json!({"cpu":cpu});
        if let Some(memory) = memory {
            requests["memory"] = json!(memory);
        }
        PendingDemand::from_template(
            &profile(),
            id(intent),
            &json!({"spec":{"containers":[{
            "name":"planned-worker","resources":{"requests":requests}}]}}),
        )
        .unwrap()
    }
    fn fixture() -> (
        ObservationInput,
        ClaimInventory,
        ExpectedObserver,
        ClockWindow,
    ) {
        let at = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
        let cut = ListCut {
            resource_version: Some("rv-1".into()),
            read_at: at,
            complete: true,
            denied: false,
            continuation: None,
        };
        let profile = profile();
        let input = ObservationInput {
            id: id(1),
            cluster: "cluster-a".into(),
            node_uid: id(2),
            node_name: "w-1".into(),
            observer: "managed-forge-read".into(),
            generation: 3,
            profile,
            read_started_at: at,
            observed_at: at,
            expires_at: at + Duration::seconds(60),
            nodes: cut.clone(),
            pods: cut,
            declared: Some(res(32000, 32768)),
            allocatable: res(8000, 8192),
            host_reserve: Some(ReserveEvidence {
                observation_id: id(8),
                resources: res(500, 512),
                covers_unrequested: true,
            }),
            pod_facts: vec![],
            bindings: vec![],
            bindings_cut: None,
        };
        let pending = PendingClaimBinding {
            claim_id: id(9),
            run_id: id(10),
            launch_intent_id: id(11),
            node_uid: id(2),
            job_uid: None,
            reserved: res(2500, 2048),
            planned: Some(plan(11, "2", Some("1Ki"))),
        };
        let inventory = ClaimInventory {
            observation_id: id(1),
            generation: 3,
            expires_at: at + Duration::seconds(30),
            cut: BindingCut {
                source: "authoritative-claim-ledger".into(),
                consistency: "one-database-transaction".into(),
                read_at: at,
                complete: true,
                denied: false,
                continuation: None,
            },
            claims: vec![NativeClaim::Pending(pending)],
        };
        let expected = ExpectedObserver {
            cluster: "cluster-a".into(),
            node_uid: id(2),
            observer: "managed-forge-read".into(),
            generation: 3,
        };
        let clock = ClockWindow::new(at, at).unwrap();
        (input, inventory, expected, clock)
    }
    fn assess(
        input: ObservationInput,
        inventory: ClaimInventory,
        expected: &ExpectedObserver,
        clock: ClockWindow,
    ) -> Result<Budget, Unavailable> {
        assess_claim_inventory(input, inventory, expected, Some(clock))
    }
    #[test]
    fn pending_claim_before_job_or_pod_keeps_its_whole_reservation() {
        let (input, inventory, expected, clock) = fixture();
        let budget = assess(input, inventory, &expected, clock).unwrap();
        assert_eq!(budget.worker_liabilities, res(2500, 2048));
        assert_eq!(budget.remainder, res(5000, 5632));
    }
    #[test]
    fn pending_job_without_a_pod_is_counted_once() {
        let (input, mut inventory, expected, clock) = fixture();
        let NativeClaim::Pending(p) = &mut inventory.claims[0] else {
            panic!()
        };
        p.job_uid = Some(id(12));
        assert_eq!(
            assess(input, inventory, &expected, clock)
                .unwrap()
                .remainder,
            res(5000, 5632)
        );
    }
    fn bound_fixture() -> (
        ObservationInput,
        ClaimInventory,
        ExpectedObserver,
        ClockWindow,
    ) {
        let (mut input, mut inventory, expected, clock) = fixture();
        let pod = json!({"metadata":{"uid":id(13),"ownerReferences":[{"kind":"Job",
            "controller":true,"uid":id(12)}]},"spec":{"nodeName":"w-1","containers":[{
            "name":"worker","resources":{"requests":{"cpu":"2","memory":"1Ki"}}}]},
            "status":{"phase":"Running"}});
        input.pod_facts.push(
            PodFact::from_api(
                &input.profile,
                &pod,
                id(2),
                Some(Classification::Worker {
                    rule: RuleRef::new(id(14), 1).unwrap(),
                    claim_id: id(9),
                }),
            )
            .unwrap(),
        );
        inventory.claims = vec![NativeClaim::Bound(ClaimBinding {
            claim_id: id(9),
            run_id: id(10),
            job_uid: id(12),
            pod_uid: id(13),
            node_uid: id(2),
            reserved: res(2500, 2048),
        })];
        (input, inventory, expected, clock)
    }
    #[test]
    fn bound_transition_uses_maximum_without_adding_the_same_pod_twice() {
        let (input, inventory, expected, clock) = bound_fixture();
        let budget = assess(input, inventory, &expected, clock).unwrap();
        assert_eq!(budget.worker_liabilities, res(2500, 2048));
        assert_eq!(budget.remainder, res(5000, 5632));
    }
    #[test]
    fn pending_and_bound_aliases_or_observed_pending_jobs_refuse() {
        let (input, inventory, expected, clock) = bound_fixture();
        for variant in 0..5 {
            let mut inventory = inventory.clone();
            let mut pending = match fixture().1.claims.remove(0) {
                NativeClaim::Pending(p) => p,
                _ => panic!(),
            };
            match variant {
                0 => {
                    pending.run_id = id(20);
                    pending.launch_intent_id = id(21);
                }
                1 => {
                    pending.claim_id = id(20);
                    pending.launch_intent_id = id(21);
                }
                2 => {
                    pending.claim_id = id(20);
                    pending.run_id = id(21);
                    pending.job_uid = Some(id(12));
                }
                3 => {
                    inventory.claims.clear();
                    pending.job_uid = Some(id(12));
                }
                _ => {
                    inventory.claims.clear();
                }
            }
            pending.planned = Some(plan(pending.launch_intent_id.as_u128(), "2", Some("1Ki")));
            inventory.claims.push(NativeClaim::Pending(pending));
            assert_eq!(
                assess(input.clone(), inventory, &expected, clock),
                Err(Unavailable::Binding),
                "variant {variant}"
            );
        }
    }
    #[test]
    fn pending_inventory_identity_clock_completeness_and_dimensions_fail_closed() {
        let (input, inventory, expected, clock) = fixture();
        for variant in 0..12 {
            let mut inventory = inventory.clone();
            match variant {
                0 => inventory.generation += 1,
                1 => inventory.expires_at = input.observed_at,
                2 => inventory.cut.complete = false,
                3 => inventory.cut.denied = true,
                4 => inventory.cut.continuation = Some("next-page".into()),
                5 => inventory.cut.source.clear(),
                6 => inventory.cut.read_at = input.observed_at + Duration::seconds(1),
                11 => inventory.observation_id = id(99),
                n => {
                    let NativeClaim::Pending(p) = &mut inventory.claims[0] else {
                        panic!()
                    };
                    match n {
                        7 => p.node_uid = id(99),
                        8 => p.launch_intent_id = Uuid::nil(),
                        9 => p.reserved.millicores = 0,
                        _ => p.reserved.bytes = 0,
                    }
                }
            }
            assert!(
                assess(input.clone(), inventory, &expected, clock).is_err(),
                "variant {variant}"
            );
        }
        let later = input.observed_at + Duration::seconds(30);
        assert_eq!(
            assess(
                input,
                inventory,
                &expected,
                ClockWindow::new(later, later).unwrap()
            ),
            Err(Unavailable::Clock)
        );
    }
    #[test]
    fn pending_totals_overflow_or_oversubscription_never_report_free_capacity() {
        let (input, mut inventory, expected, clock) = fixture();
        let NativeClaim::Pending(p) = &mut inventory.claims[0] else {
            panic!()
        };
        p.reserved = res(7501, 2048);
        assert_eq!(
            assess(input.clone(), inventory.clone(), &expected, clock),
            Err(Unavailable::Oversubscribed)
        );
        let NativeClaim::Pending(p) = &mut inventory.claims[0] else {
            panic!()
        };
        p.reserved = res(u64::MAX, 2048);
        assert_eq!(
            assess(input, inventory, &expected, clock),
            Err(Unavailable::Overflow)
        );
    }
    #[test]
    fn a_second_input_inventory_cannot_silently_replace_the_authoritative_cut() {
        let (mut input, inventory, expected, clock) = fixture();
        input.bindings_cut = Some(inventory.cut.clone());
        assert_eq!(
            assess(input, inventory, &expected, clock),
            Err(Unavailable::Binding)
        );
    }
    #[test]
    fn a_legacy_binding_without_its_cut_cannot_enter_a_second_inventory() {
        let (mut input, mut inventory, expected, clock) = bound_fixture();
        let budget = assess(input.clone(), inventory.clone(), &expected, clock).unwrap();
        assert_eq!(budget.worker_liabilities, res(2500, 2048));

        // A valid bound liability must come from the authoritative cut, not
        // become attributable to it merely because its separate cut is absent.
        let NativeClaim::Bound(binding) = inventory.claims.remove(0) else {
            panic!()
        };
        input.bindings.push(binding);
        assert!(input.bindings_cut.is_none());
        assert_eq!(
            assess(input, inventory, &expected, clock),
            Err(Unavailable::Binding)
        );
    }
    #[test]
    fn duplicate_pending_claim_run_job_or_launch_identity_is_not_two_liabilities() {
        let (input, inventory, expected, clock) = fixture();
        for variant in 0..4 {
            let mut inventory = inventory.clone();
            let NativeClaim::Pending(first) = &mut inventory.claims[0] else {
                panic!()
            };
            first.job_uid = Some(id(12));
            let mut second = first.clone();
            second.claim_id = id(20);
            second.run_id = id(21);
            second.launch_intent_id = id(22);
            second.job_uid = Some(id(23));
            match variant {
                0 => second.claim_id = first.claim_id,
                1 => second.run_id = first.run_id,
                2 => second.job_uid = first.job_uid,
                _ => second.launch_intent_id = first.launch_intent_id,
            }
            second.planned = Some(plan(second.launch_intent_id.as_u128(), "2", Some("1Ki")));
            inventory.claims.push(NativeClaim::Pending(second));
            assert_eq!(
                assess(input.clone(), inventory, &expected, clock),
                Err(Unavailable::Binding),
                "variant {variant}"
            );
        }
    }
    #[test]
    fn an_observed_pending_job_under_another_classification_is_unavailable() {
        let (mut input, _, expected, clock) = bound_fixture();
        input.pod_facts[0].classification =
            Some(Classification::Platform(RuleRef::new(id(14), 1).unwrap()));
        let mut inventory = fixture().1;
        let NativeClaim::Pending(p) = &mut inventory.claims[0] else {
            panic!()
        };
        p.job_uid = Some(id(12));
        assert_eq!(
            assess(input, inventory, &expected, clock),
            Err(Unavailable::Binding)
        );
    }
    #[test]
    fn distinct_pending_and_bound_claims_count_each_liability_once_in_any_order() {
        let (input, mut inventory, expected, clock) = bound_fixture();
        let NativeClaim::Pending(mut p) = fixture().1.claims.remove(0) else {
            panic!()
        };
        p.claim_id = id(20);
        p.run_id = id(21);
        inventory.claims.push(NativeClaim::Pending(p));
        let budget = assess(input.clone(), inventory.clone(), &expected, clock).unwrap();
        assert_eq!(budget.worker_liabilities, res(5000, 4096));
        assert_eq!(budget.remainder, res(2500, 3584));
        inventory.claims.reverse();
        assert_eq!(assess(input, inventory, &expected, clock).unwrap(), budget);
    }
    #[test]
    fn an_overlong_inventory_refuses_before_returning_any_partial_total() {
        let (input, mut inventory, expected, clock) = fixture();
        inventory.claims =
            vec![inventory.claims[0].clone(); crate::resource_occupancy::MAX_ROWS + 1];
        assert_eq!(
            assess(input, inventory, &expected, clock),
            Err(Unavailable::Bounds)
        );
    }
    #[test]
    fn a_pending_claim_without_known_planned_demand_is_unavailable() {
        let (input, mut inventory, expected, clock) = fixture();
        let NativeClaim::Pending(p) = &mut inventory.claims[0] else {
            panic!()
        };
        p.planned = None;
        assert_eq!(
            assess(input, inventory, &expected, clock),
            Err(Unavailable::Binding)
        );
    }
    #[test]
    fn pending_cpu_demand_above_its_reservation_is_not_free_capacity() {
        let (input, mut inventory, expected, clock) = fixture();
        let NativeClaim::Pending(p) = &mut inventory.claims[0] else {
            panic!()
        };
        p.planned = Some(plan(11, "3", Some("1Ki")));
        let budget = assess(input, inventory, &expected, clock).unwrap();
        assert_eq!(budget.worker_liabilities, res(3000, 2048));
        assert_eq!(budget.remainder, res(4500, 5632));
    }
    #[test]
    fn pending_memory_demand_above_its_reservation_is_not_free_capacity() {
        let (input, mut inventory, expected, clock) = fixture();
        let NativeClaim::Pending(p) = &mut inventory.claims[0] else {
            panic!()
        };
        p.planned = Some(plan(11, "1", Some("3Ki")));
        let budget = assess(input, inventory, &expected, clock).unwrap();
        assert_eq!(budget.worker_liabilities, res(2500, 3072));
        assert_eq!(budget.remainder, res(5000, 4608));
    }
    #[test]
    fn a_plan_for_a_different_launch_intent_cannot_cover_this_claim() {
        let (input, mut inventory, expected, clock) = fixture();
        let NativeClaim::Pending(p) = &mut inventory.claims[0] else {
            panic!()
        };
        p.planned = Some(plan(99, "2", Some("1Ki")));
        assert_eq!(
            assess(input, inventory, &expected, clock),
            Err(Unavailable::Binding)
        );
    }
    #[test]
    fn unknown_admission_defaults_are_not_fixed_by_an_unrequested_work_reserve() {
        let input = fixture().0;
        assert!(input.host_reserve.unwrap().covers_unrequested);
        let template = json!({"spec":{"containers":[
            {"name":"cpu-only","resources":{"requests":{"cpu":"1"},"limits":{"memory":"4Ki"}}}
        ]}});
        assert_eq!(
            PendingDemand::from_template(&profile(), id(11), &template),
            Err(Unavailable::Unsupported)
        );
    }
    #[test]
    fn partially_unrequested_planned_containers_do_not_hide_in_nonzero_totals() {
        let template = json!({"spec":{"containers":[
            {"name":"cpu-only","resources":{"requests":{"cpu":"1"}}},
            {"name":"both","resources":{"requests":{"cpu":"1","memory":"1Ki"}}}
        ]}});
        assert_eq!(
            PendingDemand::from_template(&profile(), id(11), &template),
            Err(Unavailable::Unsupported)
        );
    }
    #[test]
    fn a_pending_plan_requires_a_known_intent_and_no_unresolved_runtime_class() {
        let template = json!({"spec":{"runtimeClassName":"unknown-overhead","containers":[
            {"name":"worker","resources":{"requests":{"cpu":"1","memory":"1Ki"}}}
        ]}});
        assert_eq!(
            PendingDemand::from_template(&profile(), id(11), &template),
            Err(Unavailable::Unsupported)
        );
        assert_eq!(
            PendingDemand::from_template(&profile(), Uuid::nil(), &template),
            Err(Unavailable::Identity)
        );
    }
}
