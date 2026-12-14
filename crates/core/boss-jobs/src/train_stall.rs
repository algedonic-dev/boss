//! Detect a train stalled during boarding from its opening instant.

/// How long an open train's PR step can remain incomplete before it
/// qualifies for orphan recovery.
///
/// Measured 2026-10-09 over the 59 newest pr-trains carrying a PR: from
/// the packet's `opened_at` to the `pr` step's `completed_at` took 0 s
/// at the median and 27 s at the worst — boarding opens the packet,
/// creates the PR and completes three steps in one pass. Ten minutes is
/// twenty times that worst case and five reconcile passes (the
/// `train-reconcile` cadence rule fires every two minutes), so an
/// orphan clears within about twelve minutes instead of never.
///
/// A compiled bound and not a delivery-policy row, like
/// `ORPHAN_GATE_RUN_MINUTES`: it is not an operating-model choice but
/// a bound on the conductor's own code path, and it only has to be
/// longer than that path. Within one conductor the lock already
/// serializes boarding and reconcile, so a reconcile can never see a
/// board in progress; the bound is what keeps an overlapping pod roll —
/// the old pod's lock is on its own disk — from cancelling a train a
/// live pass is still opening.
pub const PRE_PR_ORPHAN_MINUTES: i64 = 10;

/// The opening instant of a stalled boarding, preferring the job column.
pub fn pre_pr_stall_since(
    pr_done: bool,
    opened_at: Option<chrono::DateTime<chrono::Utc>>,
    legacy_opened_at: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
    bound_minutes: i64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    if pr_done {
        return None;
    }
    let opened = opened_at.or_else(|| {
        chrono::DateTime::parse_from_rfc3339(legacy_opened_at?)
            .ok()
            .map(|instant| instant.with_timezone(&chrono::Utc))
    })?;
    (now.signed_duration_since(opened).num_minutes() >= bound_minutes).then_some(opened)
}
