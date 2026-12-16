//! WHAT A WAITER SURVIVES (backlog 22c142af). A `boss gate --wait` only
//! reads: the gate runs in the cluster whether or not anyone watches it.
//! So losing the system of record is never a verdict, and both waits (the
//! resident observer and the legacy Job wait) judge a failed read here.
//!
//! On 2026-10-19 one HTTP 500 (the jobs API's own database lookup
//! failing) ended two waits with exit 1, which a caller cannot tell from
//! a red gate; and a third wait hung for 14 minutes on a connection whose
//! peer had gone, because no request carried a deadline (25b7ccba).
use super::*;
use std::time::{Duration, Instant};

/// Nothing was judged: the waiter could not read the record. `EX_TEMPFAIL`,
/// the code every other door here spends on "cannot be answered yet".
pub(crate) const LOST_CONTACT_EXIT: i32 = 75;

const CONNECT_DEADLINE: Duration = Duration::from_secs(10);
/// Past the slowest read this verb makes and short of [`ABSENCE_TOLERANCE`],
/// so the tolerance is a bound the wait can actually reach.
const REQUEST_DEADLINE: Duration = Duration::from_secs(60);

/// The client every request of `boss gate <branch>` goes through.
pub(super) fn client() -> Result<crate::machine_http::MachineClient> {
    client_within(CONNECT_DEADLINE, REQUEST_DEADLINE)
}

/// No idle connection is kept: a roll leaves one whose peer is gone, and
/// the request sent on it is the one that never answers.
fn client_within(connect: Duration, whole: Duration) -> Result<crate::machine_http::MachineClient> {
    crate::sor_client::machine_client_with(
        reqwest::Client::builder()
            .connect_timeout(connect)
            .timeout(whole)
            .pool_max_idle_per_host(0),
    )
}

/// The wait gave up on the RECORD, not on the gate.
#[derive(Debug)]
pub(crate) struct LostContact {
    packet: String,
    absence: &'static str,
    tolerance: u64,
    last: String,
}

impl std::fmt::Display for LostContact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "LOST CONTACT, not a verdict: {} for over {}s, which is longer than a deploy takes. \
             Nothing read here says gate-run {packet} failed, and it runs on without this \
             reader.\n  Watch it with `boss gate {packet} --wait` when the API is back.\n  \
             Last error: {}",
            self.absence,
            self.tolerance,
            self.last,
            packet = self.packet,
        )
    }
}

impl std::error::Error for LostContact {}

/// The exit code of a wait that lost contact; `None` for any other error.
pub(crate) fn lost_contact_exit(error: &anyhow::Error) -> Option<i32> {
    error.is::<LostContact>().then_some(LOST_CONTACT_EXIT)
}

/// One waiter's contact with the system of record.
pub(super) struct Contact {
    packet: String,
    tolerance: Duration,
    absent_since: Option<Instant>,
}

impl Contact {
    pub(super) fn new(packet: &str, tolerance: Duration) -> Self {
        Self {
            packet: packet.to_owned(),
            tolerance,
            absent_since: None,
        }
    }

    /// The read that began at `began`: its answer, `None` while an absence
    /// is inside the tolerance, or the error that ends the wait. Absence is
    /// dated from the attempt's start, so the time one attempt spends
    /// waiting out a refused connection or its own deadline counts.
    pub(super) fn judge<T>(&mut self, began: Instant, read: Result<T>) -> Result<Option<T>> {
        let error = match read {
            Ok(answer) => {
                self.absent_since = None;
                return Ok(Some(answer));
            }
            Err(error) => error,
        };
        let said = format!("{error:#}");
        if !is_transient(&said) {
            return Err(error);
        }
        let absent = self.absent_since.get_or_insert(began).elapsed();
        if absent > self.tolerance {
            return Err(LostContact {
                packet: self.packet.clone(),
                absence: absence_named(&said),
                tolerance: self.tolerance.as_secs(),
                last: said,
            }
            .into());
        }
        eprintln!(
            "boss gate: {} ({}s) — a deploy rolls it briefly; the gate itself is unaffected, \
             still waiting",
            absence_named(&said),
            absent.as_secs()
        );
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: &str = "b5be4885-0000-4000-8000-000000000001";

    fn failed() -> Result<()> {
        Err(anyhow::anyhow!(
            "jobs api GET /api/jobs/{PACKET} -> 500 Internal Server Error: storage failure"
        ))
    }

    /// An absence inside the tolerance is waited out, an answer ends it,
    /// and the next absence starts its own clock.
    #[test]
    fn an_absence_is_waited_out_and_an_answer_resets_it() {
        let mut contact = Contact::new(PACKET, Duration::from_secs(180));
        let now = Instant::now();
        let long_ago = now - Duration::from_secs(100);
        assert!(contact.judge(long_ago, failed()).unwrap().is_none());
        assert!(contact.judge(now, Ok(())).unwrap().is_some());
        assert!(contact.judge(long_ago, failed()).unwrap().is_none());
        assert_eq!(contact.absent_since, Some(long_ago));
    }

    /// Past the tolerance the wait ends as LOST CONTACT: its own code, the
    /// gate-run to watch, and no word that reads as a verdict.
    #[test]
    fn past_the_tolerance_the_wait_says_lost_contact_and_names_the_gate_run() {
        let mut contact = Contact::new(PACKET, Duration::from_secs(180));
        let error = contact
            .judge(Instant::now() - Duration::from_secs(181), failed())
            .unwrap_err();
        assert_eq!(lost_contact_exit(&error), Some(75), "{error:#}");
        // A caller's context does not hide the code.
        let wrapped = error.context("the caller's own line");
        assert_eq!(lost_contact_exit(&wrapped), Some(75));
        let said = format!("{wrapped:#}");
        for want in [
            "LOST CONTACT, not a verdict",
            "boss gate b5be4885-0000-4000-8000-000000000001 --wait",
            "500 Internal Server Error",
        ] {
            assert!(said.contains(want), "{want:?} missing: {said}");
        }
        assert!(!said.contains("gate verdict"), "{said}");
    }

    /// A refusal is an answer: it ends the wait at once and is not lost
    /// contact, or the tolerance would be a blindfold.
    #[test]
    fn a_refusal_ends_the_wait_and_is_not_lost_contact() {
        let mut contact = Contact::new(PACKET, Duration::from_secs(180));
        let refused: Result<()> = Err(anyhow::anyhow!(
            "jobs api GET /api/jobs/x -> 403 Forbidden: outside your scope"
        ));
        let error = contact.judge(Instant::now(), refused).unwrap_err();
        assert_eq!(lost_contact_exit(&error), None);
    }

    /// `boss gate` is the one verb that spends the code, in its own arm.
    #[test]
    fn the_gate_arm_exits_on_lost_contact() {
        let main = include_str!("../main.rs");
        let arm = &main[main.find("gate::run(").expect("the gate arm")..];
        let arm = &arm[..arm.find("Commands::Queue").expect("the next arm")];
        assert!(
            arm.contains("gate::lost_contact_exit(") && arm.contains("std::process::exit(code)"),
            "{arm}"
        );
    }

    /// A PEER THAT ACCEPTS AND NEVER ANSWERS (25b7ccba): every attempt
    /// carries a whole-request deadline, its failure is one the wait rides
    /// out, and the next attempt opens a new connection.
    #[tokio::test]
    async fn a_peer_that_never_answers_costs_one_deadline_and_no_pooled_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen, mut accepted) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let _ = seen.send(socket);
            }
        });
        let http = client_within(Duration::from_secs(5), Duration::from_millis(200)).unwrap();
        let mut held = Vec::new();
        for attempt in 1..=2 {
            let answer = tokio::time::timeout(
                Duration::from_secs(10),
                crate::sor_client::api_at(
                    &http,
                    &base,
                    reqwest::Method::GET,
                    &format!("/api/jobs/{PACKET}"),
                    None,
                ),
            )
            .await
            .unwrap_or_else(|_| panic!("attempt {attempt} carries no deadline of its own"));
            let error = format!("{:#}", answer.unwrap_err());
            assert!(is_transient(&error), "attempt {attempt}: {error}");
            held.push(accepted.recv().await.expect("a fresh connection"));
        }
    }
}
