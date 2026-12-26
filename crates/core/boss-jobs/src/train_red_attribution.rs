//! Exact-head evidence judgment for repair after a judged-red train (b9e1e3b3 Q1).
//!
//! A candidate is input to a future checked conductor writer. Before using it,
//! that writer must authenticate the conductor, verify the frozen step and
//! receipt links, and bind the candidate to the hold in the same write. This
//! module has no wire format or write path.

use boss_core::job::{JobId, StepId};
use std::collections::HashSet;

use crate::failure_facts::FailureFacts;

#[derive(Clone, Copy)]
pub struct FrozenRed<'a> {
    pub train: JobId,
    pub ci_step: StepId,
    pub assembled_head: &'a str,
    pub gate: JobId,
    pub verdict_step: StepId,
    pub judged_head: &'a str,
    pub receipt_sha256: &'a str,
    pub failure_facts: &'a FailureFacts,
    pub forge_green: bool,
    pub gate_settled_failed: bool,
}

#[derive(Clone, Copy)]
pub struct BoardedCar<'a> {
    pub id: JobId,
    pub train: JobId,
    pub head: &'a str,
    /// Files changed by this exact head against the train's departure base.
    /// None is an unreadable diff. An empty successful diff is Some(&[]).
    pub changed_files: Option<&'a [String]>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Candidate<'a> {
    pub train: JobId,
    pub ci_step: StepId,
    pub assembled_head: &'a str,
    pub gate: JobId,
    pub verdict_step: StepId,
    pub receipt_sha256: &'a str,
    pub car: JobId,
    pub boarded_head: &'a str,
}

/// The conductor's location matching rule, shared with the judged-red hold.
/// A top-level file matches only itself, so a nested Cargo.toml cannot name it.
pub fn names_file(located: &str, file: &str) -> bool {
    located == file
        || (file.contains('/')
            && located
                .strip_suffix(file)
                .is_some_and(|head| head.ends_with('/')))
}

fn full_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && value.bytes().any(|b| b != b'0')
}

/// Use the frozen departure consist and its boarded snapshots in the same
/// order. Locations must come from the matching gate failure. This first slice
/// admits a single product failure from the gate with clean forge CI, and
/// requires a location with exactly one owner even when only one car boarded.
pub fn candidate<'a>(
    red: &FrozenRed<'a>,
    consist: &[JobId],
    cars: &[BoardedCar<'a>],
    located: &[String],
) -> Option<Candidate<'a>> {
    let defect = red.failure_facts.product_defect.as_ref()?;
    if !red.forge_green
        || !red.gate_settled_failed
        || red.failure_facts.equipment_fault.is_some()
        || defect.entries != 1
        || !matches!(defect.checks.as_slice(), [check] if !check.trim().is_empty())
        || red.assembled_head != red.judged_head
        || !full_hex(red.assembled_head, 40)
        || !full_hex(red.receipt_sha256, 64)
        || consist.len() != cars.len()
    {
        return None;
    }

    let mut seen = HashSet::with_capacity(cars.len());
    let mut boarded = Vec::with_capacity(cars.len());
    for (id, car) in consist.iter().zip(cars) {
        if *id != car.id
            || car.train != red.train
            || !full_hex(car.head, 40)
            || !seen.insert(car.id)
        {
            return None;
        }
        boarded.push((car, car.changed_files?));
    }

    let mut culprit = None;
    for location in located {
        let mut owners = boarded
            .iter()
            .filter(|(_, files)| files.iter().any(|file| names_file(location, file)))
            .map(|(car, _)| *car);
        if let Some(owner) = owners.next() {
            if owners.next().is_some()
                || culprit.is_some_and(|car: &BoardedCar<'_>| car.id != owner.id)
            {
                return None;
            }
            culprit = Some(owner);
        }
    }
    let culprit = culprit?;
    Some(Candidate {
        train: red.train,
        ci_step: red.ci_step,
        assembled_head: red.assembled_head,
        gate: red.gate,
        verdict_step: red.verdict_step,
        receipt_sha256: red.receipt_sha256,
        car: culprit.id,
        boarded_head: culprit.head,
    })
}

#[cfg(test)]
mod tests;
