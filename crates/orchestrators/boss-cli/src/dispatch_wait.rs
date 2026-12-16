//! `boss dispatch --wait` (design 3425caf6 D3, item d5df7700): the
//! waiting is the VERB'S, and it holds nothing on the record.
//!
//! A dispatch that found no room — a named dispatch that read a full
//! pool before it claimed ([`crate::dispatch::NoDispatchRoom`], D2), or a
//! pull whose run met one and was ended with its step handed back
//! ([`crate::dispatch::NoPullRoom`], D4) — holds no claim, no run and no
//! place in a line. Without `--wait` it exits 75 and the seat asks again
//! on a later turn. With it, the verb asks the SAME room question again
//! (`GET /api/claims/room`, judged by [`crate::dispatch::room_reading`],
//! the predicate D2's check reads) every [`EVERY`], and when the answer is
//! room it runs the dispatch again from the top — a fresh attempt, so a
//! pull mints a fresh request id and nothing a server already answered is
//! sent twice. The deadline at [`AT_MOST`] bounds the room reads and
//! prevents another attempt from starting. On expiry the caller gets
//! the last no-room refusal and exits 75 as before.
//!
//! WHY NOTHING IS KEPT. D1 measured 518 of 518 capacity refusals reading
//! "position 1 of 1" in a line nobody held: a place that outlives its
//! owner strands work. So while waiting the verb claims nothing and
//! writes nothing — a room read is a GET — and an unreadable room is
//! read again, never taken as room: no evidence is not a pass. A room
//! read that answers room is still only advice; the re-run's own claim
//! door is the judge, exactly as on the first attempt.
//!
//! WHAT A RE-RUN COSTS (review 05af5230 F3). An advisory reading (a
//! refusal other than an exhausted pool or a slot kept for another
//! profile) also ends a wait and re-runs the attempt. For a pull each re-run files a run, claims and
//! ends it, so if the room read and the claim door disagree persistently
//! the verb re-pulls every [`EVERY`]: up to about 80 filed-and-ended runs
//! in one wait. It is bounded, and the sleep between attempts claims
//! nothing; "claims nothing while it waits" means between attempts.
//!
//! Where it does not wait: `--launch`, which skips D2's room read so a
//! full pool meets the building claim instead (review F2: the flags are
//! refused together rather than accepted and inert), and a named dispatch whose room read said room but whose building
//! claim then met a full pool — that race ends as before, not as no room.

use std::time::Duration;

use anyhow::Result;
use serde_json::Value;
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::dispatch::{RoomReading, is_no_room, room_reading, room_to_read};

/// How often a waiting dispatch reads room again (design 3425caf6 D3).
pub(crate) const EVERY: Duration = Duration::from_secs(15);

/// The most a dispatch waits for room before it stops (design 3425caf6
/// D3): the bound that keeps a waiting seat from becoming a held one.
pub(crate) const AT_MOST: Duration = Duration::from_secs(20 * 60);

/// Run `attempt`; while it ends in no room, read room through `read`
/// every [`EVERY`] and run it again when room appears, for at most
/// [`AT_MOST`]. Any other outcome — a dispatch, an empty inbox, a
/// refusal of any other kind — is returned at once. What it has to say
/// goes to stderr.
pub(crate) async fn waiting<A, AF, R, RF>(attempt: A, read: R) -> Result<()>
where
    A: FnMut() -> AF,
    AF: std::future::Future<Output = Result<()>>,
    R: Fn(String) -> RF,
    RF: std::future::Future<Output = Result<Option<Value>>>,
{
    waiting_saying(attempt, read, |line| eprintln!("{line}")).await
}

/// [`waiting`], with what it says handed to `say`, so a test can read
/// the lines a waiting seat prints (review 05af5230 F1).
pub(crate) async fn waiting_saying<A, AF, R, RF, S>(
    mut attempt: A,
    read: R,
    mut say: S,
) -> Result<()>
where
    A: FnMut() -> AF,
    AF: std::future::Future<Output = Result<()>>,
    R: Fn(String) -> RF,
    RF: std::future::Future<Output = Result<Option<Value>>>,
    S: FnMut(String),
{
    let started = Instant::now();
    let deadline = started + AT_MOST;
    let mut outcome = attempt().await;
    loop {
        let refused = match outcome {
            Err(error) if is_no_room(&error) => error,
            other => return other,
        };
        // The room question the refusal was judged by. A no-room refusal
        // that cannot say it is one this verb cannot ask again: stop,
        // and the caller exits 75 as without --wait.
        let Some(path) = room_to_read(&refused) else {
            say(
                "boss dispatch --wait: the refusal names no room read to ask again; stopping"
                    .to_string(),
            );
            return Err(refused);
        };
        // SAY IT WAITS (review 05af5230 F1): without these lines a waiting
        // dispatch was silent for up to twenty minutes, which reads the
        // same as a hung verb. The refusal names the pool; the second
        // line names the bound, the cadence and the question it asks.
        say(format!("{refused:#}"));
        say(waiting_line(&path));
        let room_available = async {
            loop {
                sleep_until((Instant::now() + EVERY).min(deadline)).await;
                if Instant::now() >= deadline {
                    return false;
                }
                match room_reading(read(path.clone()).await) {
                    RoomReading::Room | RoomReading::Advisory { .. } => return true,
                    RoomReading::Full { .. } | RoomReading::Unread(_) => {}
                }
            }
        };
        // A response can resolve in the same poll as the deadline.
        // Check the clock again before starting an attempt that can write.
        if timeout_at(deadline, room_available).await.unwrap_or(false) && Instant::now() < deadline
        {
            say(format!(
                "boss dispatch --wait: room after {} s; dispatching again",
                started.elapsed().as_secs()
            ));
            if Instant::now() < deadline {
                outcome = attempt().await;
                continue;
            }
        }
        say(format!(
            "boss dispatch --wait: no room after {} minutes; stopping, holding nothing",
            AT_MOST.as_secs() / 60
        ));
        return Err(refused);
    }
}

/// The line a dispatch prints when it starts waiting (review 05af5230
/// F1), so a seat or an operator can tell waiting from wedged.
pub(crate) fn waiting_line(path: &str) -> String {
    format!(
        "boss dispatch --wait: waiting up to {} minutes for room, reading {path} every {} s, holding nothing",
        AT_MOST.as_secs() / 60,
        EVERY.as_secs()
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::json;

    use super::*;
    use crate::dispatch::NoDispatchRoom;

    const PATH: &str =
        "/api/claims/room?holder=agent-claude-b&model=opus-5-5&profile=builder&step=s";

    fn no_room() -> anyhow::Error {
        NoDispatchRoom {
            pool: "host:w-1".into(),
            why: boss_jobs::flow_resources::CAPACITY_EXHAUSTED.into(),
            room: PATH.into(),
        }
        .into()
    }

    fn kept() -> Result<Option<Value>> {
        Ok(Some(json!({
            "room": false, "pool": "host:w-1", "why": "slot-kept", "observed": []
        })))
    }

    fn full() -> Result<Option<Value>> {
        Ok(Some(json!({
            "room": false, "pool": "host:w-1",
            "why": boss_jobs::flow_resources::CAPACITY_EXHAUSTED, "observed": []
        })))
    }

    fn room() -> Result<Option<Value>> {
        Ok(Some(json!({"room": true, "observed": []})))
    }

    fn advisory() -> Result<Option<Value>> {
        Ok(Some(json!({
            "room": false, "pool": "host:w-1",
            "why": "missing-measurement", "observed": []
        })))
    }

    /// ROOM APPEARS, THE DISPATCH RUNS AGAIN. Two full readings, then
    /// room: the dispatch is attempted a second time, after three reads
    /// fifteen seconds apart, each asking the refusal's own question.
    #[tokio::test(start_paused = true)]
    async fn a_full_pool_is_read_again_and_the_dispatch_rerun_when_room_appears() {
        let attempts = RefCell::new(0);
        let reads = RefCell::new(Vec::new());
        let answers = RefCell::new(vec![room(), full(), full()]);
        let started = tokio::time::Instant::now();
        let ended = waiting(
            || {
                *attempts.borrow_mut() += 1;
                let n = *attempts.borrow();
                async move { if n == 1 { Err(no_room()) } else { Ok(()) } }
            },
            |path| {
                reads.borrow_mut().push(path);
                let answer = answers.borrow_mut().pop().expect("an answer");
                async move { answer }
            },
        )
        .await;
        assert!(ended.is_ok(), "{ended:?}");
        assert_eq!(*attempts.borrow(), 2);
        assert_eq!(*reads.borrow(), vec![PATH.to_string(); 3]);
        assert_eq!(started.elapsed(), EVERY * 3);
    }

    /// A KEPT SLOT IS WAITED ON TOO (review 9e5b4462 F1). Read as advice,
    /// it ended the wait and ran the dispatch again into the same refusal,
    /// filing and ending a run every fifteen seconds.
    #[tokio::test(start_paused = true)]
    async fn a_wait_reads_a_kept_slot_as_no_room_and_does_not_dispatch_again() {
        let attempts = RefCell::new(0);
        let answers = RefCell::new(vec![room(), kept(), kept()]);
        let started = tokio::time::Instant::now();
        let ended = waiting(
            || {
                *attempts.borrow_mut() += 1;
                let n = *attempts.borrow();
                async move { if n == 1 { Err(no_room()) } else { Ok(()) } }
            },
            |_| {
                let answer = answers.borrow_mut().pop().expect("an answer");
                async move { answer }
            },
        )
        .await;
        assert!(ended.is_ok(), "{ended:?}");
        assert_eq!(started.elapsed(), EVERY * 3, "it waits out both readings");
        assert_eq!(*attempts.borrow(), 2);
    }

    /// BOUNDED. A pool that never has room stops the wait at twenty
    /// minutes with the no-room refusal (exit 75 at the caller), having
    /// attempted the dispatch once: waiting claims nothing.
    #[tokio::test(start_paused = true)]
    async fn the_wait_stops_at_twenty_minutes_and_claims_nothing_meanwhile() {
        let attempts = RefCell::new(0);
        let reads = RefCell::new(0);
        let said = RefCell::new(Vec::new());
        let started = tokio::time::Instant::now();
        let ended = waiting_saying(
            || {
                *attempts.borrow_mut() += 1;
                async { Err(no_room()) }
            },
            |_| {
                *reads.borrow_mut() += 1;
                async { full() }
            },
            |line| said.borrow_mut().push((started.elapsed(), line)),
        )
        .await;
        let error = ended.expect_err("no room is never a success");
        assert!(is_no_room(&error), "{error:#}");
        assert_eq!(*attempts.borrow(), 1);
        assert_eq!(*reads.borrow(), 79);
        assert_eq!(started.elapsed(), AT_MOST);
        // SAYS IT WAITS (review 05af5230 F1): the refusal naming the pool
        // and the waiting line are printed at the START, before the first
        // sleep, and the stop at the end — never twenty silent minutes.
        let zero = Duration::ZERO;
        assert_eq!(
            *said.borrow(),
            vec![
                (zero, format!("{:#}", no_room())),
                (zero, waiting_line(PATH)),
                (
                    AT_MOST,
                    "boss dispatch --wait: no room after 20 minutes; stopping, holding nothing"
                        .to_string()
                ),
            ]
        );
        assert!(
            said.borrow()[0].1.contains("host:w-1"),
            "{:?}",
            said.borrow()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_poll_due_at_the_deadline_cannot_restart_dispatch() {
        for answer in [room, advisory] {
            let attempts = RefCell::new(0);
            let reads = RefCell::new(0);
            let started = tokio::time::Instant::now();
            let ended = waiting(
                || {
                    *attempts.borrow_mut() += 1;
                    let n = *attempts.borrow();
                    async move { if n == 1 { Err(no_room()) } else { Ok(()) } }
                },
                |_| {
                    *reads.borrow_mut() += 1;
                    let n = *reads.borrow();
                    async move { if n == 80 { answer() } else { full() } }
                },
            )
            .await;

            let error = ended.expect_err("a poll due at expiry cannot restart dispatch");
            assert!(is_no_room(&error), "{error:#}");
            assert_eq!(error.to_string(), no_room().to_string());
            assert_eq!(*attempts.borrow(), 1);
            assert_eq!(*reads.borrow(), 79);
            assert_eq!(started.elapsed(), AT_MOST);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_room_read_is_cancelled_at_the_deadline() {
        for answer in [full, room, advisory] {
            let attempts = RefCell::new(0);
            let reads = RefCell::new(0);
            let started = tokio::time::Instant::now();
            let ended = waiting(
                || {
                    *attempts.borrow_mut() += 1;
                    let n = *attempts.borrow();
                    async move { if n == 1 { Err(no_room()) } else { Ok(()) } }
                },
                |_| {
                    *reads.borrow_mut() += 1;
                    let n = *reads.borrow();
                    async move {
                        if n == 79 {
                            tokio::time::sleep(EVERY * 2).await;
                            answer()
                        } else {
                            full()
                        }
                    }
                },
            )
            .await;

            let error = ended.expect_err("a late answer cannot restart dispatch");
            assert!(is_no_room(&error), "{error:#}");
            assert_eq!(error.to_string(), no_room().to_string());
            assert_eq!(*attempts.borrow(), 1);
            assert_eq!(*reads.borrow(), 79);
            assert_eq!(started.elapsed(), AT_MOST);
        }
    }

    /// A WAIT SAYS IT WAITS (review 05af5230 F1). The line printed when
    /// the wait starts names the bound, the cadence, the room question
    /// and that nothing is held, so a waiting verb never reads as a hung
    /// one.
    #[test]
    fn the_waiting_line_names_the_bound_the_cadence_and_the_room_read() {
        assert_eq!(
            waiting_line(PATH),
            format!(
                "boss dispatch --wait: waiting up to 20 minutes for room, reading {PATH} every 15 s, holding nothing"
            )
        );
    }

    /// NO EVIDENCE IS NOT A PASS. An unreadable room is read again, never
    /// taken as room, so it re-runs nothing and stops at the bound.
    #[tokio::test(start_paused = true)]
    async fn an_unreadable_room_is_not_room() {
        let attempts = RefCell::new(0);
        let ended = waiting(
            || {
                *attempts.borrow_mut() += 1;
                async { Err(no_room()) }
            },
            |_| async { Err(anyhow::anyhow!("GET /api/claims/room -> 503")) },
        )
        .await;
        assert!(is_no_room(&ended.expect_err("bounded")));
        assert_eq!(*attempts.borrow(), 1);
    }

    /// Anything but no room ends the wait at once and reads nothing: a
    /// refusal of another kind, and a dispatch that went through.
    #[tokio::test(start_paused = true)]
    async fn any_other_outcome_ends_the_wait_at_once() {
        let reads = RefCell::new(0);
        let refused = waiting(
            || async { Err(anyhow::anyhow!("URGENT FIRST")) },
            |_| {
                *reads.borrow_mut() += 1;
                async { room() }
            },
        )
        .await;
        assert_eq!(
            format!("{:#}", refused.expect_err("refused")),
            "URGENT FIRST"
        );
        assert!(
            waiting(|| async { Ok(()) }, |_| async { room() })
                .await
                .is_ok()
        );
        assert_eq!(*reads.borrow(), 0);
    }
}
