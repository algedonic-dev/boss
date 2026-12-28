//! The gate line, served when there is something to launch: a seat that
//! frees and a request that is accepted each wake one pass, instead of
//! waiting for a cadence verb to reach its last step.
//!
//! A SEAT is one of the gates station's capacity, held by a gate Job from
//! its create to its terminal condition and taken by name (the reservation
//! module's own word is older).
//!
//! WHY (backlog 2ccde675, 2026-12-01). The resident supervisor ran only as
//! `Work::GateQueue`, the last act of every conductor verb. Measured that
//! day: train-reconcile fires every two minutes and runs 62-126 s before
//! its pass; a board runs 155-235 s, and the reconcile behind it waits
//! 120 s for the conductor's lock and leaves (18:14Z, 18:42Z, rc 4). Over
//! 96 car launches a seat stood free beside a queued run for a median
//! 112 s after a verdict (52 of them) and 90 s after an acceptance into a
//! free seat (44). The day's total is not read off those medians: it is
//! 2ccde675's own minute-by-minute count over the 24 h to ~17:00Z, in
//! which a bay stood free while a run waited for 118 minutes (about 125
//! bay-minutes), each stretch 3-5 minutes. This line once credited the
//! 118 minutes to the medians (corrected under df63e98c).
//!
//! WHAT A WAKE DECIDES: NOTHING. It runs the one pass the verbs run
//! ([`Conductor::supervise_line`]), which reads the hold, the policy, the
//! trains', main's and the dock's claims, the census and the line's order,
//! and takes its seat by name. A wake that was mistaken launches nothing.
//!
//! WITHOUT THE CONDUCTOR'S LOCK, AND WHAT STANDS IN ITS PLACE. That lock
//! is held for most of every two minutes, so a wake that waited for it
//! would run when the verb's own pass did. Two things keep it safe. Every
//! pass, the verbs' too, holds [`LINE_LOCK_FILE`], so two never judge one
//! line at once. And a wake YIELDS to a board: a board files its train
//! minutes after it starts, and until then the train has no claim this
//! pass could read, so a seat given away then would send the train to the
//! back of it (backlog 937634e8). The board's own pass, its last act,
//! serves the line. Every other conductor launch takes its seat by name
//! (backlog ac8d3157) and loses a race as a place in the line.
//!
//! THE CADENCE PASSES STAY, unchanged: whatever no wake saw, they serve.

use super::*;
use std::future::Future;
use std::sync::Arc;

/// The lock file, in the conductor's home, that keeps one line pass at a
/// time across the cadence process and the verbs' child processes.
pub(crate) const LINE_LOCK_FILE: &str = "gate-line.lock";

/// How long a pass waits for another. A pass that launches is seconds of
/// jobs-API and kubectl reads; one that outlasts this is reported, and
/// the next cadence pass serves the line.
pub(crate) const LINE_LOCK_WAIT: Duration = Duration::from_secs(60);

/// How often an ended gate's Job is asked whether its seat is free. The
/// judged-init helper runs on after the verdict (50 s is usual) and the
/// seat is held until it ends.
const SEAT_POLL: Duration = Duration::from_secs(5);

/// How long it is asked: past the helper's own 900 s deadline.
const SEAT_WAIT: Duration = Duration::from_secs(1200);

/// How often the newest open gate-run is read for a new request. One row:
/// a request behind a newer row is the cadence pass's.
const ACCEPT_POLL: Duration = Duration::from_secs(15);

/// What wakes the line, and the pass a shutdown must not cut: a process
/// that ends between a launch's sending claim and its recorded Job leaves
/// an outcome no pass may resend.
#[derive(Default)]
pub(crate) struct GateLine {
    wake: tokio::sync::Notify,
    pass: tokio::sync::Mutex<()>,
}

impl GateLine {
    /// Ask for one pass. Wakes that arrive during a pass become one more.
    pub(crate) fn wake(&self) {
        self.wake.notify_one();
    }

    /// Wait out the pass in flight, up to `budget`, and let no other
    /// start while the answer is held. `None` when it outlasts the budget.
    pub(crate) async fn settle(&self, budget: Duration) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        let held = tokio::time::timeout(budget, self.pass.lock()).await.ok();
        if held.is_none() {
            log(format!(
                "gate line: a pass is still running after {}s, leaving it",
                budget.as_secs()
            ));
        }
        held
    }
}

/// PURE: does the Job `job` still hold its seat, by this list of gate
/// Jobs? Until its terminal condition is written, which is the time a
/// [`Finished`] carries: the pod counts move first, and the seat's own
/// rule (`gate::job_live`) waits for the condition. A Job not listed
/// holds nothing.
fn holds_its_seat(jobs: &[GateJob], job: &str) -> bool {
    jobs.iter().any(|j| {
        j.name == job
            && j.finished
                .as_ref()
                .is_none_or(|finished| finished.at.is_empty())
    })
}

/// Wait until `job` gives its seat up. `false` when it has not inside
/// `limit`; a list that cannot be read is asked again, never "free".
async fn seat_freed(
    cluster: &dyn GateCluster,
    namespace: &str,
    job: &str,
    poll: Duration,
    limit: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if let Ok(jobs) = cluster.gate_jobs(namespace).await
            && !holds_its_seat(&jobs, job)
        {
            return true;
        }
        if tokio::time::Instant::now() + poll > deadline {
            return false;
        }
        tokio::time::sleep(poll).await;
    }
}

/// PURE: the id of a gate-run still waiting for the line to launch it:
/// open, carrying a durable request, and no native launch recorded.
fn waits_in_line(run: &Value) -> Option<&str> {
    let metadata = run.get("metadata")?;
    let waits = run.get("status").and_then(Value::as_str) == Some("open")
        && metadata
            .get(boss_jobs::gate_reservation::SUBMISSION)
            .is_some()
        && metadata
            .get(boss_jobs::gate_reservation::OBSERVATION)
            .is_none();
    run.get("id").and_then(Value::as_str).filter(|_| waits)
}

/// Is a boarding verb running, by the conductor's own lock? Its holder
/// writes its phase into the file and the flock says whether it still
/// runs, so the phase of a holder that left is not believed. The lock is
/// probed only when the file names a board, or nothing readable: a probe
/// is a shared hold for an instant, and a verb that never waits (a
/// cancel) must not meet one it did not have to.
fn a_board_holds_the_conductor(home: &Path) -> bool {
    let path = home.join("lock");
    let phase = match fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => None,
        Ok(text) => serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|holder| Some(holder.get("phase")?.as_str()?.to_string())),
    };
    if !matches!(phase.as_deref(), None | Some("board" | "run")) {
        return false;
    }
    let Ok(file) = File::open(&path) else {
        return true;
    };
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}

/// Run `pass` while holding [`LINE_LOCK_FILE`]. A lock that is busy past
/// `budget`, or a file that cannot be opened, runs nothing and answers
/// `unknown` with why: the line is judged by one pass or by none.
async fn under_the_line_lock<F>(
    home: &Path,
    budget: Duration,
    now: DateTime<Utc>,
    pass: F,
) -> Result<Value>
where
    F: Future<Output = Result<Value>> + Send,
{
    let why = match home_lock(home, LINE_LOCK_FILE, budget).await {
        VerdictLock::Held(file) => {
            let observation = pass.await;
            // Unlocked, not only closed: a child forked mid-pass may hold
            // a copy of the descriptor (a9ae095b).
            let _ = file.unlock();
            return observation;
        }
        VerdictLock::Busy => format!(
            "another gate line pass held {LINE_LOCK_FILE} for {}s; no pass ran",
            budget.as_secs()
        ),
        VerdictLock::Unavailable(why) => {
            format!("{LINE_LOCK_FILE} cannot be taken ({why}); no pass ran")
        }
    };
    Ok(json!({"contract_version":1,"state":"unknown","reason":why,
        "observed_at":now,"source_build":crate::built_from::built_from()}))
}

/// PURE: the journal line a woken pass earns: what it launched or
/// settled, or why it could not judge. A pass that found nothing to do is
/// silent.
fn pass_line(why: &str, observation: &Value) -> Option<String> {
    let of = |key: &str| {
        observation
            .pointer(&format!("/report/{key}"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let named = |rows: &[Value]| {
        rows.iter()
            .map(|r| r.as_str().or_else(|| r.get("packet")?.as_str()))
            .map(|id| id8(id.unwrap_or("?")))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut said = Vec::new();
    for (verb, rows) in [("launched", of("launched")), ("settled", of("settled"))] {
        if !rows.is_empty() {
            said.push(format!("{verb} {}", named(rows)));
        }
    }
    if observation.get("state").and_then(Value::as_str) != Some("completed") {
        let cause = ["error", "reason"]
            .iter()
            .find_map(|key| observation.get(*key).and_then(Value::as_str))
            .unwrap_or("no cause given");
        said.push(format!("UNKNOWN ({cause})"));
    }
    (!said.is_empty()).then(|| format!("gate line: {why}: {}", said.join("; ")))
}

/// What serving the line needs, as a port so the loop is tested without a
/// cluster or a jobs API.
#[async_trait]
trait Line: Send + Sync {
    /// The newest open gate-run, when it waits in line. `None` also when
    /// it cannot be read, which decides nothing but that no wake is due.
    async fn newest_waiting(&self) -> Option<String>;
    fn boarding(&self) -> bool;
    async fn pass(&self) -> Result<Value>;
}

#[async_trait]
impl Line for Conductor {
    async fn newest_waiting(&self) -> Option<String> {
        let page = self
            .api(
                Method::GET,
                "/api/jobs?kind=gate-run&status=open&limit=1",
                None,
            )
            .await
            .ok()??;
        waits_in_line(page.get("data")?.get(0)?).map(str::to_string)
    }

    fn boarding(&self) -> bool {
        a_board_holds_the_conductor(Path::new(&self.cfg.home))
    }

    async fn pass(&self) -> Result<Value> {
        self.supervise_line(boss_clock_client::wall_now()).await
    }
}

impl Conductor {
    /// One pass over the accepted requests: the verbs' `Work::GateQueue`
    /// and a wake both run this, so no pass runs outside the line lock.
    pub(super) async fn supervise_line(&self, now: DateTime<Utc>) -> Result<Value> {
        // The conductor's own ceiling: the gates station's bays (the sum of
        // its gate_hosts) every gate launch takes; the pass then holds it
        // to the capacity it reads strictly (item 0a78f8f8 — it was the
        // policy's gate_max_concurrent).
        let max = crate::gate::max_concurrent(&self.http).await;
        let pass = async {
            Ok(crate::gate::supervise_queue(
                &self.http,
                &self.cfg.jobs,
                Path::new(&self.cfg.clone),
                Path::new(&self.cfg.gate_manifest),
                &self.cfg.gate_namespace,
                max,
                now,
            )
            .await)
        };
        under_the_line_lock(Path::new(&self.cfg.home), LINE_LOCK_WAIT, now, pass).await
    }

    /// The gate-end watch's second half: once the ended gate's Job gives
    /// its seat up, wake the line.
    pub(super) async fn wake_when_the_seat_frees(&self, line: &GateLine, job: &str) {
        let namespace = &self.cfg.gate_namespace;
        if seat_freed(&*self.cluster, namespace, job, SEAT_POLL, SEAT_WAIT).await {
            line.wake();
        } else {
            log(format!(
                "gate line: Job {job} ended its gate but still holds its seat after {}s; \
                 the cadence passes serve the line",
                SEAT_WAIT.as_secs()
            ));
        }
    }
}

/// Serve the line for the life of this process.
pub(super) async fn serve_gate_line(conductor: Arc<Conductor>, line: Arc<GateLine>) {
    serve(&*conductor, &line, ACCEPT_POLL).await
}

async fn serve(port: &dyn Line, line: &GateLine, poll: Duration) {
    let mut seen = None;
    let mut next_read = tokio::time::Instant::now();
    loop {
        let why = tokio::select! {
            () = line.wake.notified() => "a seat freed",
            () = tokio::time::sleep_until(next_read) => {
                let newest = port.newest_waiting().await;
                next_read = tokio::time::Instant::now() + poll;
                if newest.is_none() || newest == seen {
                    continue;
                }
                seen = newest;
                "a request was accepted"
            }
        };
        if port.boarding() {
            log(format!(
                "gate line: {why}; left to the board that holds the conductor, whose last act \
                 is a pass"
            ));
            continue;
        }
        let _passing = line.pass.lock().await;
        let said = match port.pass().await {
            Ok(observation) => pass_line(why, &observation),
            Err(e) => Some(format!("gate line: {why}: no pass ran ({e:#})")),
        };
        if let Some(said) = said {
            log(said);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn job(name: &str, finished_at: Option<&str>) -> GateJob {
        GateJob {
            name: name.into(),
            uid: "uid".into(),
            packet: "packet".into(),
            created: "2026-12-01T17:42:40Z".into(),
            carrier: true,
            judged_init: true,
            inputs: Default::default(),
            finished: finished_at.map(|at| Finished {
                failed: false,
                reason: String::new(),
                at: at.into(),
            }),
        }
    }

    /// A gate that ended still holds its seat while its helper runs, and
    /// while the cluster has counted the pod but not yet ended the Job.
    #[test]
    fn a_job_holds_its_seat_until_its_terminal_condition() {
        assert!(holds_its_seat(&[job("a", None)], "a"), "the helper runs");
        assert!(
            holds_its_seat(&[job("a", Some(""))], "a"),
            "counted, not yet terminal"
        );
        let ended = [job("a", Some("2026-12-01T18:04:40Z")), job("b", None)];
        assert!(!holds_its_seat(&ended, "a"));
        assert!(
            !holds_its_seat(&[], "a"),
            "a Job that is gone holds nothing"
        );
    }

    /// The gate Jobs as each successive read answers them; the last
    /// answer stands.
    struct Reads(Mutex<std::collections::VecDeque<Result<Vec<GateJob>, String>>>);

    #[async_trait]
    impl GateCluster for Reads {
        async fn gate_jobs(&self, _: &str) -> Result<Vec<GateJob>> {
            let mut reads = self.0.lock().unwrap();
            let read = if reads.len() > 1 {
                reads.pop_front().unwrap()
            } else {
                reads[0].clone()
            };
            read.map_err(|e| anyhow!(e))
        }
        async fn gate_pod(&self, _: &str, _: &str) -> Result<GatePod> {
            bail!("the seat wait reads no pod")
        }
        async fn gate_log(&self, _: &str, _: &str) -> Result<String> {
            bail!("the seat wait reads no log")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_freed_seat_is_seen_on_the_read_after_it_frees() {
        let reads = |reads: Vec<Result<Vec<GateJob>, String>>| Reads(Mutex::new(reads.into()));
        let held = || Ok(vec![job("a", None)]);
        let cluster = reads(vec![
            held(),
            Err("the API server did not answer".into()),
            held(),
            Ok(vec![job("a", Some("2026-12-01T18:04:40Z"))]),
        ]);
        let began = tokio::time::Instant::now();
        assert!(seat_freed(&cluster, "boss-dev", "a", SEAT_POLL, SEAT_WAIT).await);
        assert_eq!(began.elapsed(), SEAT_POLL * 3, "an unread list is not free");
        // A seat that never frees is given back to the cadence passes.
        let stuck = reads(vec![held()]);
        let began = tokio::time::Instant::now();
        assert!(!seat_freed(&stuck, "boss-dev", "a", SEAT_POLL, SEAT_WAIT).await);
        assert!(began.elapsed() <= SEAT_WAIT, "{:?}", began.elapsed());
    }

    #[test]
    fn only_an_accepted_request_not_yet_launched_waits_in_line() {
        let run = |status: &str, metadata: Value| json!({"id": "r", "status": status, "metadata": metadata});
        let accepted = json!({"gate_submission": {}});
        assert_eq!(waits_in_line(&run("open", accepted.clone())), Some("r"));
        assert_eq!(waits_in_line(&run("closed", accepted)), None);
        assert_eq!(
            waits_in_line(&run("open", json!({"train_gate": true}))),
            None,
            "a train's gate is launched by its conductor"
        );
        let launched = json!({"gate_submission": {}, "gate_launch_observation": {}});
        assert_eq!(waits_in_line(&run("open", launched)), None);
    }

    /// Only a boarding verb that still runs: not a reconcile, not the
    /// phase a finished board left in the file, and not nothing at all.
    #[test]
    fn only_a_running_board_holds_the_wake_back() {
        let home = boss_testing::scratch_dir("gate-line-board");
        let path = home.join("lock");
        assert!(!a_board_holds_the_conductor(&home), "no conductor has run");
        let holder = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .unwrap();
        for (phase, yields) in [
            ("board", true),
            ("run", true),
            ("reconcile", false),
            ("refresh", false),
        ] {
            fs::write(&path, json!({"phase": phase, "pid": 1}).to_string()).unwrap();
            holder.try_lock().unwrap();
            assert_eq!(a_board_holds_the_conductor(&home), yields, "{phase} runs");
            holder.unlock().unwrap();
            assert!(!a_board_holds_the_conductor(&home), "{phase} has left");
        }
        // A holder that has taken the lock and not yet written its phase
        // is not shown to be anything but a board.
        fs::write(&path, "").unwrap();
        holder.try_lock().unwrap();
        assert!(a_board_holds_the_conductor(&home));
        holder.unlock().unwrap();
    }

    /// One pass at a time, across processes: a pass that finds the lock
    /// held runs nothing and says so, and a finished one leaves it free
    /// even while a forked copy of its descriptor lives.
    #[tokio::test]
    async fn no_pass_runs_beside_another() {
        let home = boss_testing::scratch_dir("gate-line-lock");
        let now = Utc::now();
        let short = Duration::from_millis(50);
        let ran = AtomicUsize::new(0);
        let pass = || async {
            ran.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"state": "completed"}))
        };
        let VerdictLock::Held(other) = home_lock(&home, LINE_LOCK_FILE, short).await else {
            panic!("a free lock was not taken");
        };
        let refused = under_the_line_lock(&home, short, now, pass())
            .await
            .unwrap();
        assert_eq!(refused["state"], "unknown", "{refused}");
        assert!(refused["reason"].as_str().unwrap().contains("no pass ran"));
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        // The verdict recorders' lock is another file: neither waits for
        // the other.
        assert!(matches!(
            verdict_lock(&home, short).await,
            VerdictLock::Held(_)
        ));
        other.unlock().unwrap();
        let ok = under_the_line_lock(&home, short, now, pass())
            .await
            .unwrap();
        assert_eq!(ok["state"], "completed");
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert!(matches!(
            home_lock(&home, LINE_LOCK_FILE, short).await,
            VerdictLock::Held(_)
        ));
        // A home that cannot hold the file runs no unserialised pass.
        let not_a_dir = home.join("plain-file");
        fs::write(&not_a_dir, "x").unwrap();
        let refused = under_the_line_lock(&not_a_dir, short, now, pass())
            .await
            .unwrap();
        assert_eq!(refused["state"], "unknown", "{refused}");
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_woken_pass_says_what_it_did_and_nothing_when_it_did_nothing() {
        let report = |launched: Value, settled: Value| json!({"state": "completed", "report": {"launched": launched, "settled": settled}});
        assert_eq!(
            pass_line("a seat freed", &report(json!([]), json!([]))),
            None
        );
        assert_eq!(
            pass_line(
                "a seat freed",
                &report(json!(["0123456789"]), json!([{"packet": "abcdefabcdef"}]))
            )
            .unwrap(),
            "gate line: a seat freed: launched 01234567; settled abcdefab"
        );
        let unknown = json!({"state": "unknown", "error": "census unreadable",
                             "report": {"launched": ["0123456789"]}});
        assert_eq!(
            pass_line("a seat freed", &unknown).unwrap(),
            "gate line: a seat freed: launched 01234567; UNKNOWN (census unreadable)"
        );
    }

    /// The line as the loop drives it: what is newest, whether a board
    /// runs, how long a pass takes and how many ran.
    #[derive(Default)]
    struct FakeLine {
        newest: Mutex<Option<String>>,
        boarding: std::sync::atomic::AtomicBool,
        passes: AtomicUsize,
        takes: Duration,
    }

    #[async_trait]
    impl Line for FakeLine {
        async fn newest_waiting(&self) -> Option<String> {
            self.newest.lock().unwrap().clone()
        }
        fn boarding(&self) -> bool {
            self.boarding.load(Ordering::SeqCst)
        }
        async fn pass(&self) -> Result<Value> {
            tokio::time::sleep(self.takes).await;
            self.passes.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"state": "completed"}))
        }
    }

    impl FakeLine {
        fn passes(&self) -> usize {
            self.passes.load(Ordering::SeqCst)
        }
    }

    /// Serve `fake` on a task of its own.
    fn served(fake: FakeLine) -> (Arc<FakeLine>, Arc<GateLine>) {
        let (fake, line) = (Arc::new(fake), Arc::new(GateLine::default()));
        let (f, l) = (fake.clone(), line.clone());
        tokio::spawn(async move { serve(&*f, &l, ACCEPT_POLL).await });
        (fake, line)
    }

    const A_MOMENT: Duration = Duration::from_millis(1);

    /// THE DEFECT: a freed seat launched nothing until the next verb's
    /// last act. It now runs a pass at once, one for a burst of wakes.
    #[tokio::test(start_paused = true)]
    async fn a_freed_seat_runs_a_pass_at_once() {
        let (fake, line) = served(FakeLine::default());
        tokio::time::sleep(ACCEPT_POLL * 3).await;
        assert_eq!(fake.passes(), 0, "an idle line is not polled with passes");
        line.wake();
        tokio::time::sleep(A_MOMENT).await;
        assert_eq!(fake.passes(), 1);

        let (slow, line) = served(FakeLine {
            takes: Duration::from_secs(5),
            ..FakeLine::default()
        });
        for _ in 0..3 {
            line.wake();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(slow.passes(), 2, "the wakes of one pass are one more");
    }

    /// The other half of the wait: a request accepted while a seat stood
    /// free. One pass per request, not one per read.
    #[tokio::test(start_paused = true)]
    async fn an_accepted_request_runs_one_pass() {
        let (fake, line) = served(FakeLine::default());
        for (n, id) in ["first", "second"].into_iter().enumerate() {
            *fake.newest.lock().unwrap() = Some(id.into());
            tokio::time::sleep(ACCEPT_POLL + A_MOMENT).await;
            assert_eq!(fake.passes(), n + 1, "{id}");
            tokio::time::sleep(ACCEPT_POLL * 5).await;
            assert_eq!(
                fake.passes(),
                n + 1,
                "{id} waits for a seat, not for a read"
            );
        }
        // Wakes more frequent than the poll do not starve the read.
        *fake.newest.lock().unwrap() = Some("third".into());
        for _ in 0..20 {
            line.wake();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(fake.passes(), 2 + 20 + 1);
    }

    /// A board's train has no claim until the board files it, so a seat
    /// that frees under a board is the board's own pass's to give.
    #[tokio::test(start_paused = true)]
    async fn a_wake_yields_to_a_board() {
        let (fake, line) = served(FakeLine::default());
        fake.boarding.store(true, Ordering::SeqCst);
        *fake.newest.lock().unwrap() = Some("queued".into());
        line.wake();
        tokio::time::sleep(ACCEPT_POLL * 2).await;
        assert_eq!(fake.passes(), 0);
        fake.boarding.store(false, Ordering::SeqCst);
        line.wake();
        tokio::time::sleep(A_MOMENT).await;
        assert_eq!(fake.passes(), 1);
    }

    /// A shutdown waits for the pass in flight and starts no other.
    #[tokio::test(start_paused = true)]
    async fn a_shutdown_cuts_no_pass() {
        let (fake, line) = served(FakeLine {
            takes: Duration::from_secs(10),
            ..FakeLine::default()
        });
        line.wake();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            line.settle(Duration::from_secs(2)).await.is_none(),
            "it says it could not wait the pass out"
        );
        line.wake();
        let held = line.settle(Duration::from_secs(30)).await;
        assert!(held.is_some());
        assert_eq!(fake.passes(), 1, "the pass in flight finished");
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(fake.passes(), 1, "and no other started");
    }

    /// The wiring no test runs: the watch wakes the line after it records
    /// a gate's end, the loop serves it, a verb's pass is this one, and a
    /// signal waits for it.
    #[test]
    fn the_watch_the_verbs_and_the_shutdown_all_use_the_one_line() {
        let src = |file: &str| {
            fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(file))
                .unwrap()
        };
        let watch = src("train/gate_watch.rs");
        let recorded = watch.find("conductor.record_gate_end(&end.job)").unwrap();
        let woken = watch
            .find("conductor.wake_when_the_seat_frees(&line, &end.job)")
            .expect("the watch wakes the line");
        assert!(recorded < woken, "the verdict first, then the seat");
        assert!(watch.contains("tokio::spawn(serve_gate_line("));
        let entry = src("train/entry.rs");
        let arm = &entry[entry.find("Work::GateQueue => {").unwrap()..];
        assert!(arm[..600].contains("conductor.supervise_line(now).await?"));
        assert!(!entry.contains("supervise_queue("), "no pass off the lock");
        let cadence = src("cadence.rs");
        for signal in ["SIGTERM", "SIGINT"] {
            let call = format!("shut_down(&mut runs, \"{signal}\", drain), line.settle(drain)");
            assert!(cadence.contains(&call), "{signal}");
        }
    }
}
