//! Where a station pull's one ingress budget went, phase by phase.
//!
//! A pull that ran out of its five seconds said only that it had: 13
//! refusals on 2026-12-13 and no reading of which read or lock took the
//! time, because phase timing was compiled for tests alone (backlog
//! 312c9917). The phases are kept beside the ingress that owns the budget,
//! in memory and for that request only. They reach the refusal's text and
//! the pull's one closing log line ([`PullLine`]), never a receipt or a
//! packet.
use crate::port::JobsError;
use std::borrow::Cow;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// tokio's clock, which every reader of the ingress deadline reads
/// (f10419f9), so a phase and the deadline that cut it cannot disagree.
fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

/// Every phase a pull can be in, in the order it passes them. The set is
/// closed, so what a refusal carries is bounded by it. The phases from
/// `LockWait` on belong to the PostgreSQL claim; a pull answered by the
/// in-memory adapter stays in `ClaimChecks`.
#[cfg_attr(
    not(feature = "postgres"),
    expect(
        dead_code,
        reason = "only the PostgreSQL claim enters the phases under its locks"
    )
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// From the machine gate's observation to the pull's first own read.
    Admission,
    /// Actor, alias, policy and original-receipt rows. Read more than once
    /// in a pull; the times are added.
    IdentityPolicyRead,
    StationRowRead,
    ProtocolRowsRead,
    /// Every open packet and its steps, before any lock.
    OpenPacketsRead,
    /// Station tree, pinned protocols and the reviews' runs.
    TreeInputsRead,
    HeadChoice,
    /// An empty station's receipt and its fact, waiting behind the claims
    /// that hold the receipts table (design ecc45bb1 Q1). Only a pull that
    /// found no head at a station serving a recheck enters it, and no later
    /// phase follows.
    EmptyReceiptWrite,
    /// The claim door's own reads and judgements on the chosen step.
    ClaimChecks,
    /// A connection, then each table lock in turn.
    LockWait,
    /// Authority, definitions and pinned protocols, read under the locks.
    LockedInputsRead,
    /// Every open packet and its steps again, under the locks: each row's
    /// version, and whole only the rows that moved since `OpenPacketsRead`.
    LockedOpenPacketsRead,
    LockedJudgement,
    ClaimWrites,
    Commit,
}

impl Phase {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Admission => "admission",
            Self::IdentityPolicyRead => "identity_policy_read",
            Self::StationRowRead => "station_row_read",
            Self::ProtocolRowsRead => "protocol_rows_read",
            Self::OpenPacketsRead => "open_packets_read",
            Self::TreeInputsRead => "tree_inputs_read",
            Self::HeadChoice => "head_choice",
            Self::EmptyReceiptWrite => "empty_receipt_write",
            Self::ClaimChecks => "claim_checks",
            Self::LockWait => "lock_wait",
            Self::LockedInputsRead => "locked_inputs_read",
            Self::LockedOpenPacketsRead => "locked_open_packets_read",
            Self::LockedJudgement => "locked_judgement",
            Self::ClaimWrites => "claim_writes",
            Self::Commit => "commit",
        }
    }
}

#[cfg(test)]
pub(crate) type TraceSink = Arc<dyn Fn(serde_json::Value) + Send + Sync>;

/// One timed stretch of a pull. Production times the named phases with it;
/// a test build also writes each start and end to its trace, where the
/// finer per-statement stretches appear too. That test evidence survives
/// successful-output capture and future cancellation.
pub(crate) struct SelectionPhase {
    phase: Cow<'static, str>,
    began: Instant,
    #[cfg(test)]
    ingress: Instant,
    #[cfg(test)]
    finished: bool,
    #[cfg(test)]
    sink: TraceSink,
}

impl SelectionPhase {
    #[cfg(not(test))]
    fn start(phase: impl Into<Cow<'static, str>>, _ingress: Instant) -> Self {
        Self {
            phase: phase.into(),
            began: now(),
        }
    }
    #[cfg(not(test))]
    fn finish(&mut self, _outcome: &str) {}

    #[cfg(test)]
    pub(crate) fn start(phase: impl Into<Cow<'static, str>>, ingress: Instant) -> Self {
        Self::start_to(
            phase,
            ingress,
            Arc::new(|record| {
                use std::io::Write;
                // A single bounded write avoids splicing libtest stdout into JSON.
                let line = format!("selection_trace {record}\n");
                let _ = std::io::stderr().lock().write_all(line.as_bytes());
            }),
        )
    }
    #[cfg(test)]
    pub(crate) fn start_to(
        phase: impl Into<Cow<'static, str>>,
        ingress: Instant,
        sink: TraceSink,
    ) -> Self {
        let trace = Self {
            phase: phase.into(),
            ingress,
            began: now(),
            finished: false,
            sink,
        };
        trace.write("start");
        trace
    }
    #[cfg(test)]
    fn write(&self, event: &str) {
        let record = serde_json::json!({
            "phase": self.phase,
            "ingress": format!("{:?}", self.ingress),
            "operation": format!("{}@{:?}", self.phase, self.began),
            "event": event,
            "elapsed_us": self.elapsed().as_micros(),
            "ingress_elapsed_us": now().saturating_duration_since(self.ingress).as_micros(),
        });
        (self.sink)(record);
    }
    #[cfg(test)]
    pub(crate) fn finish(&mut self, outcome: &str) {
        self.write(outcome);
        self.finished = true;
    }
    fn elapsed(&self) -> Duration {
        now().saturating_duration_since(self.began)
    }
}

#[cfg(test)]
impl Drop for SelectionPhase {
    fn drop(&mut self) {
        if !self.finished {
            self.write("cancelled");
        }
    }
}

#[derive(Default)]
struct PhaseLog {
    running: Option<SelectionPhase>,
    finished: Vec<(Cow<'static, str>, Duration)>,
    /// The whole pull's milliseconds and its account when the budget ran
    /// out, as the refusal said it.
    expired: Option<(u64, String)>,
}

impl PhaseLog {
    /// A phase entered twice is one entry holding both times.
    fn add(&mut self, phase: Cow<'static, str>, took: Duration) {
        match self.finished.iter_mut().find(|(name, _)| *name == phase) {
            Some((_, total)) => *total += took,
            None => self.finished.push((phase, took)),
        }
    }
    fn end_running(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.finish("returned");
            self.add(running.phase.clone(), running.elapsed());
        }
    }
    fn finished_text(&self) -> String {
        if self.finished.is_empty() {
            return "none".into();
        }
        let parts: Vec<String> = self
            .finished
            .iter()
            .map(|(name, took)| format!("{name} {} ms", took.as_millis()))
            .collect();
        parts.join(", ")
    }
    /// Which phase is running and for how long, then the finished ones.
    fn running_text(&self, ingress: Instant) -> String {
        let (name, ran) = match &self.running {
            Some(running) => (running.phase.as_ref(), running.elapsed()),
            None => (
                Phase::Admission.name(),
                now().saturating_duration_since(ingress),
            ),
        };
        format!(
            "running {name} for {} ms; finished: {}",
            ran.as_millis(),
            self.finished_text()
        )
    }
}

fn millis_since(ingress: Instant) -> u64 {
    now().saturating_duration_since(ingress).as_millis() as u64
}

/// The phases of one pull, shared by every clone of its ingress so the
/// door and the claim transaction write one account.
#[derive(Clone, Default)]
pub(crate) struct SelectionPhases(Arc<Mutex<PhaseLog>>);

impl std::fmt::Debug for SelectionPhases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SelectionPhases")
    }
}

impl SelectionPhases {
    fn log(&self) -> MutexGuard<'_, PhaseLog> {
        // Timing is evidence, never a reason to fail a pull.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// End the phase that was running and begin this one. Reads the clock
    /// and nothing else.
    pub(crate) fn enter(&self, ingress: Instant, phase: Phase) {
        let mut log = self.log();
        if log.running.is_none() && log.finished.is_empty() {
            log.add(
                Phase::Admission.name().into(),
                now().saturating_duration_since(ingress),
            );
        }
        log.end_running();
        log.running = Some(SelectionPhase::start(phase.name(), ingress));
    }
    /// The account of a spent budget, kept from the first time it is named
    /// so the pull's closing line says what its refusal said.
    fn account_for_expiry(&self, ingress: Instant) -> String {
        let mut log = self.log();
        // The text before the total, so no phase can outlast its pull.
        let phases = log.running_text(ingress);
        let total_ms = millis_since(ingress);
        log.expired.get_or_insert((total_ms, phases)).1.clone()
    }
    /// The outcome a pull's closing line states, with the whole pull's
    /// milliseconds and where they went. An expiry and an abandoned pull
    /// name the phase that was cut; any other pull has ended its last one.
    fn close(&self, ingress: Instant, outcome: Option<PullEnd>) -> (PullEnd, u64, String) {
        let mut log = self.log();
        // Only the account knows a refusal was the budget's: a 409 and a
        // 500 both answer one. A pull that claimed is never an expiry.
        let refused = matches!(outcome, Some(PullEnd::Refused) | Some(PullEnd::Failed));
        if refused && let Some((total_ms, phases)) = log.expired.take() {
            return (PullEnd::Expired, total_ms, phases);
        }
        let (outcome, phases) = match outcome {
            Some(outcome) => {
                log.end_running();
                (outcome, log.finished_text())
            }
            // A panic drops the pull as a caller hanging up does.
            None if std::thread::panicking() => (PullEnd::Failed, log.running_text(ingress)),
            None => (PullEnd::Abandoned, log.running_text(ingress)),
        };
        (outcome, millis_since(ingress), phases)
    }
    /// A refusal the ingress budget caused also says where the budget went.
    /// The sentence callers match stays first and whole, and the variant,
    /// which decides the HTTP status, stays as it was.
    pub(crate) fn named(&self, ingress: Instant, error: JobsError) -> JobsError {
        match error {
            JobsError::SelectionConflict(why) if spent_budget(&why) => {
                JobsError::SelectionConflict(format!(
                    "{why} ({})",
                    self.account_for_expiry(ingress)
                ))
            }
            // A feed left unread by the spent budget (22d20e93) says where
            // it went too, and stays the typed feed refusal.
            JobsError::FeedRefused(mut refusal) if spent_budget(&refusal.why) => {
                refusal.why = format!("{} ({})", refusal.why, self.account_for_expiry(ingress));
                JobsError::FeedRefused(refusal)
            }
            JobsError::Storage(why) if spent_budget(&why) => {
                JobsError::Storage(format!("{why} ({})", self.account_for_expiry(ingress)))
            }
            other => other,
        }
    }
}

/// How a station pull ended. The set is closed, and every pull that
/// reached its door ends in exactly one of these, so pulls can be counted:
/// the expired over all of them is the item's finish line (312c9917).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PullEnd {
    /// This pull claimed a step.
    Claimed,
    /// A head was chosen and a resource pool refused it; the receipt that
    /// says so is stored.
    ResourceRefused,
    /// The request already held an original, and that was answered.
    Replayed,
    /// The station had no ready step: 204.
    Empty,
    /// Ready work stood here, and urgent work elsewhere withheld it.
    WithheldForUrgent,
    /// The ingress budget ran out, whatever status said so.
    Expired,
    /// Any other answer under 500 that claimed nothing: a changed head, a
    /// denied read, an authority the pull may not pass. The two authority
    /// reads answer a storage error 409 as well, so one of those reads so.
    Refused,
    /// The server could not judge the pull: any other 5xx.
    Failed,
    /// Nobody was answered: the caller hung up and the server dropped the
    /// pull. It says nothing about a claim, because one whose COMMIT was
    /// running may still have landed; the phases say whether it was.
    Abandoned,
}

impl PullEnd {
    fn name(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::ResourceRefused => "resource-refused",
            Self::Replayed => "replayed",
            Self::Empty => "empty",
            Self::WithheldForUrgent => "withheld-for-urgent",
            Self::Expired => "expired",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::Abandoned => "abandoned",
        }
    }
}

/// The one closing line of one station pull, written when it is dropped.
///
/// WHY A DROP. An answered pull and an expired one each wrote a line of
/// their own, and every other ending wrote none: an empty station, a
/// replay, a pull withheld for urgent work, any other refusal, and a caller
/// that hung up, whose handler the server drops with no code left to run.
/// So expired over all pulls read too high (review 4ff04019 F2 and F3). A
/// value that writes as it is dropped cannot be passed over by a return
/// added later, and writes once.
///
/// The outcome stands in the message, not in a field: production's log is
/// coloured, and the colour codes between a field's name and its value
/// defeat a plain grep. `station pull closed: expired` over
/// `station pull closed: ` is the reading.
///
/// The line holds the caller's request id, the outcome, milliseconds and
/// phase names: no packet, station, caller or token text. It is written
/// after the answer is made and changes nothing in it.
pub(crate) struct PullLine {
    request_id: uuid::Uuid,
    ingress: Instant,
    phases: SelectionPhases,
    outcome: Option<PullEnd>,
}

impl PullLine {
    pub(crate) fn open(request_id: uuid::Uuid, ingress: Instant, phases: SelectionPhases) -> Self {
        Self {
            request_id,
            ingress,
            phases,
            outcome: None,
        }
    }
    /// For a pull with no authenticated ingress, which only an adapter that
    /// requires none answers: its time runs from here and names no phase.
    pub(crate) fn without_ingress(request_id: uuid::Uuid) -> Self {
        Self::open(request_id, now(), SelectionPhases::default())
    }
    /// The pull has its answer. Not calling this is what abandoned means.
    pub(crate) fn answered(mut self, outcome: PullEnd) {
        self.outcome = Some(outcome);
    }
}

impl Drop for PullLine {
    fn drop(&mut self) {
        let (outcome, total_ms, phases) = self.phases.close(self.ingress, self.outcome);
        let (request_id, outcome) = (self.request_id, outcome.name());
        tracing::info!(%request_id, total_ms, %phases, "station pull closed: {outcome}");
    }
}

/// The words the one budget is reported in when it runs out: the ingress
/// deadline's readers, `boss-events`' statement budget, and PostgreSQL
/// cancelling a statement at the timeout that budget set.
fn spent_budget(why: &str) -> bool {
    [
        "selection ingress deadline expired",
        "pre-commit statement budget expired",
        "canceling statement due to statement timeout",
        "canceling statement due to lock timeout",
    ]
    .iter()
    .any(|words| why.contains(words))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENTENCE: &str = "selection ingress deadline expired before commit dispatch";

    /// What `pull` logged, on a clock only it moves.
    fn logged(pull: impl std::future::Future<Output = ()>) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        boss_testing::log_capture::capture(tracing::Level::INFO, || runtime.block_on(pull)).1
    }

    /// A pull that read for 40 ms, waited 5,000 ms on a lock, named `why`
    /// as its refusal and took 7 ms more to answer `end`.
    fn refused_line(why: &'static str, end: PullEnd) -> String {
        let request_id = uuid::Uuid::nil();
        let line = logged(async move {
            let ingress = now();
            let phases = SelectionPhases::default();
            let line = PullLine::open(request_id, ingress, phases.clone());
            let step = |ms| tokio::time::advance(Duration::from_millis(ms));
            phases.enter(ingress, Phase::OpenPacketsRead);
            step(40).await;
            phases.enter(ingress, Phase::LockWait);
            step(5000).await;
            // Every copy of the ingress names one account.
            for copy in [phases.clone(), phases.clone()] {
                let _ = copy.named(ingress, JobsError::Storage(why.into()));
            }
            step(7).await;
            line.answered(end);
        });
        assert_eq!(line.lines().count(), 1, "one pull, one line: {line}");
        line
    }

    #[test]
    fn a_spent_budget_closes_its_pull_as_expired_whatever_status_answered_it() {
        // A lock wait PostgreSQL cancels answers 500, the server's own
        // deadline 409: one ending, and the time the refusal was made at.
        for end in [PullEnd::Refused, PullEnd::Failed] {
            let line = refused_line("canceling statement due to lock timeout", end);
            assert!(
                line.trim_end().ends_with(
                    "station pull closed: expired \
                     request_id=00000000-0000-0000-0000-000000000000 total_ms=5040 \
                     phases=running lock_wait for 5000 ms; \
                     finished: admission 0 ms, open_packets_read 40 ms"
                ),
                "{line}"
            );
        }
    }

    #[test]
    fn any_other_ending_is_the_answers_and_counts_to_it() {
        for (end, name) in [
            (PullEnd::Claimed, "claimed"),
            (PullEnd::ResourceRefused, "resource-refused"),
            (PullEnd::Replayed, "replayed"),
            (PullEnd::Empty, "empty"),
            (PullEnd::WithheldForUrgent, "withheld-for-urgent"),
            (PullEnd::Refused, "refused"),
            (PullEnd::Failed, "failed"),
        ] {
            let line = refused_line("other storage error", end);
            assert!(
                line.contains(&format!("closed: {name} request_id=")),
                "{line}"
            );
            assert!(
                line.trim_end().ends_with(
                    "total_ms=5047 \
                     phases=admission 0 ms, open_packets_read 40 ms, lock_wait 5007 ms"
                ),
                "{line}"
            );
        }
    }

    /// A dropped pull has nobody left to answer. One that panicked was not
    /// hung up on, so it is the server's failure.
    #[test]
    fn a_pull_dropped_unanswered_is_abandoned_and_a_panicking_one_failed() {
        let hung_up = logged(async {
            drop(PullLine::without_ingress(uuid::Uuid::nil()));
        });
        assert_eq!(hung_up.lines().count(), 1, "{hung_up}");
        assert!(
            hung_up.contains("station pull closed: abandoned "),
            "{hung_up}"
        );
        let panicked = logged(async {
            let pull = std::panic::catch_unwind(|| {
                let _line = PullLine::without_ingress(uuid::Uuid::nil());
                panic!("a judgement that cannot go on");
            });
            assert!(pull.is_err());
        });
        assert_eq!(panicked.lines().count(), 1, "{panicked}");
        assert!(
            panicked.contains("station pull closed: failed "),
            "{panicked}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_spent_budget_names_the_running_phase_and_each_finished_one() {
        let phases = SelectionPhases::default();
        let ingress = now();
        let step = |ms| tokio::time::advance(Duration::from_millis(ms));
        step(3).await;
        phases.enter(ingress, Phase::IdentityPolicyRead);
        step(40).await;
        phases.enter(ingress, Phase::OpenPacketsRead);
        step(1900).await;
        phases.enter(ingress, Phase::IdentityPolicyRead);
        step(60).await;
        phases.enter(ingress, Phase::LockWait);
        step(2997).await;
        let named = phases.named(ingress, JobsError::SelectionConflict(SENTENCE.into()));
        assert!(matches!(named, JobsError::SelectionConflict(_)));
        assert_eq!(
            named.to_string(),
            format!(
                "station selection refused: {SENTENCE} (running lock_wait for 2997 ms; \
                 finished: admission 3 ms, identity_policy_read 100 ms, open_packets_read 1900 ms)"
            )
        );
        assert_eq!(
            phases.close(ingress, Some(PullEnd::Claimed)),
            (
                PullEnd::Claimed,
                5000,
                "admission 3 ms, identity_policy_read 100 ms, open_packets_read 1900 ms, \
                 lock_wait 2997 ms"
                    .into()
            )
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_budget_spent_before_the_first_read_names_admission() {
        let phases = SelectionPhases::default();
        let ingress = now();
        tokio::time::advance(Duration::from_millis(5254)).await;
        let why = "pre-commit statement budget expired";
        assert!(matches!(
            phases.named(ingress, JobsError::Storage(why.into())),
            JobsError::Storage(text)
                if text == format!("{why} (running admission for 5254 ms; finished: none)")
        ));
    }

    #[test]
    fn a_refusal_the_budget_did_not_cause_is_left_as_it_was() {
        let phases = SelectionPhases::default();
        for error in [
            JobsError::SelectionConflict("native policy refuses current step authority".into()),
            JobsError::Storage("connection closed".into()),
        ] {
            let before = error.to_string();
            assert_eq!(phases.named(now(), error).to_string(), before);
        }
    }
}
