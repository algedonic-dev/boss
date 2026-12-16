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
//!     b1a57de0 decision 3 keeps them in boss-dev).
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
//! F1). No credential, token or header value is ever logged.

use std::process::ExitCode;
use std::sync::Mutex;

use boss_jobs::observer_credential;
use boss_jobs::root_invocation::observer::factory_pod::cycle::CycleOutcome;
use boss_jobs::root_invocation::observer::factory_pod::cycle::pod::{
    ListNote, Listing, MountedSlot, Served, Unserved, serve,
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

fn required(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value.trim().to_string()),
        _ => Err(format!("{name} is not set; it has no default")),
    }
}

/// One program report, to the log; the list reports through `listing`.
fn tell(listing: &Mutex<Listing>, report: Report<'_>) {
    let noted = match listing.lock() {
        Ok(mut listing) => listing.note(&report, Utc::now()),
        Err(poisoned) => poisoned.into_inner().note(&report, Utc::now()),
    };
    match (report, noted) {
        (Report::Listed(launches), Some(ListNote::Whole { after_failed: 0 })) => {
            debug!(launches, "listed the unfinished launches");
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
        (Report::Started(invocation), _) => info!(%invocation, "watching a launch"),
        (Report::Ended(invocation), _) => info!(%invocation, "stopped watching a launch"),
        (Report::Round(invocation, outcome), _) => match outcome {
            CycleOutcome::NotDue => debug!(%invocation, "nothing due"),
            CycleOutcome::Filed(attested) => info!(%invocation, ?attested, "filed"),
            CycleOutcome::NoEvidence(why) => info!(%invocation, ?why, "no evidence"),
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
    );
    let (jobs_api, api_server, namespace) = match config {
        (Ok(j), Ok(a), Ok(n)) => (j, a, n),
        (j, a, n) => {
            for why in [j.err(), a.err(), n.err()].into_iter().flatten() {
                error!("{why}");
            }
            return ExitCode::from(2);
        }
    };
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
    let listing = Mutex::new(Listing::new(lifecycle_max_age(), Utc::now()));
    info!(
        adapter = FACTORY_LOOP_ADAPTER,
        credential_dir = %dir.display(),
        jobs_api = %jobs_api,
        api_server = %api_server,
        namespace = %namespace,
        "boss-factory-observer starting"
    );
    let (jobs_api, api_server, namespace, listing) = (&jobs_api, &api_server, &namespace, &listing);
    let served = serve(
        &slot,
        std::time::Duration::from_secs(OBSERVER_PERIOD_SECONDS),
        stop,
        |credential, until| async move {
            let program = FactoryObserver::in_pod(jobs_api, &credential, api_server, namespace)
                .map_err(Unserved::Unbuilt)?;
            drop(credential);
            program
                .run(Utc::now, |report| tell(listing, report), until)
                .await
                .map_err(Unserved::Ended)?;
            Ok::<(), Unserved>(())
        },
        |served| match served {
            Served::Waiting => warn!(
                "the observer credential's slot holds no value yet; nothing is observed until \
                 the broker's first mint"
            ),
            Served::Started => info!("observing under the credential the slot holds"),
            Served::Rotated => {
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
