//! What `tracing` logged while one closure ran, read by a test that
//! shares its binary with others (backlog 8a2b216a gap 3).
//!
//! WHY THIS EXISTS. A thread-scoped subscriber (`with_default`) sees
//! only its own thread's events, but `tracing-core` caches each
//! callsite's INTEREST for the whole process. While one dispatcher is
//! registered, a callsite registering for the first time takes its
//! interest from the REGISTERING thread's default (tracing-core 0.1.36,
//! `callsite.rs`, `Rebuilder::JustOne`), so a sibling test on a thread
//! with no subscriber that reaches the callsite first caches `never`,
//! and the capture reads a log with the line missing. Four captures in
//! three crates stood in that shape (`machine_token`, `machine_gate`,
//! `runner_credential`, `credential_issuer`); a934e9a0 is the flake one
//! of them made. Measured here, not reasoned: the test below fails that
//! way every run (left 0, right 1) without the fix.
//!
//! THE FIX. Before it installs, the capture pins a SECOND dispatcher for
//! the life of the process — one that wants nothing. With two
//! registered, a new callsite's interest is the union over EVERY live
//! dispatcher, the capture's included whatever thread registers it, and
//! "this one wants it, that one does not" is cached as "ask every time".
//! A dispatcher registering rebuilds every callsite under the same
//! lock, so the order of the two does not matter either.
//!
//! The shape that needs no fix is still a capturing test alone in its
//! own `tests/*.rs` binary under `set_global_default`. This is the
//! capture for a test that cannot move there because it reads private
//! items. `boss-testing/tests/a_log_capturing_test_owns_its_process.rs`
//! refuses a thread-scoped install anywhere but here.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The second dispatcher, registered once and never dropped (the
/// registry holds dispatchers weakly).
fn pin_a_second_dispatcher() {
    static SECOND: OnceLock<tracing::Dispatch> = OnceLock::new();
    SECOND.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
}

/// `f`'s value, and everything logged on this thread at `max` or above
/// while it ran, as plain text (no colour, no timestamp).
pub fn capture<T>(max: tracing::Level, f: impl FnOnce() -> T) -> (T, String) {
    pin_a_second_dispatcher();
    let buf = Buf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(max)
        .with_ansi(false)
        .without_time()
        .with_writer(move || writer.clone())
        .finish();
    let value = tracing::subscriber::with_default(subscriber, f);
    let bytes = buf.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
    (value, String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said() {
        tracing::warn!("log-capture: a line a sibling thread registered first");
    }

    /// The race, made deterministic: while the capture is live, a thread
    /// with no subscriber reaches a fresh callsite FIRST, then the
    /// capturing thread logs through the same one. Without the second
    /// dispatcher the callsite is cached `never` and the line is lost.
    #[test]
    fn a_callsite_a_sibling_thread_registered_first_is_still_captured() {
        let ((), logged) = capture(tracing::Level::WARN, || {
            std::thread::spawn(said).join().unwrap();
            said();
        });
        assert_eq!(
            logged
                .matches("a line a sibling thread registered first")
                .count(),
            1,
            "{logged:?}"
        );
    }
}
