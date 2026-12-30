//! `boss-factory-observer`: the factory-loop lifecycle observer's process,
//! the one its own pod runs (backlog 7bfa8db1, next_action step 3; designs
//! 89530c55, 38d4db5b Q1, b1a57de0 and 3c174524).
//!
//! WHY. The observer's program (`FactoryObserver`, car 976fc55a) decides
//! which launches to watch and files what each seat's pod proves, and
//! nothing started it. This starts it: built on the observer credential
//! the pod's mounted Secret holds, presented to the jobs API, and the pod's
//! own ServiceAccount token presented to the cluster API, which lets it
//! `get` pods in the seats' namespace and nothing else
//! (infra/cluster/manifests/boss-factory-observer.yaml).
//!
//! WHAT IT READS, all from its environment, each REQUIRED — a default
//! would let a missing line in the manifest point the observer somewhere
//! it was never meant to look:
//!   * `BOSS_JOBS_URL` — the jobs API;
//!   * `BOSS_OBSERVER_API_SERVER` — the cluster API, an https URL;
//!   * `BOSS_OBSERVER_NAMESPACE` — where the seats' pods are (design
//!     b1a57de0 decision 3 keeps them in boss-dev);
//!   * `BOSS_OBSERVER_BEAT_FILE` — the file it dates every round and every
//!     page of a long list, which the
//!     pod's liveness probe reads (review 33812434 A2). It must be writable
//!     at the start, or the process exits 1.
//!
//! The credential's directory is the jobs API's own setting for the same
//! Secret (`BOSS_OBSERVER_CREDENTIAL_DIR`, default
//! /etc/boss/observer-credential), and the slot is the factory loop's
//! `current` (`cycle::pod`).
//!
//! WHEN IT STOPS. On SIGTERM or SIGINT the program is told to stop: each
//! watch ends between its cycles once a filing under way is answered, and
//! the process exits 0. When the credential changes the program is built
//! again in place (`cycle::pod::serve`), so a rotation needs no restart.
//! Anything else that ends it — an unreadable credential, a program that
//! could not be built, one that ended on an error — exits 1 naming why, and
//! the pod's restart is the retry.
//!
//! WHAT IT SAYS. To its log only: the waits, starts and rotations, every
//! watch started and ended, each round of each root, and every list. A run
//! of failed lists is warned with its count and the time of the last whole
//! list, and an ERROR once that gap reaches the heartbeat (review b415f319
//! F1). A read that failed is a warning, and a process with nothing to report
//! says so once for each heartbeat, so a silent log is a stopped process
//! (review 33812434 A2). No credential, token or header value is ever logged.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;

use boss_jobs::observer_credential;
use boss_jobs::root_invocation::observer::factory_pod::cycle::CycleOutcome;
use boss_jobs::root_invocation::observer::factory_pod::cycle::pod::{
    ListNote, Listing, MountedSlot, Pulse, Served, Unserved, beat, keep_beat, serve,
};
use boss_jobs::root_invocation::observer::factory_pod::cycle::program::{FactoryObserver, Report};
use boss_jobs::root_invocation::observer::factory_pod::launch::FACTORY_LOOP_ADAPTER;
use boss_jobs::root_invocation::observer::{OBSERVER_PERIOD_SECONDS, lifecycle_max_age};
use chrono::Utc;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

const JOBS_URL_ENV: &str = "BOSS_JOBS_URL";
const API_SERVER_ENV: &str = "BOSS_OBSERVER_API_SERVER";
const NAMESPACE_ENV: &str = "BOSS_OBSERVER_NAMESPACE";
const BEAT_FILE_ENV: &str = "BOSS_OBSERVER_BEAT_FILE";

fn required(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value.trim().to_string()),
        _ => Err(format!("{name} is not set; it has no default")),
    }
}

/// What the log remembers between reports, and the beat every period sends.
struct Voice {
    listing: Mutex<Listing>,
    pulse: Mutex<Pulse>,
    beats: watch::Sender<()>,
}

impl Voice {
    /// `f` on the pulse, whoever last panicked holding it.
    fn pulse<T>(&self, f: impl FnOnce(&mut Pulse) -> T) -> T {
        f(&mut self.pulse.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// The process went round once more.
    fn went_round(&self) {
        self.beats.send_replace(());
    }
}

/// One program report, to the log.
fn tell(voice: &Voice, report: Report<'_>) {
    let noted = voice
        .listing
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .note(&report, Utc::now());
    if noted.is_some() {
        voice.went_round();
    }
    match (report, noted) {
        (Report::Listed(launches), Some(ListNote::Whole { after_failed: 0 })) => {
            if voice.pulse(|p| p.due(Utc::now())) {
                info!(launches, "observing; the unfinished launches list whole");
            }
        }
        (Report::Listed(launches), Some(ListNote::Whole { after_failed })) => {
            info!(
                launches,
                after_failed, "listed the unfinished launches again, after failed lists"
            );
        }
        (
            Report::Unlisted(why),
            Some(ListNote::Missing {
                failed,
                since,
                overdue: true,
            }),
        ) => {
            error!(
                %why, failed, %since,
                "ALARM: no whole list of unfinished launches has been read for a heartbeat; \
                 launches recorded since are unwatched and finished ones are still watched"
            );
        }
        (Report::Unlisted(why), Some(ListNote::Missing { failed, since, .. })) => {
            warn!(%why, failed, %since, "the unfinished launches could not be listed; no watch was started or ended");
        }
        (
            Report::Paged,
            Some(ListNote::Underway {
                since,
                overdue: true,
            }),
        ) => {
            if voice.pulse(|p| p.due(Utc::now())) {
                error!(
                    %since,
                    "ALARM: the list of unfinished launches has been arriving for a heartbeat and \
                     is not whole; launches recorded since are unwatched"
                );
            }
        }
        (Report::Paged, _) => debug!("a page of the unfinished launches arrived"),
        (Report::Started(invocation), _) => info!(%invocation, "watching a launch"),
        (Report::Ended(invocation), _) => info!(%invocation, "stopped watching a launch"),
        (Report::Round(invocation, outcome), _) => match outcome {
            CycleOutcome::NotDue => debug!(%invocation, "nothing due"),
            CycleOutcome::Filed(attested) => info!(%invocation, ?attested, "filed"),
            CycleOutcome::NoEvidence(why) if why.is_unread() => {
                warn!(%invocation, %why, "a read failed, so nothing was filed for this root")
            }
            CycleOutcome::NoEvidence(why) => info!(%invocation, %why, "no evidence"),
            CycleOutcome::Refused(why) => warn!(%invocation, %why, "the intake refused the filing"),
            CycleOutcome::AlreadyStopped { why, .. } => {
                info!(%invocation, %why, "the root's stop is already kept")
            }
            CycleOutcome::Unknown { why, .. } => {
                warn!(%invocation, %why, "the filing went unanswered; it is filed again")
            }
        },
        // Listing notes a Listed as Whole and an Unlisted as Missing, so no
        // other pairing occurs; one that did would say nothing worth a line.
        (Report::Listed(_) | Report::Unlisted(_), _) => {}
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .compact()
        .init();

    let config = (
        required(JOBS_URL_ENV),
        required(API_SERVER_ENV),
        required(NAMESPACE_ENV),
        required(BEAT_FILE_ENV),
    );
    let (jobs_api, api_server, namespace, beat_file) = match config {
        (Ok(j), Ok(a), Ok(n), Ok(b)) => (j, a, n, PathBuf::from(b)),
        (j, a, n, b) => {
            for why in [j.err(), a.err(), n.err(), b.err()].into_iter().flatten() {
                error!("{why}");
            }
            return ExitCode::from(2);
        }
    };
    // Written before anything else, so a pod with no beat file runs a build
    // that writes none, and the probe can tell it from a stopped one.
    if let Err(e) = beat(&beat_file).await {
        error!(error = %e, file = %beat_file.display(), "the beat file cannot be written");
        return ExitCode::FAILURE;
    }
    let (beats, heard) = watch::channel(());
    tokio::spawn(async move {
        keep_beat(&beat_file, heard, |e| {
            error!(error = %e, file = %beat_file.display(), "the beat was not written");
        })
        .await;
    });
    let (told, stop) = watch::channel(false);
    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(terminate) => terminate,
        Err(e) => {
            error!(error = %e, "SIGTERM cannot be heard, so the observer could not stop cleanly");
            return ExitCode::FAILURE;
        }
    };
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => info!("SIGTERM: stopping"),
            _ = tokio::signal::ctrl_c() => info!("SIGINT: stopping"),
        }
        let _ = told.send(true);
    });

    let dir = observer_credential::dir();
    let slot = MountedSlot::new(&dir, FACTORY_LOOP_ADAPTER);
    let voice = Voice {
        listing: Mutex::new(Listing::new(lifecycle_max_age(), Utc::now())),
        pulse: Mutex::new(Pulse::new(lifecycle_max_age())),
        beats,
    };
    info!(
        adapter = FACTORY_LOOP_ADAPTER,
        credential_dir = %dir.display(),
        jobs_api = %jobs_api,
        api_server = %api_server,
        namespace = %namespace,
        "boss-factory-observer starting"
    );
    let (jobs_api, api_server, namespace, voice) = (&jobs_api, &api_server, &namespace, &voice);
    let served = serve(
        &slot,
        std::time::Duration::from_secs(OBSERVER_PERIOD_SECONDS),
        stop,
        |credential, until| async move {
            let program = FactoryObserver::in_pod(jobs_api, &credential, api_server, namespace)
                .map_err(Unserved::Unbuilt)?;
            drop(credential);
            program
                .run(Utc::now, |report| tell(voice, report), until)
                .await
                .map_err(Unserved::Ended)?;
            Ok::<(), Unserved>(())
        },
        |served| match served {
            Served::Waiting => {
                voice.went_round();
                if voice.pulse(|p| p.due(Utc::now())) {
                    warn!(
                        "the observer credential's slot holds no value yet; nothing is observed \
                         until the broker's first mint"
                    );
                }
            }
            Served::Started => {
                voice.pulse(Pulse::restart);
                info!("observing under the credential the slot holds");
            }
            Served::Rotated => {
                voice.pulse(Pulse::restart);
                info!("the observer credential changed; the program stopped and is built again")
            }
        },
    )
    .await;
    match served {
        Ok(()) => {
            info!("boss-factory-observer stopped");
            ExitCode::SUCCESS
        }
        Err(why) => {
            error!(%why, "boss-factory-observer ended");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_jobs::root_invocation::observer::factory_pod::launch_record::LaunchRefusal;

    /// What the liveness probe reads: every report about a list, whole,
    /// failed or still arriving, beats; one about a single root does not,
    /// since it says nothing of the list.
    #[test]
    fn every_report_about_a_list_beats_and_one_about_a_root_does_not() {
        let (beats, mut heard) = watch::channel(());
        let voice = Voice {
            listing: Mutex::new(Listing::new(lifecycle_max_age(), Utc::now())),
            pulse: Mutex::new(Pulse::new(lifecycle_max_age())),
            beats,
        };
        let root = uuid::Uuid::from_u128(1);
        let down = LaunchRefusal::Unavailable;
        for (report, beat) in [
            (Report::Listed(0), true),
            (Report::Unlisted(&down), true),
            (Report::Paged, true),
            (Report::Started(root), false),
            (Report::Round(root, &CycleOutcome::NotDue), false),
            (Report::Ended(root), false),
        ] {
            tell(&voice, report);
            assert_eq!(heard.has_changed().unwrap(), beat, "{report:?}");
            heard.mark_unchanged();
        }
    }
}
