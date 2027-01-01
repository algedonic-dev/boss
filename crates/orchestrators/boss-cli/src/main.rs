use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

mod attach;
mod automations;
mod block;
mod brief;
mod browser_observation;
mod built_from;
mod bundle;
mod bundle_lineage;
mod cadence;
mod car;
mod car_fold;
mod car_retire;
mod car_unland;
mod census;
mod channels;
mod check;
mod check_ask;
mod check_host;
mod classify;
mod cli_inputs;
mod company_outcomes;
mod convert_cohort;
mod core_changes;
mod correct;
mod credential;
mod defect_class;
mod delivery_plan;
mod delivery_policy;
mod delivery_timing;
mod design;
mod dispatch;
mod dispatch_brief;
mod dispatch_evidence;
mod dispatch_hook;
mod dispatch_launch;
#[cfg(test)]
mod dispatch_report_orders;
mod dispatch_report_race;
mod dispatch_reviewed;
mod dispatch_session;
mod dispatch_started;
mod dispatch_tie;
mod dispatch_wait;
mod dispatch_worker;
mod disprove;
mod dock_preview;
mod doctor;
mod documents;
mod door;
mod door_env;
mod envelope;
mod estate;
mod events;
mod evidence_store;
mod executor_share;
mod experiment;
mod factory;
mod file_early;
use boss_dispatcher_handlers::file_lock;
mod flag;
mod freshness;
mod gate;
mod gate_hold;
mod gate_retire;
mod gate_tally;
mod gemini_execution;
mod git_auth;
mod handoff;
mod harness;
mod host_readiness;
mod identity;
mod inspect;
mod item_source;
mod job;
mod job_aged_triage;
mod job_externalise;
mod kept_probe;
mod launch;
mod launch_cluster;
mod launch_metadata;
mod ledger;
mod machine_http;
mod memory_index;
mod merged;
mod mutating_verb;
mod near_duplicate;
mod ops;
mod ops_request;
mod orient;
mod owed_review;
mod own_temp;
mod owner;
mod park;
mod parse_stack;
mod policy;
mod pool;
mod pool_run;
mod pool_runners;
#[cfg(test)]
mod printed_commands;
mod prior_work;
mod probe_door_check;
mod probe_reader;
mod proof_observation;
mod prose;
mod prove;
mod prove_sweep;
mod publish;
mod publish_requests;
mod qualification;
mod queue;
mod reach;
mod receipt;
mod recovery;
mod repair;
mod reporting_to;
mod rerail;
mod reservation;
mod review_verdict;
mod roster;
mod rule;
mod run_lines;
mod running;
mod scratch_target;
mod script;
mod session_start;
mod session_window;
mod shared_checkout;
mod sor_client;
mod source_backfill;
mod stage_timing;
mod start_inputs;
mod station_publish;
mod station_pull;
mod station_route;
mod steps;
mod strike_release;
mod tenant;
mod tenant_export;
mod tenant_publish;
mod tenant_site;
mod tenant_stamp;
mod top_board;
mod train;
mod train_gate;
mod train_gate_reuse;
mod transcript_profile;
mod transcript_usage;
mod trust_boundary;
mod twin;
mod unpushed;
mod upgrade;
mod urgent_first;
mod workflow;
mod workflow_claim_worklist;
mod workflow_request;
#[path = "../workflow_roster.rs"]
mod workflow_roster;
mod worktree_release;

#[derive(Parser)]
#[command(
    name = "boss",
    about = "Boss operator + developer CLI",
    version = built_from::version(),
    // Backups have no verb: the cluster's boss-pg-backup CronJob
    // (infra/cluster/manifests/boss-backup.yaml) is the backup, nightly,
    // with its own packet. `boss backup` ran the bare-metal host
    // backup script, retired with that path on 2026-09-18 (e109bd71).
    after_help = "Backups: the cluster's boss-pg-backup CronJob is the backup (infra/cluster/manifests/boss-backup.yaml); there is no `boss backup` verb."
)]
struct Tree {
    #[command(subcommand)]
    command: Commands,
}

/// A `boss` command line. `parse_stack` reads it, on a stack of its own.
struct Cli {
    command: Commands,
}

/// What `boss design` does to a design already filed (backlog 94df1e06).
#[derive(Subcommand)]
enum DesignAction {
    /// Revise a filed design's text while its review is open: the job's
    /// copy and the review step's copy in one verb, the revision recorded
    /// on the packet (`revisions`: the previous text's sha256, the new
    /// one's, who and why) and the review marked `revised` so the
    /// reviewer sees the doc changed. Refused once the review is decided.
    /// A review asked of a person (`boss step ask-human`) takes its
    /// revision from that person only — the step door's rule — and an
    /// agent's attempt there is refused with neither copy written.
    Revise {
        /// The design-doc (full id, or 8+ characters of an open one).
        design: String,
        /// The whole revised doc body, read from this file.
        #[arg(long)]
        markdown_file: std::path::PathBuf,
        /// Why it was revised (required; this or --why-file).
        #[arg(long, required_unless_present = "why_file")]
        why: Option<String>,
        /// The reason, read from a file (no shell between it and the record).
        #[arg(long, conflicts_with = "why")]
        why_file: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
enum StationAction {
    /// Pull a claim as yourself through the machine door, then open its run.
    Pull {
        /// One declared tree station, including the company root.
        #[arg(long)]
        station: Option<String>,
        /// Use the supplied model for the run. It must match your registered default.
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        budget: Option<f64>,
        #[arg(long)]
        effort: Option<String>,
    },
    /// Show your pending native station pull on this jobs instance — the
    /// local journal entry a pull at another station is refused over, and
    /// what the receipt door and the planned run hold for it — read by
    /// GET only. Claims, files, releases and writes nothing, and ends no
    /// entry (backlog b1b5c0aa, design 73e6ed27). Exits 1 when the
    /// server's evidence is unavailable or contradictory.
    Pending {
        /// Retire that entry instead, if the server shows its attempt
        /// settled: read by GET under the journal's lock, its bytes kept
        /// beside the journal. It claims, files and releases nothing, and
        /// pulls nothing afterwards: a pull is a separate command. Exits 1,
        /// keeping the entry, on anything less.
        #[arg(long)]
        reconcile: bool,
    },
    /// Put a station's feed limit or queue order live, without a car: the
    /// live row with only the named values changed, dry-run, drafted,
    /// published and read back. Every other field still changes by a car.
    #[command(group(clap::ArgGroup::new("value").required(true).multiple(true)
        .args(["feed_limit", "no_feed_limit", "discipline"])))]
    Publish {
        /// The station's name, e.g. `gates`.
        name: String,
        /// The most work this station's feed may hold at once.
        #[arg(long, value_parser = clap::value_parser!(i32).range(1..))]
        feed_limit: Option<i32>,
        /// Remove the feed limit: no feeding station is held back for it,
        /// and none of them can be published live until it has one again.
        #[arg(long, conflicts_with = "feed_limit")]
        no_feed_limit: bool,
        /// The queue order, first key first, e.g. `priority,age`.
        #[arg(long, value_delimiter = ',', value_parser = ["priority", "age", "due", "recency"])]
        discipline: Option<Vec<String>>,
        /// The live version you judged this against; refused if it moved.
        #[arg(long, value_name = "VERSION", value_parser = rule::positive_version)]
        over: i32,
        /// Check and report without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Make a parent station's routes live from its reviewed file, e.g.
    /// `infra/platform/station-routes/engineering.toml`: judged against the
    /// live stations and protocols, saved, published and read back. Refused
    /// when a route leads into a protected station: that is David's release.
    Route {
        file: std::path::PathBuf,
        /// Check and report without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Put a published version's feed limit and queue order live again, as
    /// a new version. Refused when that version differs in any other field.
    Revert {
        name: String,
        /// The published version whose values to restore.
        #[arg(long, value_name = "VERSION", value_parser = rule::positive_version)]
        to: i32,
        /// The live version you judged this against; refused if it moved.
        #[arg(long, value_name = "VERSION", value_parser = rule::positive_version)]
        over: i32,
        /// Check and report without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
}

/// `large_enum_variant` is allowed deliberately. This enum is the
/// PARSE of one command line: exactly one value of it exists per
/// process, built by clap at startup and matched once. `Gate` is the
/// widest variant because gating carries the full park intent a car
/// needs, and clippy's remedy — boxing its fields — would add an
/// indirection to every field for a one-off allocation no one measures.
/// The lint is about data structures held in quantity; a subcommand
/// parse is not one.
#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Commands {
    /// Work at declared stations of the company tree.
    Station {
        #[command(subcommand)]
        action: StationAction,
    },
    /// Installer compatibility check for the published dev controller.
    #[command(hide = true)]
    DevControlContract,
    /// Send what a run says to the jobs API as its transcript grows, for
    /// the job page to show. `boss dispatch <run> --started` runs it beside
    /// the run; it ends with the run's build.
    #[command(hide = true)]
    RunLines {
        /// The run's full id.
        run: String,
    },
    #[command(flatten)]
    Roster(roster::Cmd),
    #[command(flatten)]
    Browser(browser_observation::Cmd),
    #[command(flatten)]
    Launch(launch::Cmd),
    /// Post-install health check — verifies Postgres, NATS, gateway,
    /// tenant manifest, SPA bundle, and registered systemd services.
    Doctor,
    /// Emit an event to the local bus
    Emit {
        /// Event kind (e.g., "test.hello")
        kind: String,
        /// JSON payload
        #[arg(default_value = "{}")]
        payload: String,
    },
    /// Upgrade boss to the latest release
    Upgrade,
    /// CTO toolbox — list and inspect registered scripts
    Script {
        #[command(subcommand)]
        action: ScriptAction,
    },
    /// Run the Boss simulator (thin wrapper around `boss-sim`)
    Sim {
        #[command(subcommand)]
        action: SimAction,
    },
    /// Read-only diagnostic queries against the gateway's HTTP
    /// APIs. Replaces the `sudo -u postgres psql` muscle memory
    /// for diagnostic reads — raw SQL hides API gaps and the same
    /// muscle memory leads to raw SQL writes that bypass the
    /// audit_log + policy gate.
    Inspect {
        #[command(subcommand)]
        action: InspectAction,
    },
    /// PR-train conductor — drive the pr-train Workflow: reconcile
    /// open trains against reality, board this window's train. The
    /// systemd timers enter through `boss train run` (via
    /// infra/train/conductor.sh).
    Train {
        #[command(subcommand)]
        action: TrainAction,
    },
    /// File an ops-request to a host — the terminal's handle on the door
    /// that replaced ssh (729329c6). The call is validated against
    /// infra/ops/verbs/ HERE, with the rules the host's runner
    /// applies: an unknown verb, a host the verb does not serve, a
    /// missing or out-of-pattern arg is refused before a packet exists.
    /// `--wait` polls the packet to the host's answer and prints its
    /// output and exit code, the way `boss gate --wait` does for a gate.
    /// Five of these were filed by hand on 2026-09-12 (3d6daea9).
    Ops {
        /// Estate node id the request is for (forge, boss-gcp).
        host: String,
        /// A verb name — a file `infra/ops/verbs/<verb>.json`.
        verb: String,
        /// Positional args, one per param the verb declares.
        args: Vec<String>,
        /// Poll the packet until the host answers; print output and exit code.
        #[arg(long)]
        wait: bool,
        /// Validate and show what would be filed, without filing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Check the authored ops verb files in a source checkout.
    OpsCheckAuthored {
        /// Directory containing the candidate verb JSON files.
        verbs_dir: std::path::PathBuf,
    },
    /// Can THIS host open a TCP connection to `<ipv4>:<port>`? The
    /// `reach` ops verb's one definition (backlog 9f00a805 car 3).
    ///
    /// One connect under a 4 s deadline, nothing sent, nothing read,
    /// nothing mutated; one line out, exit 0 only when open. It was
    /// `infra/forge/reach.sh` — bash and `/dev/tcp` — until the forge
    /// had a `boss` binary to run instead (car 1 of the same item).
    Reach {
        /// A dotted IPv4 quad. Never a hostname: this host does not
        /// resolve a name on a packet's behalf.
        ip: String,
        /// 1..=65535.
        port: String,
    },
    /// As root: does the reader door's socket hand-over hold ON THIS
    /// HOST? The `probe-door-check` ops verb's one definition (backlog
    /// e65dde24).
    ///
    /// Makes a scratch directory, plants the link an attacker would,
    /// hands a socket to the probe account the way `boss prove
    /// --unattended` does, and reports BY EFFECT: what the link points
    /// at is still root's; the account connects and cannot plant,
    /// replace, remove or rename; another account cannot connect. Reads
    /// no credential and no token, changes nothing outside its scratch
    /// directory, and removes that. Exit 0 every effect held; 1 one did
    /// not, named; 2 it could not be checked here (not root, or a root
    /// that cannot chown) — which is never a pass.
    ProbeDoorCheck,
    /// Launch a gate for a branch — files or reuses the gate-run
    /// packet, renders the runner Job, and creates it.
    ///
    /// Replaces the seven-step by-hand sequence recorded in 51ca3405.
    /// Gates run in PARALLEL: every workspace is the pod's own
    /// `runs/<pod>` directory of its node's gate claim, seeded from the
    /// claim's warm `seed/`, so verdicts are independent by construction.
    /// At the concurrency bound (the gates station's bays, the sum of its
    /// gate_hosts) the gate QUEUES with or without --wait: the gate-run is
    /// filed as a durable submission, the accepted line says QUEUED and
    /// names the running gates and the gate_hosts the bound comes from,
    /// and the resident supervisor launches it when a bay frees, oldest
    /// first, so one call replaces a hand-rolled retry loop. --wait then
    /// follows it to its verdict.
    Gate {
        /// Branch to gate. Absent with --withdraw, --retire or --abort-hung, which
        /// name a gate-run instead.
        // Only a withdrawal or test abort takes a reason, so a branch
        // refuses one outright: clap's `requires` on the reason did not
        // fire beside `required_unless_present` (measured under 4.6).
        // The successor of a retirement, and a green's reason for one,
        // are refused the same way.
        #[arg(
            required_unless_present_any = ["withdraw", "retire", "abort_hung"],
            conflicts_with_all = ["reason", "reason_file", "superseded_by", "green_anyway"]
        )]
        branch: Option<String>,
        /// Require the branch to carry this full commit SHA on the forge.
        /// Refuses a moved or unreadable head and requires a current base.
        #[arg(
            long,
            value_name = "SHA",
            conflicts_with_all = [
                "withdraw", "retire", "rebase", "force_regate", "stale_base_anyway", "despite_hold",
            ]
        )]
        expected_head: Option<String>,
        /// Retire a CLOSED gate-run no car ever claimed, because another
        /// branch carrying the same work has landed — named by
        /// --superseded-by and verified on the forge's main. Records
        /// `superseded_by`, `retire_evidence` and `retired_by` on the
        /// gate-run, and the garage stops drawing its branch. Measured
        /// 2026-10-17: 14 of 17 reds in the garage were superseded and
        /// no door could take them out (backlog c9c48222).
        ///
        /// A retirement launches nothing and files no car, so every
        /// --park-* flag and --namespace is REFUSED beside it rather than
        /// dropped in silence: an operator who typed one meant something
        /// this verb would not do (F4 of review 10cfcb8b, backlog
        /// 1fb357f4). A GREEN is refused unless --green-anyway says why.
        #[arg(
            long,
            value_name = "GATE-RUN",
            requires = "superseded_by",
            conflicts_with_all = [
                "branch", "withdraw", "reason", "reason_file", "wait", "submit", "ask", "mode",
                "manifest", "rebase", "hold", "measurement_only", "force_regate", "stale_base_anyway", "park_file",
                "namespace", "park_summary", "park_excludes", "park_test", "park_verified",
                "park_backlog_item", "park_partial_item", "park_item_waits", "park_no_item", "park_design",
                "park_after", "park_also_answers", "park_bundle_leaves", "park_probe",
                "park_probe_file",
                "park_expect", "park_expect_file", "park_proof_event", "park_waits_on",
                "park_waits_on_seen", "park_waits_on_owner", "park_waits_on_max_wait_hours",
            ]
        )]
        retire: Option<String>,
        /// The successor that landed (with --retire): its branch, 8+
        /// characters of its car's id (enough to pick one car), or the
        /// 7-40 hex sha of the commit that carries the red's work —
        /// never a revision expression: `main`, `HEAD~N` and
        /// `<branch>~N` name a commit on main whatever the red carried.
        #[arg(long, requires = "retire", value_name = "LANDED")]
        superseded_by: Option<String>,
        /// Retire a GREEN (with --retire), saying why. A green no car
        /// carries is stranded, not superseded, so it is refused without
        /// this; the reason is recorded on the gate-run as
        /// `green_anyway`.
        #[arg(long, requires = "retire", value_name = "WHY")]
        green_anyway: Option<String>,
        /// Withdraw a gate-run whose purpose is gone, before any runner
        /// pod exists: close it on the protocol's `withdrawn` terminal
        /// with the reason, deleting a queued Job whose pod never
        /// appeared. Refused once a pod exists — that run may be judging,
        /// and its verdict is the record. Needs --reason unless a car
        /// already carries a CURRENT green for the head it was filed for,
        /// which is then the reason, named. Measured 2026-09-28 on
        /// gate-run 8c2f644a: with no such door a redundant queued gate
        /// could only be closed `lost` (backlog 8d7d0a2b).
        #[arg(
            long,
            value_name = "GATE-RUN",
            group = "gate_reason_action",
            conflicts_with_all = [
                "branch", "wait", "submit", "ask", "mode", "manifest", "rebase", "hold",
                "force_regate", "stale_base_anyway", "park_file", "measurement_only",
            ]
        )]
        withdraw: Option<String>,
        /// Abort a measured hung wide-runner test on an exact running gate pod.
        /// Read the terminal the gate actually produces. Requires --pod and
        /// --binary plus a reason.
        ///
        /// It serves the `test` check only: a hung tree-wide pin, doctest or
        /// web test is refused and still ends at the Job's own limit. A test
        /// waiting on a query Postgres is still computing looks hung to it,
        /// because Postgres runs in another container: look there first.
        #[arg(
            long,
            value_name = "GATE-RUN",
            group = "gate_reason_action",
            requires_all = ["pod", "binary"],
            conflicts_with_all = [
                "branch", "withdraw", "retire", "expected_head", "wait", "submit", "ask", "mode", "manifest",
                "namespace", "rebase", "hold", "measurement_only", "force_regate", "stale_base_anyway",
                "despite_hold", "trial", "arm", "park_file", "park_summary", "park_excludes",
                "park_test", "park_verified", "park_backlog_item", "park_partial_item", "park_item_waits",
                "park_no_item", "park_design", "park_after", "park_also_answers", "park_bundle_leaves",
                "park_probe", "park_probe_file", "park_expect", "park_expect_file",
                "park_proof_event", "park_waits_on", "park_waits_on_seen", "park_waits_on_owner",
                "park_waits_on_max_wait_hours",
            ]
        )]
        abort_hung: Option<String>,
        /// Exact Kubernetes pod UID for --abort-hung.
        #[arg(long, requires = "abort_hung", value_name = "UID")]
        pod: Option<String>,
        /// Exact Cargo test executable basename shown by the wide runner.
        #[arg(long, requires = "abort_hung", value_name = "BINARY")]
        binary: Option<String>,
        /// Why the gate-run is withdrawn or the test abort is requested. Single-quote
        /// it, or use --reason-file: backticks in double quotes are run
        /// by the shell and leave a hole (2376b89e).
        #[arg(long, requires = "gate_reason_action", value_name = "WHY")]
        reason: Option<String>,
        /// The reason, read from a file — no word expansion at all.
        #[arg(long, requires = "gate_reason_action", conflicts_with = "reason")]
        reason_file: Option<std::path::PathBuf>,
        /// Gate mode: "auto" (or "--auto"), or "-p `<crate>`". Empty = full.
        ///
        /// Checked before the cluster is touched — an unknown mode is a
        /// refusal here, not a red gate forty minutes from now.
        #[arg(long)]
        mode: Option<String>,
        /// Runner manifest. Defaults to infra/gate-runner/gate-runner.yaml.
        #[arg(long)]
        manifest: Option<std::path::PathBuf>,
        /// Kubernetes namespace holding the gate Jobs.
        #[arg(long, default_value = "boss-dev")]
        namespace: String,
        /// Poll the gate-run packet until it reports a verdict.
        #[arg(long)]
        wait: bool,
        /// Record the submission as explicitly selected. Every gate is a
        /// durable submission the resident supervisor launches since the
        /// legacy queued waiter was retired (7d9fdff2), so this changes
        /// only the recorded selection; --wait observes only.
        #[arg(long)]
        submit: bool,
        /// Ask for the gate through the jobs API alone, holding no cluster
        /// key (design a58f8eab, backlog 7bfa8db1). The conductor renders
        /// the Job from its own copy of the runner manifest on main and
        /// submits it; this verb waits for that submission, then hands the
        /// run to the gate. A request the conductor has not taken in 20
        /// minutes stands: the verb exits 75, and the same branch with
        /// --ask and no other flag goes on waiting.
        #[arg(long, conflicts_with_all = ["submit", "manifest", "dry_run", "trial", "arm"])]
        ask: bool,
        /// Show what would happen without filing or creating anything.
        #[arg(long)]
        dry_run: bool,
        /// Auto-park on green: what the change does (first sentence =
        /// title). Stamped onto the gate-run so the dispatcher files the
        /// car when the gate goes green — no hand-park. Requires the
        /// other three --park-* below (a car needs a full receipt) and
        /// ONE of --park-backlog-item / --park-partial-item /
        /// --park-no-item / --park-design (a car says which item it
        /// fixes).
        #[arg(long)]
        park_summary: Option<String>,
        /// Auto-park: what the change deliberately leaves out.
        #[arg(long)]
        park_excludes: Option<String>,
        /// Auto-park: what was run, and what it proves.
        #[arg(long)]
        park_test: Option<String>,
        /// Auto-park: what was observed working beyond the gate.
        #[arg(long)]
        park_verified: Option<String>,
        /// Auto-park: the backlog item this change answers. This car IS
        /// that item's build, so the arrival rule routes its triage and
        /// COMPLETES its build when the car lands — which closes it.
        ///
        /// One of this, --park-partial-item, --park-no-item or
        /// --park-design is REQUIRED with any --park-* flag. Measured
        /// 2026-09-10 (e1325456): 13 of 19 open cars named no item, so
        /// their items stayed open after the fix was live and an
        /// operator closed them by hand with a worse record than the
        /// car's own arrival.
        #[arg(long)]
        park_backlog_item: Option<String>,
        /// Auto-park: the item this change is ONE PIECE of — recorded as
        /// provenance, NOT as the closing edge.
        ///
        /// For an item that is several separable pieces. `backlog_item`
        /// is one-to-one and the arrival rule closes what it names, so
        /// linking a multi-piece item to a car that is one piece closes
        /// it with work outstanding (cf0f5e2d was three pieces; held car
        /// f73828a9 was piece (1), piece (3) awaiting David's yes). This
        /// flag records which item the car belongs to and leaves the
        /// item open for its remaining pieces.
        #[arg(long)]
        park_partial_item: Option<String>,
        /// Auto-park, with --park-partial-item: NOTHING MORE CAN BE BUILT
        /// on that item until this car lands. A pull then passes the item
        /// over, and offers it again when the car lands, is sent back or
        /// is abandoned. Leave it out while another piece can be started
        /// now. Without this answer the item stands ready beside its own
        /// car and is offered as new work: 90 of 188 builder runs in one
        /// day built nothing (backlog 88ae3d3c).
        #[arg(long, requires = "park_partial_item")]
        park_item_waits: bool,
        /// Auto-park: this car answers NO item, and why.
        ///
        /// The escape for the item-less cars that legitimately exist — a
        /// fix David asks for in conversation, a defect found while
        /// building something else. The reason is the point: it records
        /// which kind, so a later reader can tell a deliberate one from
        /// a forgotten one.
        #[arg(long, value_name = "REASON")]
        park_no_item: Option<String>,
        /// Auto-park: the DESIGN whose plan this car builds. The item is
        /// read off the design's `answers` edge and stamped as the
        /// closing `backlog_item`, so the item closes when the car
        /// lands — exactly as --park-backlog-item does, without the
        /// builder having to go and find the item.
        ///
        /// A design's builder has the design in hand, not the item whose
        /// triage routed to it. Measured 2026-09-19 (de6f28d6): cars
        /// 2ef08389 and 6ca4cb63 were parked --park-no-item naming their
        /// designs, and the items those designs answered sat at `build
        /// (ready)` after the change landed in #472 and #474 until an
        /// operator completed them by hand.
        ///
        /// For a plan of SEVERAL cars, only the last one closes the
        /// item: name the item with --park-partial-item on the others.
        #[arg(long, value_name = "DESIGN")]
        park_design: Option<String>,
        /// Auto-park: the CAR this one must land BEHIND. The dock will not
        /// board this car until that one has landed, and says so by name
        /// on every board attempt until it does.
        ///
        /// Recorded as the car's `boards_after` job edge — ref-checked at
        /// the write, so a mistyped id is refused here rather than
        /// becoming a hold nobody can clear. Use it for an ordering
        /// constraint the change itself creates: a car that must not share
        /// a consist with another, a two-part sequence whose halves must
        /// land in order. Measured 2026-09-10: four cars stated exactly
        /// this by a human holding the dock and re-reading it
        /// (d3320278) — `fix/the-reclaim-follows-the-build` was gated
        /// `--hold` and parked by hand purely so it would board solo.
        ///
        /// NOT the same tool as `--hold`, which still exists: a hold says
        /// "not yet" and needs a person to release it; an edge says "after
        /// THAT" and releases itself. A gate-blind change that must board
        /// SOLO is still the solo rule's business, not this flag's.
        #[arg(long, value_name = "CAR")]
        park_after: Option<String>,
        /// Auto-park: every OTHER item this change answers — repeatable,
        /// one id each. Rides BESIDE --park-backlog-item (or
        /// --park-partial-item / --park-design), never as the item
        /// answer, and is refused beside --park-no-item, which names no
        /// item for these to ride beside. Each listed item CLOSES when
        /// the car lands, as the car's own item does. A car carries at
        /// most boss_jobs::car::BUNDLE_MAX_ITEMS items (6), its own
        /// included, and a marked item shares a car only with items
        /// marked in the same trust area (backlog c6e4d75e).
        ///
        /// Measured 2026-09-23 (a994f533): 5994de6d and cab50f4c were
        /// dispatched to builders after their fixes had landed on cars
        /// naming a different item, because a car could name only one.
        #[arg(long, value_name = "ITEM")]
        park_also_answers: Vec<String>,
        /// Auto-park: a member of the bundle this car's item heads that
        /// the car deliberately LEAVES OPEN, and why, as
        /// '<full member id>|<reason>' — repeatable, one member each
        /// (design 8d6eff86 D1, backlog 3347506e). A car closing a bundle
        /// parent accounts for every member exactly once: on
        /// --park-also-answers (closed with it) or here (left open, with
        /// the reason recorded on the car as `bundle_leaves`). A leave
        /// closes nothing, and one naming no member of a parent this car
        /// closes is refused.
        #[arg(long, value_name = "MEMBER|REASON")]
        park_bundle_leaves: Vec<String>,
        /// Auto-park: the probe that proves this change in production,
        /// written now by the builder who knows what it does. Recorded
        /// on the car as `proof_probe` and RUN — by `boss prove <car>
        /// --from-car`, or by the arrival rule once the car lands — in
        /// exactly the shape `boss prove` records. Needs --park-expect.
        /// A park gives this or --park-proof-event: one with neither is
        /// refused, since nothing could ever prove the car (031a3ca9).
        ///
        /// WHERE IT RUNS: on the FORGE HOST, as the low-privilege account
        /// boss-probe, in a read-only view of the converged checkout,
        /// with the forge's tools — NOT on
        /// the machine you are typing on. The forge is outside the
        /// cluster and holds no kubeconfig, so a `kubectl` probe is
        /// correct from the dev pod and unrunnable there (f9304366).
        /// Write it against something the forge can reach: the system
        /// of record over HTTP, its own journal, the checkout. A probe
        /// naming a tool in infra/forge/host-absent-tools.txt is
        /// refused here rather than at arrival.
        #[arg(long)]
        park_probe: Option<String>,
        /// The probe, read from a FILE instead of argv — where no word
        /// expansion happens at all. A probe is the one `--park-*`
        /// value that is itself shell, so it is the one most damaged by
        /// passing through a shell: backticks are substituted away, and
        /// escaped quotes arrive literal, which makes a pattern's words
        /// into filenames and exits the probe 75 saying "not yet" in
        /// its own voice. Two cars sat unprovable for days that way
        /// (302bc2f2) while both claims were already true on main.
        #[arg(long, conflicts_with = "park_probe")]
        park_probe_file: Option<std::path::PathBuf>,
        /// Auto-park: the string the probe must print for the claim to
        /// hold (`proof_expect` on the car). Required with --park-probe.
        /// Judged on the forge host, where the probe runs. Make it a
        /// unique token, not a count: a number is compared as a whole
        /// token, but `test $(...) -eq 1 && echo claim:ok` asserts what
        /// you mean and cannot pass on the wrong number.
        #[arg(long)]
        park_expect: Option<String>,
        /// The expectation, read from a file — the twin of
        /// `--park-probe-file`, for the same reason.
        #[arg(long, conflicts_with = "park_expect")]
        park_expect_file: Option<std::path::PathBuf>,
        /// Auto-park: for a change only an EVENT can prove (a stalled
        /// train, a red gate, an operator's cancel) — say which event
        /// and how to prove it when it fires. Recorded as `proof_event`;
        /// an agent that did not build the car judges it in a worker
        /// (`boss dispatch <car> --qualify`), which reads neither the
        /// cluster nor the system of record: a claim about those is a
        /// probe. The yard counts the car as waiting until then.
        /// Never with --park-probe.
        #[arg(long)]
        park_proof_event: Option<String>,
        /// Auto-park: the event (or the actor's act) this car's probe
        /// WAITS ON, as prose — recorded on the car as `waits_on.on`, so
        /// a long not-yet reads as a declared wait rather than a probe
        /// nobody reads. Needs --park-waits-on-seen and --park-probe: a
        /// wait nothing observes silences the starved label for good
        /// (backlog e9b164a1). Merged into any wait the car already
        /// declares, never over it.
        #[arg(long, value_name = "EVENT")]
        park_waits_on: Option<String>,
        /// The wait's observer: shell text that exits 0 once the event is
        /// in the record, run on the forge under the probe's rules
        /// (`waits_on.seen`). A shell text is safest in --park-file's
        /// `[waits_on]` table, where no word expansion happens.
        #[arg(long, value_name = "SHELL")]
        park_waits_on_seen: Option<String>,
        /// Whose move the wait is (`waits_on.owner`): `world`, or the id
        /// of the actor whose act it is. Without it the shed reads the
        /// wait as ours.
        #[arg(long, value_name = "WORLD|ACTOR")]
        park_waits_on_owner: Option<String>,
        /// Hours from the car's opening the owner's move may take before
        /// the wait is ours again (`waits_on.max_wait_hours`). Optional.
        #[arg(long, value_name = "HOURS")]
        park_waits_on_max_wait_hours: Option<u32>,
        /// Auto-park: every prose text of the park in ONE TOML file, read
        /// with no shell in the path — `summary`, `excludes`, `test`,
        /// `verified`, `probe`, `expect`, `proof_event`, each the
        /// `--park-*` flag of that name. Write it beside the gate script;
        /// single-quoted TOML strings ('...' and '''...''' for a
        /// multi-line probe) keep backticks, quotes and backslashes
        /// exactly. A `[waits_on]` table (`on`, `seen`, `owner`,
        /// `max_wait_hours`) carries the --park-waits-on* flags the same
        /// way. Exclusive with every flag it carries. The item flags
        /// (--park-backlog-item and its siblings) stay flags: they are
        /// ids, not prose (backlog 6f1e9b99).
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with_all = [
                "park_summary", "park_excludes", "park_test", "park_verified",
                "park_probe", "park_probe_file", "park_expect", "park_expect_file",
                "park_proof_event", "park_waits_on", "park_waits_on_seen",
                "park_waits_on_owner", "park_waits_on_max_wait_hours",
            ]
        )]
        park_file: Option<std::path::PathBuf>,
        /// Gate a branch whose content ALREADY landed on main, stating
        /// why (e.g. to close a dead gate-run packet). Refused by
        /// default: a landed branch's next step is deletion, and a
        /// re-gate that inherits stale park intent files a twin car
        /// that boards an empty diff (610537b2). Never combines with
        /// --park-*, nor with --mode auto on a head already ON main,
        /// which has no diff for --auto to scope (7c833bd5).
        #[arg(long, value_name = "REASON")]
        force_regate: Option<String>,
        /// Gate a branch whose base is BEHIND origin/main, stating why
        /// (e.g. reproducing something that only happens on the old
        /// tree). Refused by default: a gate judges the branch's tree
        /// alone, so a green on a stale base vouches for a tree that
        /// will never exist — train #244 went red that way with two
        /// innocent cars aboard (2026-09-07). The reason is recorded on
        /// the gate-run as `stale_base_anyway`. The ordinary fix is
        /// `git rebase origin/main`, which the refusal prints.
        #[arg(long, value_name = "REASON")]
        stale_base_anyway: Option<String>,
        /// Replay a stale car onto origin/main before gating. When the
        /// base is BEHIND, the car's commits are cherry-picked onto
        /// origin/main in a TEMPORARY worktree and the branch is moved on
        /// the forge with a lease on its old head; the gate then judges
        /// the replayed head. A conflict is refused naming the files, with
        /// nothing pushed. Your own worktree is never touched. Measured
        /// 2026-09-12: seven cars rebased by hand, each the same three
        /// steps, because trains land every ~45 min.
        #[arg(long)]
        rebase: bool,
        /// Hold this green on purpose: stamp `hold: <reason>` on the
        /// gate-run. Alone, the green is not parked and reads HELD (in
        /// the yard, `boss orient` and the stranded-green alarm) rather
        /// than stranded — for a car that must land at a timed restart.
        /// WITH --park-*, the car is filed on green as usual and stands
        /// at the dock already held with this reason on its review step
        /// (the key `boss hold` writes), so it boards only after `boss
        /// release` — for a trust-boundary car awaiting its adversarial
        /// review, with every receipt field carried (backlog 486dde37).
        /// A park intent naming an item marked trust-boundary
        /// (`metadata.trust_boundary`, set by `boss triage
        /// --trust-boundary`) is REFUSED without this flag. And WITH
        /// --park-*, this flag is REFUSED when no item it names is
        /// marked and `mutating_verb::judge` finds nothing in the diff:
        /// such a car boards on its green and is reviewed after it
        /// lands (backlog bd331d38, option A).
        #[arg(long, value_name = "REASON")]
        hold: Option<String>,
        /// Gate even though the gates station is held (`boss gates
        /// hold`), stating why this gate cannot wait for the release.
        /// Refused by default: a hold is a declared quiet window on the
        /// gate volume, and every automaton defers under it (backlog
        /// 95401d82). The reason is recorded on the gate-run as
        /// `despite_hold`, and the resident line launches such a request
        /// through the hold.
        #[arg(long, value_name = "REASON")]
        despite_hold: Option<String>,
        /// Run this gate as one arm of the gate-width trial (backlog
        /// 4d3550a8, design f9cad6eb): the trial's protocol-experiment,
        /// by its full uuid. Needs --arm. The Job runs at the arm's test
        /// width, test threads and sidecar connection cap, and the
        /// gate-run records them as `trial_arm`. Refused unless it is a
        /// full gate admitted while the gates station has capacity free, between 06:00 and 14:00
        /// UTC, with no other arm's gate-run open and no --park-*.
        #[arg(long, value_name = "UUID", requires = "arm")]
        trial: Option<String>,
        /// The trial arm: A (4 binaries x 2 threads, cap 100), B (6 x 2,
        /// cap 150) or C (4 x 4, cap 100). Needs --trial.
        #[arg(long, value_name = "A|B|C", requires = "trial")]
        arm: Option<String>,
        /// Gate for the reading alone, saying why: the green delivers no
        /// change, so nothing counts it as one stuck between testing and
        /// shipping (backlog 68c9d3b7). Recorded on the gate-run as
        /// `measurement_only`. Refused with --park-* or --hold; under
        /// BOSS_AGENT_RUN the gate-run does not name the run.
        #[arg(long, value_name = "REASON")]
        measurement_only: Option<String>,
    },
    /// Park a gated branch as a car, carrying its receipt.
    ///
    /// Refuses unless the branch has a GREEN gate-run packet, and
    /// copies that packet's receipt verbatim into the car's gate step
    /// — the transcription step where a wrong head used to get in.
    Park {
        /// Branch to park. Must already have a green gate.
        branch: String,
        /// What the change does. Its first sentence becomes the title.
        #[arg(long, required_unless_present = "park_file")]
        summary: Option<String>,
        /// What it deliberately leaves out.
        #[arg(long, required_unless_present = "park_file")]
        excludes: Option<String>,
        /// What was run, and what it proves.
        #[arg(long, required_unless_present = "park_file")]
        test: Option<String>,
        /// What was observed working, beyond the gate being green.
        #[arg(long, required_unless_present = "park_file")]
        verified: Option<String>,
        /// Read the four prose fields and optional proof from a gate park file.
        /// Proof already recorded on the gate or car must agree with the file.
        #[arg(long, value_name = "PATH", conflicts_with_all = ["summary", "excludes", "test", "verified"])]
        park_file: Option<std::path::PathBuf>,
        /// Backlog item this change answers (a ref-checked job edge).
        #[arg(long)]
        backlog_item: Option<String>,
        /// Check the receipt and report, without filing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// A car's own lifecycle — the half that happens BEFORE the gate.
    ///
    /// Grouped like `Workflow` and `Job`: a new car verb lands inside
    /// `CarAction`, not as another variant here (84f9fbc0).
    Car {
        #[command(subcommand)]
        action: CarAction,
    },
    /// Protocol registry operations.
    ///
    /// Grouped deliberately: a new workflow verb lands inside
    /// `WorkflowAction` rather than adding another variant to this
    /// enum, which is the line every subcommand car contends on
    /// (84f9fbc0).
    Workflow {
        #[command(subcommand)]
        action: WorkflowAction,
    },
    /// Read, file, and patch packets — the curl-with-a-header this
    /// replaces was the most repeated manual act in the pipeline
    /// (~23/session, 514b39d8).
    ///
    /// Grouped like `Workflow`: a new job verb lands inside
    /// `JobAction`, not as another variant here (84f9fbc0).
    Job {
        #[command(subcommand)]
        action: JobAction,
    },
    /// An operator session's own record — its work-session packet
    /// (backlog 37e3295c). Grouped like `Job`: a new session verb lands
    /// inside `SessionAction`.
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },
    /// The cadence registry's write verbs — retire a rule by name,
    /// publish a version from its bundle file (13d1fff3). The loop
    /// that RUNS the schedule is `boss train cadence`.
    ///
    /// Grouped like `Workflow`: a new cadence verb lands inside
    /// `CadenceAction`, not as another variant here (84f9fbc0).
    Cadence {
        #[command(subcommand)]
        action: CadenceAction,
    },
    /// Ask for one privilege change, or check a packet that asks for one
    /// (design 71f1113a). Neither writes a policy.
    Policy {
        #[command(subcommand)]
        action: PolicyAction,
    },
    /// The resource-pool registry's write verb — publish one pool row
    /// through the live pools door, without a code car (backlog
    /// f399458f).
    ///
    /// Grouped like `Workflow`: a new pool verb lands inside
    /// `PoolAction`, not as another variant here (84f9fbc0).
    Pool {
        #[command(subcommand)]
        action: PoolAction,
    },
    /// Read and author operating rules.
    Rule {
        #[command(subcommand)]
        action: RuleAction,
    },
    /// A session's first verb: trains in transit, gates running,
    /// stranded greens, the dock, and the task queue — the approach in
    /// one read, with the startup checklist at the end (CLAUDE.md
    /// §Engineering Session Startup; automation of acedf981's L1).
    Orient {
        /// List every entry of a bounded section instead of the first
        /// twelve and "…and N more". The default is a bound, not a
        /// filter — the counts are always whole — but 34 of 46 orphans
        /// were unreadable from any surface until this flag (ce673e64).
        #[arg(long)]
        all: bool,
    },
    /// The handover a builder is dispatched with: the packet verbatim
    /// from the system of record, and the invariants derived from the
    /// files that decide them.
    ///
    /// Ten briefs in one session restated the same invariants from
    /// memory and the uid one was wrong in all ten (cc9ddc5d). A brief
    /// references this instead of retyping it; nothing printed here is
    /// a sentence somebody typed about the gate.
    ///
    /// The commit trailer a builder's rules ask for is the dispatching
    /// session's OWN attribution lines, supplied in
    /// `BOSS_COMMIT_TRAILER` (one trailer per line); unset, the rules
    /// say so rather than name a model the CLI cannot know (89d1572c).
    Brief {
        /// The packet: its full uuid, 8+ characters of its id, or its
        /// branch. Omit it to print the invariants alone.
        packet: Option<String>,
        /// Render for this profile instead of the one the step
        /// declares — the lane's invariants and that profile's rules.
        /// A brief is rendered FOR A PROFILE (c8faa7f3): with no
        /// packet, or a step declaring none, it is `builder`.
        #[arg(long)]
        profile: Option<String>,
        /// Brief this step (its slug) rather than the packet's first
        /// open one — the selector `boss dispatch --step` already
        /// passes (05b9a54d). A slug the packet does not carry is
        /// refused. Without it, a packet at several open steps is
        /// briefed on the first, and the brief names the others.
        #[arg(long)]
        step: Option<String>,
    },
    /// Hand a protocol step to an agent, as a packet (design c87fb59b
    /// car 2): claims the step as you, opens an `agent-run` with the
    /// step's own agent block (model, budget, effort — from its
    /// Workflow row; a step declaring none is refused, naming the
    /// fix), and PRINTS the exact prompt: `boss brief`'s rendering plus
    /// the run id. The prompt is stdout and nothing else is, so
    /// `boss dispatch <packet> > prompt.txt` is what you paste. Set
    /// `BOSS_COMMIT_TRAILER` to your own session's attribution lines
    /// and the prompt's rules carry them as the commit trailer, saying
    /// where they came from (89d1572c).
    Dispatch {
        /// Recover retained artifacts from a previously admitted cluster
        /// launch. Requires a fresh own active BOSS_AGENT_RUN; never starts
        /// a harness, changes its old terminal or deletes a retained workspace.
        #[arg(long,conflicts_with_all=["replay_launch","started","report","from_hook","next","launch","step","model","budget","effort","force"])]
        recover_launch: bool,
        /// Replay durable cluster observer/terminal receipts as their original
        /// observer. Requires a fresh active own run; performs no compute effect.
        #[arg(long,conflicts_with_all=["recover_launch","started","report","from_hook","next","launch","step","model","budget","effort","force"])]
        replay_launch: bool,
        /// After reading the whole START: record the declared own-run
        /// worker receipt. Requires BOSS_AGENT_RUN and your own building
        /// assignment: a READY step nominated to you is claimed first (it
        /// becomes ACTIVE), one nominated to anyone else or to nobody is
        /// refused. Carries no timestamp, never creates/reassigns a run.
        #[arg(long, conflicts_with_all=["report","from_hook","next","step","model","budget","effort","force"])]
        started: bool,
        /// With --started: bind or adopt this run's source worker before
        /// acknowledging START. The published controller owns retries and
        /// frees the recorded worker when the run reports.
        #[arg(long, requires = "started")]
        local_root: Option<std::path::PathBuf>,
        /// With --started and --local-root: JSON with summary, excludes
        /// and item (exactly one of backlog_item, partial_item, no_item).
        /// At most 65536 bytes. Without it an existing car is still
        /// adopted but no new early car is admitted; normal gate filing remains.
        #[arg(long, requires_all = ["started", "local_root"])]
        car_file: Option<std::path::PathBuf>,
        /// Print one original a run records (design e72dc7c9):
        /// a manifest number, `snapshot` (the packet GET as answered) or
        /// `legacy` (the complete unbounded brief), or `selection` (the
        /// complete native selection receipt). `<PACKET>` is the RUN.
        /// Verified against the run's manifest and the immutable file
        /// before a byte is printed; the account goes to stderr.
        #[arg(long, conflicts_with_all=["started","report","from_hook","next","step","model","budget","effort","force"])]
        original: Option<String>,
        /// The hook's door (design 511fa7d4 car 2b): read a Claude Code
        /// PreToolUse payload on stdin and record the Agent call as a
        /// run — dispatch the packet the prompt names with the prompt as
        /// its brief (the run section comes back on stdout as the
        /// tool's updatedInput), link a run the prompt already carries,
        /// or count an untracked run. `<PACKET>` is then the work-session
        /// packet the run belongs to, or `-` for none.
        #[arg(long)]
        from_hook: bool,
        /// The packet: its full uuid, 8+ characters of its id, or its
        /// branch. With --report, the RUN (the agent-run id `boss
        /// dispatch` printed). Omit it with --next, which takes the
        /// packet from the queue instead.
        #[arg(required_unless_present = "next")]
        packet: Option<String>,
        /// THE DURABLE INBOX (design 8382bbb2): take the first ready step
        /// at your own TREE station and its subtree — the seats your
        /// agents row declares, in order, followed by the company root —
        /// in its own order (priority, then age), that is nominated to
        /// you (by any id the agents registry ties to you), else the
        /// first one nobody holds, and dispatch that instead of a packet
        /// named here (backlog 67d4344b). Only steps your role, model and
        /// assignment let you claim are taken: a role or a model is an
        /// executor filter, not a station (design 6e42c6de). The queue is
        /// the record, so the work outlives whatever put it there — a
        /// dispatch that lived in a session orphaned fifteen runs when
        /// that session died on 2026-09-19.
        #[arg(long, conflicts_with_all = ["report", "from_hook", "step"])]
        next: bool,
        /// With --next: pull from this one declared tree station (and
        /// its subtree) instead of your own, e.g. `engineering`. A
        /// generated `q.<role>.<kind>` or `a.<role>.<model>` name is
        /// refused, naming this form (design 6e42c6de).
        #[arg(long, requires = "next")]
        station: Option<String>,
        /// With --next --station: send this uuid as the station pull's
        /// request id instead of minting one, so a caller that reserved
        /// under it (the build-runner, design 59d3cd97 D1) can settle on
        /// the receipt or refusal that carries it (design cccd9440;
        /// backlog 06d3a8f2). Refused: a nil, malformed or non-canonical
        /// id; an id other than the request the local pull journal still
        /// holds pending, unless the server shows that one settled, when
        /// its entry is kept as evidence and this pull goes on; and, by
        /// the server, an id already recorded for another station or
        /// actor. The same id again replays its pull.
        #[arg(long, requires = "station", value_parser = parse_request_id)]
        request: Option<uuid::Uuid>,
        /// When there is no room (the exit 75), wait for room instead of
        /// ending: read room every 15 s, dispatch again when there is
        /// some, and stop with exit 75 after 20 minutes. Nothing is
        /// claimed or kept while waiting (design 3425caf6 D3). Each
        /// attempt is a fresh request, so it does not take --request.
        /// Not with --launch, which skips the room read and so never
        /// meets the exit 75 it would wait on (review 05af5230 F2); a
        /// building claim that meets a full pool after the room read said
        /// room is a race that ends as before, without waiting.
        #[arg(long, conflicts_with_all = ["request", "report", "from_hook", "started", "original", "recover_launch", "replay_launch", "launch"])]
        wait: bool,
        /// The step's slug. Omit it when the packet is at exactly one.
        #[arg(long, conflicts_with = "report")]
        step: Option<String>,
        /// Deliberately resume work through the named self-claim door.
        /// The server checks the recorded recovery window and records
        /// the choice on the signed claim fact (design 11c82c25).
        #[arg(long, conflicts_with_all = ["next", "report", "from_hook", "launch", "started", "original", "recover_launch", "replay_launch", "force_standard"])]
        resume_recovery: bool,
        /// Named dispatch overrides the block's model with one on the rate card. With --next,
        /// the model must match your registered default and applies to the run after selection.
        #[arg(long, conflicts_with = "report")]
        model: Option<String>,
        /// Override the block's budget, in USD.
        #[arg(long, conflicts_with = "report")]
        budget: Option<f64>,
        /// Override the block's effort: low, medium or high.
        #[arg(long, conflicts_with = "report")]
        effort: Option<String>,
        /// The other end of the run: record the builder's handback on
        /// the run named by `<PACKET>`, complete its `reported` step when
        /// the green has opened it, and write the finish to agent_runs.
        /// A GREEN run's worktree cargo target (`$WT_TARGET_ROOT/
        /// target-agent-*`, wt-cargo's) is freed and the bytes recorded
        /// on the run as `scratch_target`; a run that is not green keeps
        /// its target for the rescue.
        #[arg(long, requires = "handback")]
        report: bool,
        /// With --report: the handback (packet, branch, sha, gate, what
        /// changed, what it saw).
        #[arg(long, requires = "report", group = "handback")]
        summary: Option<String>,
        /// With --report: the handback, read from this file — the longest
        /// prose any verb takes, so the one most worth keeping out of the
        /// shell (backlog 6f1e9b99). Exclusive with --summary.
        #[arg(long, requires = "report", group = "handback")]
        summary_file: Option<std::path::PathBuf>,
        /// With --report: what the run cost in dollars, as the session's
        /// usage line reports it.
        #[arg(long, requires = "report")]
        spend_usd: Option<f64>,
        /// With --report: the token count — a total (761000) or the
        /// input,output split (740000,21000). A split is priced at the
        /// card's two rates; a total at the model's declared blend, and
        /// the record says which. SUPERSEDED whenever the run's
        /// transcript is read (backlog e6b2066f): the report meters the
        /// run from it and keeps this figure beside the record only for
        /// comparison — a harness `subagent_tokens` is the run's final
        /// context size, not what it consumed.
        #[arg(long, requires = "report")]
        tokens: Option<String>,
        /// With --report: the run's subagent transcript, when the
        /// report cannot find it itself (it looks for the one
        /// `<projects>/*/*/subagents/agent-*.jsonl` naming the run).
        #[arg(long, requires = "report")]
        transcript: Option<std::path::PathBuf>,
        #[command(flatten)]
        ending: dispatch_evidence::Ending,
        /// Dispatch anyway when a car carrying this packet's fix has
        /// already MERGED (a7837d81). The refusal is not a guess about
        /// the tree: it names the car, its branch and its merge. Force
        /// it when the packet asks for more than that car carried —
        /// and say what the rest is in the run's summary. On a car's
        /// `review` step it re-reviews a head its last reviewer already
        /// judged (80d1c8f5), recorded on the run as `rereview`.
        #[arg(long, conflicts_with_all = ["report", "next", "from_hook"])]
        force: bool,
        /// Dispatch this STANDARD step although urgent steps assigned or
        /// nominated to you are ready to start (backlog 90bff1f3). Without
        /// it the verb refuses before claiming anything, naming each
        /// urgent step and the `boss dispatch` that starts the first.
        /// Requires --why (or --why-file): the reason is written to this
        /// packet's `dispatch_note` and the run's `urgent_first_override`
        /// before the claim.
        #[arg(long, conflicts_with_all = ["report", "next", "from_hook", "started", "recover_launch", "replay_launch"])]
        force_standard: bool,
        /// With --force-standard: why this standard step goes before your
        /// urgent work. SINGLE-quote it, or use --why-file.
        #[arg(long, requires = "force_standard", conflicts_with = "why_file")]
        why: Option<String>,
        /// With --force-standard: the why, read from this file — no shell
        /// in the path (backlog 2376b89e).
        #[arg(long, requires = "force_standard")]
        why_file: Option<std::path::PathBuf>,
        /// Qualify a LANDED car you did not build (design 4943a537):
        /// `<PACKET>` is the car. Opens its `car-qualification` packet,
        /// or finds the one open, and dispatches its `qualify` step, so
        /// `boss prove` can record the proof from that run. Refused,
        /// before anything is filed, for a car that has not merged, has
        /// a registered probe or no proof_event, whose `proven` is not
        /// ready, or whose builder is you or cannot be read.
        #[arg(long, conflicts_with_all = ["next", "report", "from_hook", "launch", "started", "original", "recover_launch", "replay_launch", "step", "force", "resume_recovery"])]
        qualify: bool,
        /// START the harness the step's model names, instead of only
        /// printing the prompt (backlog 2f7b8c00). The agents registry
        /// row whose default_model is the model names the actor, and the
        /// file under infra/platform/harnesses/ that signs as it says
        /// how it is started. The run is filed under that actor, its
        /// building step is placed with it, and the process gets a new
        /// locked worktree, the prompt on stdin, a process group of its
        /// own, and a CLEARED environment holding the file's pass list,
        /// that actor as BOSS_ACTOR, the run as BOSS_AGENT_RUN and — when
        /// the file says home = "own" — an empty HOME made for the
        /// launch. THIS IS NOT ISOLATION: the process runs as your Unix
        /// account, so every file you can read (your real home by its
        /// path, the machine token, another harness's login) it can
        /// read, and it signs as that actor because it is told to, not
        /// because anything stops it signing as you. Only a separate
        /// account would. STOPPING THIS VERB STOPS THE PROCESS: Ctrl-C,
        /// TERM or HUP stops the launched group and ends the run `died`,
        /// and a verb that is killed outright has the kernel send TERM to
        /// the one process it spawned (a parent-death signal). That is
        /// a request: a process that ignores TERM outlives a killed
        /// verb, and what that process started is not signalled at all.
        /// A killed verb also writes nothing, so the run's launch stays
        /// `starting` until the silence clock ends it. The pid and process
        /// group are on the run (launch_process.pid, launch_process.pgid) and in
        /// <launch-dir>/pid from the moment the process exists; stop a
        /// leftover by hand with `kill -TERM -<pgid>` and then, for
        /// whatever is left, `kill -KILL -<pgid>`. Start it where
        /// nothing stops the verb before --launch-minutes. The verb
        /// stays until the process exits,
        /// judges it on that exit, stops its whole process group, and
        /// records what it saw on the run as `launch` — the model its
        /// transcript names beside the one declared. A process that
        /// cannot start, exits non-zero, outlives --launch-minutes or
        /// prints no completed turn ends the run `died`. Refused, before
        /// anything is claimed, for a harness its own coordinator
        /// starts, a harness that signs as you, a profile the harness
        /// declares no sandbox for, and a checkout whose
        /// infra/platform/harnesses is not origin/main's.
        #[arg(long, requires = "launch_dir", conflicts_with_all = ["report", "next", "from_hook", "started"])]
        launch: bool,
        /// With --launch: a directory that does NOT exist yet. It gets
        /// the worktree, the prompt, the process's whole stdout and
        /// stderr, its last message and the receipt.
        #[arg(long, requires = "launch")]
        launch_dir: Option<std::path::PathBuf>,
        /// With --launch: minutes the process may run before it is
        /// stopped and the run ended `died`.
        #[arg(long, requires = "launch", default_value_t = 30)]
        launch_minutes: u64,
    },
    /// Where the IT department's work comes from — the input-channel
    /// mix (user-feedback vs monitoring/error-discovery), the algedonic
    /// reading over recent work (docs/design/it-delivery-channels.md) —
    /// plus the delivery mix over the dock and the per-tier mix
    /// (ba429e7f): is the core settling while work moves outward.
    Channels {
        /// Complete native train population with actual delivery durations,
        /// missing evidence, unknown channels and right-censored observations.
        #[arg(long, conflicts_with_all = ["delivery_evidence", "tiers", "backfill_tiers", "core_changes", "since"])]
        delivery_times: bool,
        /// Read publication and whole registry equality for a frozen delivery
        /// plan. This observes only; it never publishes or applies anything.
        #[arg(long, group = "channel_source", requires = "publication_head", conflicts_with_all = ["tiers", "backfill_tiers", "core_changes", "since"])]
        delivery_evidence: Option<std::path::PathBuf>,
        /// Capture complete successful Cargo messages and actual binary inputs.
        #[arg(long, group = "channel_source", requires = "compiler_artifacts", conflicts_with_all = ["delivery_times", "tiers", "backfill_tiers", "core_changes", "since", "root_tree_reader"])]
        compiler_inputs: Option<std::path::PathBuf>,
        #[arg(long, requires = "compiler_inputs")]
        compiler_artifacts: Option<std::path::PathBuf>,
        /// Re-read native publication/equality and actual image compiler inputs.
        #[arg(long, group = "channel_source", conflicts_with_all = ["delivery_times", "tiers", "backfill_tiers", "core_changes", "since"])]
        compatible_source: Option<String>,
        /// Exact native merge commit whose published tree must equal the plan.
        #[arg(long, requires = "delivery_evidence")]
        publication_head: Option<String>,
        /// Repository holding the frozen objects and the normal forge origin.
        #[arg(long, requires = "channel_source")]
        repository: Option<std::path::PathBuf>,
        /// Root deployment generation's qualified, frozen read-only forge door.
        #[arg(long, requires = "channel_source", conflicts_with = "compiler_inputs")]
        root_tree_reader: Option<std::path::PathBuf>,
        /// Read each CLOSED train's merge commit in this checkout and
        /// stamp software_tiers on the train (idempotent: a train that
        /// carries it is skipped) instead of printing the mixes.
        #[arg(long, conflicts_with = "tiers")]
        backfill_tiers: bool,
        /// Print ONLY the tier reading over landed trains — coverage
        /// first, direction outward, no target ratio — the form the
        /// platform retro quotes every week (79fdc808). Reads the system
        /// of record alone: no git, no dock.
        #[arg(long)]
        tiers: bool,
        /// Print ONLY the absolute number of core file-touches landed
        /// per day on origin/main in this checkout — the crest signal
        /// David chose (bd93d2be): direction down, no target, no
        /// threshold. The platform retro quotes it beside --tiers.
        /// Reads git alone: fetch first.
        #[arg(long, conflicts_with_all = ["tiers", "backfill_tiers"])]
        core_changes: bool,
        /// Print ONLY where the window's delivery time went: gate check
        /// seconds by check and day, car and train stage timings
        /// (median and p90), and which tests failed across gates
        /// (dd4d5f51, 1a75675a). The cohort is the packets OPENED in the
        /// window, held equal to the terminal report's count of it.
        /// Default: the last seven whole days. Read-only.
        #[arg(long, conflicts_with_all = ["channel_source", "delivery_times", "tiers", "backfill_tiers", "core_changes"])]
        stages: bool,
        /// Who completed steps on closed factory packets in the previous
        /// two whole UTC weeks. Read-only, with unknown evidence shown.
        #[arg(long, conflicts_with_all = ["channel_source", "delivery_times", "tiers", "backfill_tiers", "core_changes", "stages", "since", "until"])]
        executor_share: bool,
        /// The window: trains closed on or after this date (YYYY-MM-DD).
        /// Default for the mix: the last 30 days; for the backfill: all.
        #[arg(long)]
        since: Option<chrono::NaiveDate>,
        /// The window's last day, included (YYYY-MM-DD). Default: today;
        /// for --stages, yesterday.
        #[arg(long, conflicts_with_all = ["channel_source", "delivery_times", "backfill_tiers"])]
        until: Option<chrono::NaiveDate>,
    },
    /// A conflict-skipped car back aboard, with the traps encoded:
    /// new branch from current main (never a force-push), rebase with
    /// ONE human stop on a real conflict, gate, receipt machine-copied
    /// to regate_receipt, packet repointed and skip cleared (e7c86455).
    Rerail {
        /// The car: its branch, or 8+ characters of its id.
        car: String,
        /// Skip straight to transcription + repoint — the branch is
        /// already pushed and gated (the post-conflict path). With no
        /// `<branch>-rerail` on the forge there is nothing to rerail
        /// to, so this REFRESHES the car where it stands: the current
        /// green receipt is copied on and the stale skip cleared. That
        /// is the way to fix "gated, then changed" on an already
        /// re-railed or rebased car, and it refuses unless a green
        /// gate-run vouches for the branch's head right now.
        #[arg(long)]
        finish: bool,
        /// Replay the car in THIS checkout (a worktree of this repo,
        /// clean), so a conflict is resolved where you already work.
        /// Default: the worktree you run from when it is a linked one —
        /// a worktree-isolated builder cannot run git under the main
        /// repository's `.git` (ce9a7d8f) — and a disposable worktree
        /// under the shared git directory from the main checkout.
        #[arg(long, conflicts_with = "finish")]
        worktree: Option<String>,
        /// Report what would happen without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// File a design-doc packet in the shape the protocol can process.
    ///
    /// The `design-doc` workflow declares no metadata schema and its
    /// review step never mentions `questions` — the one field the
    /// protocol exists to process — so a malformed draft is admitted
    /// silently and reaches the reviewer with nothing to answer. This
    /// verb writes the working shape so nobody has to know it.
    ///
    /// `boss design revise <design> --markdown-file <f> --why <reason>`
    /// changes a filed design's text while its review is open: one write
    /// to both copies, the revision recorded, the review marked revised.
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Design {
        #[command(subcommand)]
        action: Option<DesignAction>,
        /// The doc's title.
        #[arg(required = true)]
        title: Option<String>,
        /// The doc body, as TEXT. A file name here is refused — two
        /// designs reached review with a /tmp path for a body (backlog
        /// 1763d5af); pass the file with --markdown-file instead.
        #[arg(long, default_value = "")]
        markdown: String,
        /// The doc body, read from this file. Exclusive with --markdown.
        #[arg(long, conflicts_with = "markdown")]
        markdown_file: Option<std::path::PathBuf>,
        /// An open question as `anchor|title|proposal`. Repeatable.
        /// Only for strategy or priority trade-offs, trust and security
        /// boundaries, credentials, money, and brand or voice — every
        /// other choice the author decides from the company frame and
        /// writes into the markdown with its reason (backlog 4f71e608).
        #[arg(long = "question")]
        questions: Vec<String>,
        /// Record it without queuing a review — for a doc that states
        /// a decision already made. Never for one that changes an answer
        /// another design recorded: declare that with --replaces.
        #[arg(long, conflicts_with = "questions")]
        no_questions: bool,
        /// The docs/design path this packet mirrors, when there is one.
        #[arg(long)]
        doc_path: Option<String>,
        /// The user-feedback or backlog-item this design decides (id or
        /// 8+ char prefix). Records the `answers` job edge on the
        /// design and gives that packet's open design-review a real
        /// question; when the design is published, the dispatcher
        /// completes that step with the verdict — one decision, not
        /// two (backlog 5f0b2661).
        #[arg(long)]
        answers: Option<String>,
        /// A visual exhibit as `anchor|title|path.html`. Repeatable. The
        /// file is read as bytes (no shell between it and the record),
        /// must be self-contained UTF-8 HTML, and is rendered on
        /// /it/design in a sandboxed frame that runs its inline style and
        /// script and reaches nothing else (design 26a89f11). Up to 256
        /// KB it rides inline; above that it is attached to the review
        /// step in the file store (as `boss attach` does, up to the
        /// store's limit) and carried by reference with the sha256 its
        /// read-back confirmed. Needs questions: it rides the review step.
        #[arg(long = "exhibit")]
        exhibits: Vec<String>,
        /// Bind an exhibit to the question it is asked about, as
        /// `question|exhibit` anchors (e.g. `Q1|E1`). Repeatable; the
        /// review renders a bound exhibit beside its question.
        #[arg(long = "bind")]
        binds: Vec<String>,
        /// Declare that a question of this design replaces an answer
        /// another design recorded, as `question|design|anchor` (e.g.
        /// `Q1|<full id of the other design>|q2-sweep`). Repeatable.
        /// Refused when that design records no answer to that anchor, and
        /// with --no-questions: the new answer is asked for like the old
        /// one was. When a person gave the old answer, the review is put
        /// in that person's queue and no agent may answer it. Prose that
        /// replaces an answer without this flag is seen by no check, so
        /// declare it (backlog d47d28d0).
        #[arg(long = "replaces")]
        replaces: Vec<String>,
    },
    /// Observe a registered native evidence contract as the protected probe
    /// account. Reports a separate observation; records no car proof or attempt.
    ObserveProof {
        /// Exact append-only versioned contract name, never executable text.
        contract: String,
    },
    /// Prove a merged car in production by RUNNING a probe.
    ///
    /// The verb executes the command itself and records exit status and
    /// output verbatim, refusing unless the probe exits zero and prints
    /// what was claimed. `proven` used to require only prose, which is
    /// how a change got reported done on an HTTP 204.
    ///
    /// On a host holding no reader credential — the dev pod, by design —
    /// a probe that runs `boss-sor-read` is refused before it runs, by
    /// hand, by --recheck and by --disproved: its reads would carry no
    /// token. The forge's unattended door proves it instead, on the
    /// train's arrival and hourly after (design 00227628).
    ///
    /// Probe commands use LC_ALL=C and TZ=UTC at the hand/rehearsal,
    /// host-free recheck, --disproved and unattended doors, so sorting and dates do
    /// not depend on the host. Other environment boundaries are unchanged.
    Prove {
        /// Car to prove: its branch, or 8+ characters of its id.
        /// Absent only with --sweep, which reads every car.
        #[arg(required_unless_present = "sweep")]
        car: Option<String>,
        /// Command to run against production. Its exit and output are
        /// the evidence; it is recorded so it can be re-run later.
        #[arg(long)]
        probe: Option<String>,
        /// String the probe must print for the claim to hold. A bare
        /// number is compared as a WHOLE token (so `1` is not matched
        /// by `10`) and warns: have the probe assert internally and
        /// print a unique token instead.
        #[arg(long)]
        expect: Option<String>,
        /// Record a probe for a landed car without executing or proving it.
        /// Retains the original event and prior probe beside this registration;
        /// the forge's existing run-car-probe door runs the recorded command.
        #[arg(long, requires_all = ["probe", "expect"], conflicts_with_all = ["from_car", "unattended", "recheck", "replace", "exit_only", "disproved", "superseded_by", "probe_anyway", "method", "method_file"])]
        record_probe: bool,
        /// Assert on the exit code alone, when the command IS the test
        /// (`grep -q`, `test -f`). Recorded, so a reader sees it.
        #[arg(long)]
        exit_only: bool,
        /// What the probe means, in prose, for a human reader.
        #[arg(long)]
        verified: Option<String>,
        /// The meaning, read from this file — no shell between the bytes
        /// and the proof (backlog 6f1e9b99). Exclusive with --verified.
        #[arg(long, conflicts_with = "verified")]
        verified_file: Option<std::path::PathBuf>,
        /// How it was checked, if that needs saying.
        #[arg(long)]
        method: Option<String>,
        /// The method, read from this file. Exclusive with --method.
        #[arg(long, conflicts_with = "method")]
        method_file: Option<std::path::PathBuf>,
        /// Re-run the proof already recorded and report whether it
        /// still holds. Read-only: records nothing.
        #[arg(long)]
        recheck: bool,
        /// Put a BETTER probe under a claim that is already proven,
        /// for a proof that was transient rather than wrong. The
        /// original stays on the step; the replacement is recorded
        /// beside it, because a proof that used to hold is evidence
        /// about the system rather than a mistake to erase (2b30eff4).
        /// A closed car takes one too, beside its completed proof, so a
        /// recorded probe that can never pass is not its last word
        /// (90f6ede0).
        #[arg(long)]
        replace: bool,
        /// Run the probe and report, without recording anything.
        #[arg(long)]
        dry_run: bool,
        /// Run the probe the car ITSELF recorded at park time
        /// (`--park-probe` / `--park-expect` on `boss gate`, copied to
        /// the car's `proof_probe` / `proof_expect`) instead of one
        /// given here. `--verified` defaults to the car's summary.
        /// Runs HERE, on this box — as you, with no timeout unless a
        /// reader door opens for it (180 s, and it says so) — but in
        /// the environment the forge's own door builds: the sanctioned
        /// reader first on PATH and the read-scoped identity and port
        /// table exported, so the two doors run one text one way
        /// (18fee481). A probe that names a tool this machine has and
        /// the forge does not can still pass here and be unrunnable
        /// there (f9304366); that mismatch is named, not refused.
        #[arg(long, conflicts_with_all = ["probe", "expect", "exit_only"])]
        from_car: bool,
        /// The machine's door: what the forge's ops-runner runs for a
        /// `run-car-probe` ops-request (backlog 9f00a805, replacing the
        /// shell twin infra/forge/run-car-probe.sh). Nobody is reading,
        /// so every outcome is written on the car and the exit code IS
        /// the verdict: 0 proven, 1 not proven, 3 did not run, 75 not
        /// yet, 2 refused. The car is a full id; the probe runs as
        /// BOSS_PROBE_USER in BOSS_PROBE_DIR under BOSS_PROBE_TIMEOUT
        /// with the read-only reader on its PATH, never as root.
        #[arg(long, requires = "from_car", conflicts_with_all = ["recheck", "replace", "dry_run", "verified", "verified_file", "method", "method_file", "probe_anyway"])]
        unattended: bool,
        /// Run a probe this verb REFUSES, stating why.
        ///
        /// The refusal it escapes is the one rule `boss gate
        /// --park-probe` and this verb now share: a probe that reads the
        /// system of record with no identity is answered a NARROWER
        /// WORLD in silence, so an absence assertion passes falsely
        /// (61085a9e). The escape exists because a text check cannot see
        /// an identity supplied some other way — and it takes a REASON,
        /// recorded in the proof as `overridden`, because `--recheck`
        /// re-runs a recorded probe later when nobody is watching, and
        /// an override nobody can find is the same defect again.
        #[arg(long, value_name = "REASON")]
        probe_anyway: Option<String>,
        /// Record that the car's claim is MEASURED FALSE and close it
        /// through ship-a-change's `disproved` terminal (backlog
        /// 08664157). The probe must FAIL — exit 1, the probe's own
        /// "judged false"; a pass, a not-yet, a probe that did not run
        /// or crashed is refused — and its run is recorded verbatim, the
        /// way a proof is. Only a landed car still owed its proof can
        /// take it; the car is closed, never deleted, and the shed stops
        /// counting it. Needs --superseded-by and --verified(-file).
        #[arg(long, requires = "superseded_by", conflicts_with_all = ["recheck", "replace", "exit_only", "unattended", "method", "method_file"])]
        disproved: bool,
        /// With --disproved: where the real remedy lives — the landed
        /// car that fixed it (branch or id) or the backlog item that
        /// carries the fix (id). Resolved and checked before anything is
        /// written.
        #[arg(long, requires = "disproved", value_name = "CAR_OR_ITEM")]
        superseded_by: Option<String>,
        /// Judge every car's RECORDED proof against the current probe
        /// rules and print each one a rule now refuses that carries no
        /// correction naming that rule (design acadeac5). Writes
        /// nothing: a correction needs a fresh measurement, through
        /// `boss correct <car> --step proven --field proof`.
        #[arg(long, conflicts_with_all = ["car", "probe", "expect", "record_probe", "exit_only", "verified", "verified_file", "method", "method_file", "recheck", "replace", "dry_run", "from_car", "unattended", "probe_anyway", "disproved", "superseded_by"])]
        sweep: bool,
        /// With --sweep: judge only proofs recorded at or after this
        /// date (2026-10-01) or RFC 3339 instant. It conflicts with the
        /// car because `requires = "sweep"` alone let `--since` ride a
        /// plain `boss prove <car>` (measured by the parse test): every
        /// prove that is not a sweep takes a car, so this refuses it.
        #[arg(long, requires = "sweep", conflicts_with = "car", value_name = "DATE")]
        since: Option<String>,
    },
    /// Publish a branch to the forge, in one verb, and verify it.
    ///
    /// A workstation holds no forge credential, so the branch travels
    /// via the conductor's clone. Doing that by hand mangled a refspec
    /// on 2026-08-28 (zsh reads `$B:refs/...` as a `:r` modifier); a
    /// verb has no argv for a shell to eat.
    Publish {
        /// Branch to publish. Pushed from the current HEAD.
        branch: String,
        /// Git remote naming the conductor's clone.
        #[arg(long, default_value = "gcp")]
        remote: String,
        /// Show the two hops without pushing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Drain publish-request packets (workflow publish-request v1,
    /// filed 0b1b32f9): a workspace with no forge credential ships its
    /// branch as a bundle on a packet; this verb — run where the forge
    /// credential lives — verifies the bundle against the declared
    /// shas and pushes, or refuses with the reason on the packet.
    /// Never force-pushes. Also runs at the head of every `boss train
    /// reconcile` (the ten-minute tick) and `boss train run` (the
    /// twice-daily window), before reconcile/board, so a fresh branch
    /// can be gated the same cycle — it rode `run` alone until
    /// 2026-09-15, which after the cadence split left a filed branch
    /// waiting up to 12 h (backlog 03e81aa9).
    PublishRequests {
        /// Clone to fetch and push in. Defaults to the working
        /// directory.
        #[arg(long, default_value = ".")]
        clone: String,
        /// Remote naming the forge in that clone. Remote names are
        /// per-clone: the conductor's branch-push remote is `fork`, a
        /// fresh clone's is `origin`.
        #[arg(long, default_value = "origin")]
        remote: String,
        /// List what would be drained without pushing or completing
        /// anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Read the feedback triage board from a terminal. Read-only on
    /// purpose: taking an item, annotating it, or closing it goes
    /// through the board or the step API, so every state change
    /// carries an actor.
    ///
    /// (This doc comment was once orphaned onto `Gate` by a car
    /// resolving a conflict at this enum's contended anchor — the
    /// 84f9fbc0 collision class — and `--help` described `gate` as
    /// the triage board. `tests::about_text_stays_with_its_verb`
    /// pins it in place now.)
    Queue {
        /// Column to show: all | waiting | with-agent |
        /// routed[:disposition] | done
        #[arg(default_value = "all")]
        column: String,
    },
    /// Job-packet network diagnostics (the packet-loss decision in docs/architecture-decisions.md).
    Packet {
        #[command(subcommand)]
        action: PacketAction,
    },
    /// Query the audit log for domain events
    Audit {
        /// Filter by event kind prefix (e.g., "catalog.model")
        #[arg(long)]
        kind: Option<String>,
        /// Filter by source service (e.g., "catalog")
        #[arg(long)]
        source: Option<String>,
        /// Maximum entries to show
        #[arg(short = 'n', long, default_value = "20")]
        limit: u32,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    // ------------------------------------------------------------------
    // Per-module verbs — one `#[command(flatten)]` pair per verb, kept
    // ALPHABETIZED. A new top-level verb registers its own `Cmd` enum
    // (which carries the verb's doc comment and arguments) plus a
    // `dispatch` fn in its own module, and lands here as two lines at
    // its alphabetical position — one `mod` line, this pair, one match
    // arm in `main`. It does NOT add an inline variant above: inline
    // variants all insert at this enum's tail, so any two in-flight
    // subcommand cars conflict there and only one boards each train
    // (84f9fbc0). Single lines at distinct alphabetical positions merge
    // clean — the same measured behavior as the `mod` list. A verb that
    // belongs to an existing group still goes inside that group's
    // action enum (`WorkflowAction`, `JobAction`, ...), which touches
    // no shared line at all.
    // ------------------------------------------------------------------
    #[command(flatten)]
    Attach(attach::Cmd),
    #[command(flatten)]
    Automations(automations::Cmd),
    #[command(flatten)]
    Block(block::Cmd),
    #[command(flatten)]
    Bundle(bundle::Cmd),
    #[command(flatten)]
    Check(check::Cmd),
    #[command(flatten)]
    Classify(classify::Cmd),
    #[command(flatten)]
    Correct(correct::Cmd),
    #[command(flatten)]
    Credential(credential::Cmd),
    #[command(flatten)]
    Events(events::Cmd),
    #[command(flatten)]
    Flag(flag::Cmd),
    #[command(flatten)]
    Experiment(experiment::Cmd),
    #[command(flatten)]
    Factory(factory::Cmd),
    #[command(flatten)]
    GateHold(gate_hold::Cmd),
    #[command(flatten)]
    Handoff(handoff::Cmd),
    #[command(flatten)]
    Ledger(ledger::Cmd),
    #[command(flatten)]
    Merged(merged::Cmd),
    #[command(flatten)]
    Receipt(receipt::Cmd),
    #[command(flatten)]
    Repair(repair::Cmd),
    #[command(flatten)]
    Reservation(reservation::Cmd),
    #[command(flatten)]
    Running(running::Cmd),
    #[command(flatten)]
    Steps(steps::Cmd),
    #[command(flatten)]
    Tenant(tenant::Cmd),
    #[command(flatten)]
    Estate(estate::Cmd),
    #[command(flatten)]
    Recovery(recovery::Cmd),
}

#[derive(Subcommand)]
enum CarAction {
    /// Open the car for a branch at the START of its build.
    ///
    /// Files the `ship-a-change` packet at `opened`, declares the
    /// `scope` it was given, CLAIMS the `build` step, and records who is
    /// building, on which host, in which worktree, since when. A green
    /// then FINISHES this packet — `boss park` and the dispatcher's
    /// auto-park handler both adopt a car that is already building —
    /// so a branch has exactly ONE packet from its first minute.
    ///
    /// WHY (backlog be025b44): the packet used to be filed at GREEN,
    /// which is the END of the build. On 2026-09-09 four builders ran
    /// for 19–47 minutes each and the yard showed an empty dock
    /// throughout; on 2026-09-08 three builder sessions died mid-flight
    /// and nothing anywhere said so.
    Open {
        /// The branch whose build is starting.
        branch: String,
        /// What the change does. Its first sentence becomes the title.
        #[arg(long)]
        summary: String,
        /// What it deliberately leaves out. The load-bearing half: it
        /// is what keeps the car small enough to review.
        #[arg(long)]
        excludes: String,
        /// Backlog item this change answers (a ref-checked job edge).
        /// This car IS that item's build: the item is routed to `build`
        /// when the car opens — that is when the build starts — and the
        /// arrival rule CLOSES it when the car lands.
        ///
        /// Exactly ONE of this, --partial-item or --no-item is required.
        /// The same three answers `boss gate --park-*` demands, asked
        /// here so the answer is stated once, at build start, with the
        /// gate merely confirming it (90d291bb).
        #[arg(long)]
        backlog_item: Option<String>,
        /// The item this change is ONE PIECE of — recorded as
        /// provenance, NOT as the closing edge.
        ///
        /// For an item that is several separable pieces. `backlog_item`
        /// is one-to-one and the arrival rule closes what it names, so
        /// naming a multi-piece item there closes it with work
        /// outstanding. This records which item the car belongs to under
        /// a key no rule follows, and leaves the item open for the rest.
        #[arg(long)]
        partial_item: Option<String>,
        /// This car answers NO item, and why.
        ///
        /// The escape for the item-less cars that legitimately exist — a
        /// fix David asks for in conversation, a defect found while
        /// building something else. The reason is the answer: it records
        /// which kind, so a later reader can tell a deliberate one from
        /// a forgotten one.
        #[arg(long, value_name = "REASON")]
        no_item: Option<String>,
        /// Report what would be filed, without filing it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Say what an open car's proof waits on — parked, or landed and
    /// awaiting proof.
    ///
    /// Records `waits_on` on the car through the metadata PATCH. A car
    /// that declares its wait is never named "ours to read" for the
    /// length of its not-yet streak alone; it is named the moment its
    /// `--seen` check finds the event in the record while the probe
    /// still says not yet (backlog b461341d). SINGLE-quote both values.
    ///
    /// It MERGES into the declaration the car already carries: each flag
    /// given replaces its field and every other field is kept, so an
    /// owner can be added without restating the event, and restating the
    /// event does not drop the owner (backlog e9b164a1).
    WaitsOn {
        /// The car: its branch, or 8+ characters of its id.
        car: String,
        /// The event or the actor the proof waits on, as prose. Needed
        /// unless the car already declares one.
        #[arg(long)]
        on: Option<String>,
        /// Shell text that exits 0 when the event is seen. A successful
        /// negative read prints JSON {"observation":"unseen"} and exits 1;
        /// every other or legacy nonzero outcome is unread. Run on the
        /// forge under the probe's rules after each not-yet.
        #[arg(long)]
        seen: Option<String>,
        /// Whose move the wait is: `world` for an event nobody here can
        /// cause, or the id of the actor whose act it is (emp-david).
        /// Without it the shed reads the wait as ours.
        #[arg(long)]
        owner: Option<String>,
        /// Hours from the car's opening the owner's move may take before
        /// the wait is ours again. Optional; positive.
        #[arg(long)]
        max_wait_hours: Option<u32>,
        /// The next observable check, as an RFC3339 time.
        #[arg(long)]
        next_check_at: Option<String>,
        /// The kind of packet whose CLOSE the probe waits on (gate-run,
        /// ops-request, ...). When one closes, the dispatcher re-runs the
        /// car's recorded probe at once instead of at the next hourly
        /// recheck (rule rerun-waiting-probes-on-their-declared-close).
        #[arg(long)]
        event_closes: Option<String>,
        /// Narrow --event-closes to a closing packet whose title starts
        /// with this (an ops-request's title leads with its verb).
        #[arg(long, requires = "event_closes")]
        event_title: Option<String>,
        /// Remove the declaration.
        #[arg(long, conflicts_with_all = ["on", "seen", "owner", "max_wait_hours", "next_check_at", "event_closes"])]
        clear: bool,
        /// Print the PATCH body without writing it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Supply the missing editor of a car from its own gate-run.
    ///
    /// For a car that records neither `built_by` nor `agent_run`, whose
    /// review the claim door therefore refuses to every seat (design
    /// efb0e44d D2). The server reads only the gate-run the car records
    /// (no gate-run can be named: naming one chose whose opener became
    /// the editor, review a8abd76a F1), holds it to a finished green
    /// whose durable submission froze the car's branch, receipt head and
    /// opener, and writes that gate-run's authenticated `opened_by` as
    /// `built_by`, naming the gate-run, through the conditional metadata
    /// door. It refuses a car that already records an editor or records
    /// no gate-run, a gate that names its run, and an opener that is no
    /// registered agent or person. WHY (backlog fd463d62): car e3a8a11c
    /// was filed before the auto-park recorded a run-less gate's opener,
    /// and nothing could repair it but a hand PATCH naming anyone.
    EditorFromGate {
        /// The car: its branch, or 8+ characters of its id.
        car: String,
        /// Say what would be asked, without asking.
        #[arg(long)]
        dry_run: bool,
    },
    /// Close a car whose work another car carries, on the evidence.
    ///
    /// `--carried-by`: its commits landed inside another car. Every
    /// commit is matched in the carrier (a landed car's branch, or the
    /// merge sha that landed it) by patch-id, or as the same authored
    /// commit replayed — which is accepted only with --accept-replay,
    /// after the files whose patch differs are named. A commit neither
    /// finds — a carrier that squashed the car into its own commit — is
    /// proven by the whole tree: merging the car's head into main writes
    /// main's own tree; otherwise the files are named and only
    /// --accept-net-diff retires it (backlog 2b198cac). Closes through
    /// ship-a-change's `landed-twin` terminal with the proof recorded.
    ///
    /// `--superseded-by`: another car replaced it, for the same item,
    /// and its own work never landed. Closes through `abandoned`,
    /// naming the successor. A successor under ANOTHER item is refused
    /// unless --other-item-why records why it is the same work.
    ///
    /// `--rejected-by-review`: a review judged its approach `changes`
    /// at its current head and an approved withdrawal of this car
    /// decided it; no car carries its work. Closes the car its review
    /// holds through `abandoned`, naming the review, the head, the
    /// decision, who decided and the reason; its item stays open,
    /// annotated `abandoned_car`. Refused on a landed or boarding car
    /// (backlog 058719b6; review 4cfc2534).
    ///
    /// Each way the hold comes off and the car is read back closed.
    /// WHY (backlog 87f1c86a): four landed twins sat held at the dock on
    /// 2026-09-24 with no verb that could close them.
    Retire {
        /// The car: its branch, or 8+ characters of its id.
        car: String,
        /// The landed car that carries its commits (branch), or the
        /// merge sha that landed them.
        #[arg(
            long,
            required_unless_present_any = ["superseded_by", "rejected_by_review"],
            conflicts_with_all = ["superseded_by", "rejected_by_review"]
        )]
        carried_by: Option<String>,
        /// The car that replaces it (branch or id) — live or landed, and
        /// naming the same item.
        #[arg(long, conflicts_with = "rejected_by_review")]
        superseded_by: Option<String>,
        /// The review run (id, 8+ characters) whose recorded `boss
        /// review` verdict judged THIS car `changes` at the head its
        /// review hold reads now — a review of an older head is refused.
        /// Needs --decision and --reason (or --reason-file). Run again
        /// on a car it already closed, it writes nothing to the car and
        /// finishes the item note the close owes.
        #[arg(long, value_name = "REVIEW-RUN", requires = "decision")]
        rejected_by_review: Option<String>,
        /// With --rejected-by-review: the APPROVAL that decided to
        /// withdraw the car, read: filed with `--source car:<car>` and
        /// `action: withdraw-car` in its metadata, closed `approved`, its
        /// decide step answered by the person it was put to (not its
        /// asker, not machinery). That actor is recorded as who decided.
        #[arg(long, value_name = "PACKET", requires = "rejected_by_review")]
        decision: Option<String>,
        /// With --rejected-by-review: why it is withdrawn. SINGLE-quote
        /// it, or use --reason-file.
        #[arg(long, requires = "rejected_by_review", conflicts_with = "reason_file")]
        reason: Option<String>,
        /// With --rejected-by-review: the reason, read from this file.
        #[arg(long, requires = "rejected_by_review")]
        reason_file: Option<std::path::PathBuf>,
        /// With --superseded-by: admit a successor that answers a
        /// DIFFERENT item, on this recorded why (name the review or
        /// design that judged it the same work). Recorded in the
        /// evidence with who accepted it; the car gets
        /// `superseded_by_item` + `supersede_why`, and this car's item
        /// is annotated, not closed (backlog a7d03f4a). SINGLE-quote it,
        /// or use --other-item-why-file.
        #[arg(
            long,
            requires = "superseded_by",
            conflicts_with = "other_item_why_file"
        )]
        other_item_why: Option<String>,
        /// With --superseded-by: the why, read from this file — no shell
        /// in the path (backlog 2376b89e).
        #[arg(long, requires = "superseded_by")]
        other_item_why_file: Option<std::path::PathBuf>,
        /// Accept commits carried as a REPLAY (same authored commit, a
        /// different patch — a conflict resolved on the way). Recorded
        /// in the evidence with who accepted it.
        #[arg(long, requires = "carried_by")]
        accept_replay: bool,
        /// Accept commits no carrier commit holds whose merge into main
        /// does NOT write main's own tree, after the verb has named the
        /// files that conflict or differ — your judgement that the car's
        /// work is on main. Recorded in the evidence with who accepted it.
        #[arg(long, requires = "carried_by")]
        accept_net_diff: bool,
        /// Judge and print, write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Fold a car into the open car its commits ride on: two changes
    /// that must land together are ONE car.
    ///
    /// Push the car's commits onto the carrier's branch first (its
    /// builder's rework road). The verb then proves the carrier's branch
    /// head on the forge holds every commit of the car — by patch-id, or
    /// as the same authored commit replayed, accepted only with
    /// --accept-replay (the proof `boss car retire` runs) — and records
    /// `folded_into` with that proof on the car, which stays HELD at the
    /// dock, after first claiming the car on the carrier (`carries`): a
    /// folded car is never a carrier and a carrier is never folded, so no
    /// two folds leave a chain or a cycle. No release lifts a folded car,
    /// a person's included. It is retired landed-twin when its carrier
    /// lands. Never write "release only with car X" in a note: no reader
    /// reads one (backlog df57ede3's free-text `rides_with` is the shape
    /// this replaces).
    ///
    /// `--undo --why`: the fold ended on the record, then its claim on
    /// the carrier withdrawn; the car stays held at the dock and releases
    /// as any held car does. `--undo --stranded <carrier> --why`: a fold
    /// stopped between its claim and its mark left a claim no fold rests
    /// on; this retires and withdraws it on the record.
    /// WHY (backlog 6e6ab9ac, design 2f75d67d): on 2026-10-16 a car meant
    /// to land only with another was released alone by a person.
    Fold {
        /// The car to fold: its branch, or 8+ characters of its id.
        car: String,
        /// The OPEN car that carries its commits (branch or id).
        #[arg(long, required_unless_present = "undo", conflicts_with = "undo")]
        into: Option<String>,
        /// Accept commits carried as a REPLAY (same authored commit, a
        /// different patch), after the files that differ are named.
        /// Recorded in the evidence with who accepted it.
        #[arg(long, requires = "into")]
        accept_replay: bool,
        /// End the fold, on the record. The car stays held.
        #[arg(long)]
        undo: bool,
        /// With --undo: instead of ending this car's fold, withdraw the
        /// claims the named carrier (branch or id) holds for this car that
        /// no live fold rests on — what a fold stopped between its claim
        /// and its mark leaves. Each is retired on this car's review step
        /// with --why, then withdrawn; a live fold's claim is kept.
        #[arg(long, requires = "undo")]
        stranded: Option<String>,
        /// Why the fold is undone. Single-quote it, or use --why-file.
        #[arg(long, requires = "undo", conflicts_with = "why_file")]
        why: Option<String>,
        /// --why read from a file: no shell word expansion touches it.
        #[arg(long, requires = "undo")]
        why_file: Option<std::path::PathBuf>,
        /// Judge and print, write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Close a car whose landing forge main LOST, and open the successor
    /// that rides again.
    ///
    /// Reads, itself, that the merge is NOT an ancestor of the forge's
    /// main (`git ls-remote origin refs/heads/main` + `git merge-base
    /// --is-ancestor`, in the clone it runs in); main carrying it, or any
    /// git failure, is a refusal. Then opens a successor car for the same
    /// branch (`supersedes` naming this one, first open work `gate`),
    /// corrects the landing note beside the review step, and closes the
    /// car through ship-a-change's `unlanded` terminal with the reading
    /// and the successor recorded. Never a reopen: both facts stay.
    /// WHY (backlog f9256445): train 2026-09-25 20:04 merged as c85941b4
    /// and main was back at 777a5888 within 32 seconds.
    ///
    /// SECOND READING, `--reverted-by <revert car|sha> --superseded-by
    /// <car>`: main still CARRIES the merge but reverted it (backlog
    /// 7f4694eb: car 526974b0, reverted by car 6c272983, its intent landed
    /// as car bfa6f7be). Reads, itself, that the merge IS on main, that the
    /// revert is on main and descends from the merge, and that it undoes
    /// every path of the car's own boarded diff (an empty diff against
    /// before the merge, or matching patch-ids) — a partial revert is
    /// refused naming the paths. Opens NO successor: the named car, which
    /// must answer the same item, gains `supersedes`; the car closes
    /// through `unlanded` naming the revert and the successor.
    ///
    /// THIRD READING, `--removed-by <car|sha>`: main still carries the
    /// merge, and a LATER landed change deleted the car's code (backlog
    /// 0029b5a6: sixteen cars whose probes answer "<file> is not on
    /// main"). Closes through `superseded`, naming the removing commit
    /// and its car; opens and links nothing.
    Unland {
        /// The car: its branch, or 8+ characters of its id.
        car: String,
        /// The merge main lost — the car's `merge_ref`, or its full sha
        /// (a full sha is fetched by sha when this clone never saw it).
        #[arg(long)]
        merge_ref: String,
        /// The revert main carries: the revert's car (closed merged; its
        /// `merge_ref` is read) or the revert's sha. Requires
        /// --superseded-by.
        #[arg(long, requires = "superseded_by")]
        reverted_by: Option<String>,
        /// The car that carries the reverted car's intent — open or
        /// landed, answering the same item. Requires --reverted-by.
        #[arg(long, requires = "reverted_by")]
        superseded_by: Option<String>,
        /// THIRD READING (backlog 0029b5a6): main still CARRIES the merge
        /// but a LATER landed change removed the car's code — the
        /// removing car (closed merged; its `merge_ref` is read) or the
        /// removing commit's sha. Reads, itself, that the removal is on
        /// main and descends from the merge, and that it DELETED (a move is
        /// not a deletion) more of the car's own paths than still stand; a
        /// path main lacks that it did not delete, a tie, or a car whose
        /// code mostly stands is refused (re-record its probe). Closes
        /// the car through `superseded`, NOT `disproved` (its claim was
        /// never measured false) and NOT `unlanded` (nothing rides again).
        #[arg(long, conflicts_with_all = ["reverted_by", "superseded_by"])]
        removed_by: Option<String>,
        /// Read and print, write nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum TrainAction {
    /// Prove the locomotive fit — clone owned by the running user,
    /// both remotes reachable — and exit. A sick locomotive exits 3,
    /// loud in the unit's status, instead of surfacing at departure.
    Preflight {
        /// Say what would happen without writing anywhere
        #[arg(long)]
        dry_run: bool,
    },
    /// Record evidence on open trains — the CI verdict, the merge
    /// (observed, never assumed), the deploys that carried it out.
    /// No boarding. This is the 10-minute early-warning cadence.
    Reconcile {
        /// Say what would happen without writing anywhere
        #[arg(long)]
        dry_run: bool,
    },
    /// Board this window's train without reconciling first: collect
    /// ready ship-a-change Jobs, assemble the train branch, open the
    /// one batched PR.
    Board {
        /// Say what would happen without writing anywhere
        #[arg(long)]
        dry_run: bool,
    },
    /// Reconcile open trains, then board this window's train (what
    /// the retired timers used to enter; now fired by the
    /// `train-window` cadence rule).
    Run {
        /// Say what would happen without writing anywhere
        #[arg(long)]
        dry_run: bool,
    },
    /// Walk the loading dock between departures: judge every parked
    /// car's base the way boarding does and launch the re-gates it owes
    /// on current main — assembling nothing, departing nothing — and
    /// only while no train holds the track (fired every two minutes by
    /// the `train-dock-refresh` cadence rule; design 42279fb2).
    Refresh {
        /// Say what would happen without writing anywhere
        #[arg(long)]
        dry_run: bool,
    },
    /// Cancel an open train that will not arrive: close its PR
    /// unmerged, release the boarded cars back to the dock (each one
    /// re-enters the next boarding, with the reason on its record),
    /// complete the train's `cancelled` terminal, and delete the
    /// train's own branch — never a car's.
    Cancel {
        /// The train's Job id (or a unique prefix), or its PR url
        train: String,
        /// Why — recorded on the cancelled step and every released car
        #[arg(long)]
        reason: String,
        /// Say what would happen without writing anywhere
        #[arg(long)]
        dry_run: bool,
    },
    /// The cadence loop: evaluate the cadence registry (read over
    /// the jobs API's `/api/cadence/*` door) against boss-clock time
    /// and fire the verbs the rules name, recording every firing
    /// through the same door. The supervised entry
    /// (infra/cluster/manifests/boss-conductor.yaml) — the schedule itself is
    /// protocol data (the protocol-cadence decision in docs/architecture-decisions.md).
    Cadence {
        /// Evaluate one tick and exit (operator / test entry)
        #[arg(long)]
        once: bool,
        /// Say what would fire without claiming or running anything
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum PacketAction {
    /// Measure packet conservation across the whole instance and
    /// print what it found: open vs terminal counts by kind, the age
    /// and stall profile of open packets, how many stations would
    /// present each one (zero = ORPHANED — structurally unworkable),
    /// and whether declared `job_edges` still point at Jobs that
    /// exist.
    ///
    /// Read-only and non-raising by design: it files no job, sends no
    /// message, repairs nothing, and exits 0 whatever it finds —
    /// packet-loss.md Q2 defers raising until the base rate this
    /// measures is known.
    Census {
        /// Days without step motion before a packet counts stalled.
        #[arg(long, default_value = "7", value_parser = clap::value_parser!(i64).range(1..))]
        stale_days: i64,
        /// Output as JSON (for jq / a cadence rule recording a series).
        #[arg(long)]
        json: bool,
        /// Cap on open packets evaluated. The default covers today's
        /// volume with room to spare; a truncating run says so in the
        /// output rather than sampling silently.
        #[arg(long, default_value = "2000")]
        max_open: usize,
        /// Cap on Jobs read when resolving edge references that are id
        /// PREFIXES (those need the full id universe — see the module
        /// docs). 0 skips the scan and reports those refs unknown.
        #[arg(long, default_value = "20000")]
        max_scan: usize,
        /// The jobs-api URL. Falls back to BOSS_JOBS_URL; with neither
        /// set the verb refuses rather than guess an instance —
        /// boss-gcp's 127.0.0.1:7900 is a different, older deployment.
        #[arg(long)]
        jobs_url: Option<String>,
    },
}

#[derive(Subcommand)]
enum SimAction {
    /// Replay a simulation config against the live service APIs.
    /// Shells out to the installed `boss-sim` binary.
    Replay {
        /// Path to TOML config file (required)
        #[arg(short, long)]
        config: std::path::PathBuf,

        /// Override catalog JSON path from config
        #[arg(long)]
        catalog: Option<std::path::PathBuf>,

        /// API base URL (gateway or direct service)
        #[arg(long, default_value = "http://127.0.0.1:4443")]
        api_url: String,

        /// Live mode: each simulated day posts through real write APIs
        #[arg(long, default_value_t = false)]
        live: bool,
    },
}

#[derive(Subcommand)]
enum InspectAction {
    /// List invoices, optionally filtered by status / account_id.
    Invoices {
        /// Filter by status (outstanding | paid | past-due).
        #[arg(long)]
        status: Option<String>,
        /// Filter by account_id (exact match).
        #[arg(long)]
        account_id: Option<String>,
        /// Maximum entries to show.
        #[arg(short = 'n', long, default_value = "20")]
        limit: u32,
        /// Output as JSON (for jq / scripts).
        #[arg(long)]
        json: bool,
        /// Override the gateway URL. Defaults to BOSS_GATEWAY_URL
        /// or http://127.0.0.1:4443.
        #[arg(long)]
        gateway_url: Option<String>,
    },
    /// List accounts, optionally filtered by name substring.
    Accounts {
        /// Case-insensitive substring match against account name.
        #[arg(long, value_name = "NEEDLE")]
        name: Option<String>,
        #[arg(short = 'n', long, default_value = "20")]
        limit: u32,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        gateway_url: Option<String>,
    },
    /// List jobs, optionally filtered by status / kind / account_id.
    Jobs {
        /// Filter by status (open | closed | blocked | ...).
        #[arg(long)]
        status: Option<String>,
        /// Filter by Workflow (e.g. morning-brew, wholesale-keg-order).
        #[arg(long)]
        kind: Option<String>,
        /// Filter by account_id.
        #[arg(long)]
        account_id: Option<String>,
        #[arg(short = 'n', long, default_value = "20")]
        limit: u32,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        gateway_url: Option<String>,
    },
    /// List employees, optionally filtered by role.
    Employees {
        /// Filter by exact role code (e.g. ceo, cto, head-brewer).
        #[arg(long)]
        role: Option<String>,
        #[arg(short = 'n', long, default_value = "20")]
        limit: u32,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        gateway_url: Option<String>,
    },
}

#[derive(Subcommand)]
enum WorkflowAction {
    /// Report current claim stations and draws outside their protocol owner's subtree.
    ClaimWorklist,
    /// Check an authored workflow against the candidate platform bundle without contacting the registry.
    CheckAuthored {
        /// Workflow kind, e.g. `ship-a-change`.
        kind: String,
        /// The candidate checkout's `infra/platform` directory.
        platform_dir: std::path::PathBuf,
    },
    /// Publish a protocol version through the whole safe sequence:
    /// lint, refuse a dirty registry, create the draft and read it
    /// back, publish, then confirm what actually went live.
    Publish {
        /// Workflow kind, e.g. `ship-a-change`.
        kind: String,
        /// The spec to publish: a JSON file, a workflow bundle file
        /// (`*.toml`), a single kind file
        /// (`infra/platform/workflows/<kind>.toml`), or the bundle
        /// directory itself (infra/platform/workflows) — the `kind`
        /// row is taken from it, one definition for seed and publish.
        /// A bundle's owning team is the `[meta] tenant_id` of the
        /// `tenant.toml` around it; with none (the platform bundle, a
        /// slice in a scratch file) it is the live row's, and the
        /// live row's authoring job is kept (backlog 6645addc).
        spec: std::path::PathBuf,
        /// Lint and report without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// The publish-a-protocol packet whose passkey-stamped approve
        /// step signs this publish. The server refuses a publish over a
        /// passkey-protected live row without one (backlog a4b57aca);
        /// it reads the packet back and checks it signed these bytes.
        #[arg(long, requires = "signed_path")]
        approval: Option<String>,
        /// The tree path the approve step signed (its `spec_path`), when
        /// the spec file is a copy of it; sent with the file's bytes.
        #[arg(long, requires = "approval")]
        signed_path: Option<String>,
    },
    /// Ask the platform owner to publish one tenant protocol whose live
    /// row asks for a passkey: files a publish-a-protocol packet that
    /// carries the row's own text (backlog 6c9e0a57). Publishes nothing.
    Request {
        /// Workflow kind, e.g. `reopen-a-period`.
        kind: String,
        /// The tenant's own `seeds/workflows.toml`.
        file: std::path::PathBuf,
    },
    /// Discard a DRAFT version outright — the resolution the publish
    /// guard's "resolve that draft first" refusal names (ebd7bb70).
    /// Draft-only: an active or retired version is history and refuses.
    Discard {
        /// Workflow kind, e.g. `ship-a-change`.
        kind: String,
        /// The draft version to remove.
        version: i32,
    },
    /// Reject a draft that met traffic and lost — an experiment's
    /// candidate with packets pinned to it, which the discard refuses
    /// (backlog 50ded63d). The row is kept for those packets and is
    /// never published, so it no longer blocks `publish`. Refused while
    /// an open experiment still splits onto it, for history, and for a
    /// draft no packet ran (discard that one instead).
    Reject {
        /// Workflow kind, e.g. `agent-run`.
        kind: String,
        /// The draft version to reject.
        version: i32,
    },
}

#[derive(Subcommand)]
enum CadenceAction {
    /// Retire the active version of a cadence rule — the schedule
    /// switched off by a verb, recorded as `jobs.cadence.retired`,
    /// confirmed by reading the lineage back. A name with nothing
    /// active is refused (the door's 404).
    Retire {
        /// The rule's name, e.g. `protocol-retro-daily`.
        name: String,
    },
    /// Publish a cadence rule at the version its bundle file declares
    /// (`infra/platform/cadence/<name>.toml`, read by the seed loader
    /// — one definition for the seed and this verb). Retires the prior
    /// active row; refused (409) unless the version is above the
    /// newest of the lineage — a publish is a version bump.
    Publish {
        /// The bundle file to publish.
        file: std::path::PathBuf,
    },
}

#[derive(Subcommand)]
enum RuleAction {
    /// Show the active row and up to 50 version statuses as JSON.
    Show {
        name: String,
        /// Read history older than this version. The active row is always shown.
        #[arg(long, value_parser = clap::value_parser!(i32).range(1..))]
        before: Option<i32>,
    },
    /// Compare an authored baseline with the active rule and print a JSON report.
    ///
    /// When the active version is newer, proposed_toml carries the candidate
    /// baseline. Review it alongside the compiled fallback before applying it.
    Drift { baseline: std::path::PathBuf },
    /// File reviewed tree write-back work when an active rule is newer than
    /// its committed baseline in the current checkout.
    FileDrift { name: String },
    /// Classify a factory turn with the authorized seat-limit rule and a prior
    /// cache row (JSON on stdin, null on the first turn).
    ClassifySeatLimit {
        provider: rule::seat_limit::Provider,
        exit_code: u8,
        turn_output: std::path::PathBuf,
    },
    /// Publish an unheld rule at the version declared in its TOML file.
    Publish {
        name: String,
        file: std::path::PathBuf,
        /// Validate the authored row without publishing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Restore a published version of an unheld rule as a new version.
    Revert {
        name: String,
        /// The published version to restore.
        #[arg(long, value_name = "VERSION", value_parser = rule::positive_version)]
        to: i32,
        /// The newest version you reviewed in `boss rule show`.
        #[arg(long, value_name = "VERSION", value_parser = rule::positive_version)]
        over: i32,
        /// The reason to record on the new version. SINGLE-quote it, or use --why-file.
        #[arg(long, required_unless_present = "why_file")]
        why: Option<String>,
        /// Read the reason from this file. Exclusive with --why.
        #[arg(long, conflicts_with = "why")]
        why_file: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
enum PolicyAction {
    /// File one change-a-privilege packet: one rule or one user override,
    /// read as it stands now, with a required reason. A platform-admin
    /// person who did not file it signs it with a passkey.
    Change {
        /// rule-create, rule-edit, rule-retire, override-create or
        /// override-delete.
        #[arg(value_parser = policy::parse_op)]
        op: boss_policy_client::privilege_change::Op,
        /// The role whose rule changes.
        #[arg(long, conflicts_with = "user")]
        role: Option<String>,
        /// The one person, agent or automation whose override changes.
        #[arg(long)]
        user: Option<String>,
        /// What it is about, e.g. `pool-active`.
        #[arg(long)]
        resource: String,
        /// read, create, update, close, sign-off, delete, publish, retire.
        #[arg(long)]
        action: boss_policy_client::Action,
        /// Which rows: all, team, self, territory, `department:<name>`,
        /// or none to refuse.
        #[arg(long, value_parser = boss_policy_client::Scope::from_db_string)]
        scope: Option<boss_policy_client::Scope>,
        /// When a new override ends, RFC 3339. Left out, it does not.
        #[arg(long)]
        expires: Option<chrono::DateTime<chrono::Utc>>,
        /// A new override's id. Left out, it is made from the user, the
        /// resource and the action.
        #[arg(long)]
        id: Option<String>,
        /// Why. The signer reads it. SINGLE-quote it, or use
        /// --reason-file: backticks in double quotes are run by the shell.
        #[arg(long, conflicts_with = "reason_file")]
        reason: Option<String>,
        /// The reason, read from a file.
        #[arg(long, value_name = "PATH")]
        reason_file: Option<std::path::PathBuf>,
        /// Print what the signer would read and file nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Say whether a packet's words follow from its rows and whether the
    /// row has moved since it was filed. A read: exits nonzero if not.
    Check {
        /// The packet's id, or 8 or more characters of it.
        packet: String,
    },
}

#[derive(Subcommand)]
enum PoolAction {
    /// Publish one pool row at the version its file declares
    /// (`infra/platform/pools/<name>.toml` with `:` spelled `+`, e.g.
    /// `robots+opus.toml`, or the directory, read by
    /// the seed loader): lint through the door's `_validate`, refuse a
    /// live lineage already at or past that version, publish, then
    /// confirm by reading the lineage back.
    Publish {
        /// The pool's name, e.g. `robots:opus`.
        name: String,
        /// The pool file, or the pools directory it lives in.
        file: std::path::PathBuf,
        /// Lint and report without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Refuse unless the live lineage's newest version is exactly
        /// this one — the version an approved diff was rendered against
        /// (infra/gcp/publish-pool.sh passes the signed live version).
        #[arg(long, value_name = "VERSION")]
        over: Option<i64>,
    },
    /// File a publish-a-protocol packet asking the platform owner to
    /// approve this pool row from the website, instead of publishing it
    /// (backlog f399458f): the dry run, the diff against live, the row's
    /// bytes and their sha256 ride on the packet, and on a passkey
    /// approval the publish-pool verb publishes exactly those bytes. The
    /// file must be the row's own `<name>.toml`, its `:` spelled `+`.
    Request {
        /// The pool's name, e.g. `robots:opus`.
        name: String,
        /// The row's file, e.g. `infra/platform/pools/robots+opus.toml`.
        file: std::path::PathBuf,
    },
    /// What each pool runner of `infra/dev/build-runners.tsv` would
    /// decide now (item 2ae53ee2): the ledger's room, the account's
    /// seat-rest availability, the gates' feed and the landed policy's
    /// decision on them, one row each. A read: it starts and writes
    /// nothing, whatever a row's switch says.
    Runners {
        /// Also print what each row's runner would settle an outstanding
        /// pull under this request id on. The station serves a receipt to
        /// the account that pulled it, so run it as that account.
        #[arg(long)]
        request: Option<uuid::Uuid>,
        /// Where the runners' records live; read here, never written.
        #[arg(long, value_name = "DIR")]
        records: Option<std::path::PathBuf>,
    },
    /// Start the pool runners' records: the pull journal the pools share
    /// and one robot ledger for each row of `infra/dev/build-runners.tsv`
    /// (item 5f7fd06c). Done once. It creates only what is missing, and
    /// refuses where a missing one was lost, since a new one would forget
    /// a robot that may be running. It starts no runner.
    StartRecords {
        /// Where they live, on a volume that outlives the pod.
        #[arg(long, value_name = "DIR")]
        records: Option<std::path::PathBuf>,
    },
    /// Run one pool's runner until its row is switched off (item
    /// 5f7fd06c): each pass settles the pull outstanding or pulls one
    /// step at build and starts a robot on it, up to the robots the
    /// station reserves. Refuses a row that is not switched `on` here and
    /// on the forge's main, and any caller but the row's own account. Its
    /// robots outlive it.
    Run {
        /// The row's pool, e.g. `robots:opus`.
        pool: String,
        /// Where `boss pool start-records` started its records.
        #[arg(long, value_name = "DIR")]
        records: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
enum SessionAction {
    /// Read or set a session's working window — the hours it works, as
    /// data on its work-session packet rather than a line in its chat
    /// (backlog 37e3295c). With no window flag it prints the window;
    /// `--until`/`--hours`/`--open` set one (an extension is the same
    /// write); `--close --handoff-file` closes it and leaves the handoff
    /// on the packet. The session's prompt hook reads it back onto its
    /// context every prompt, and `boss orient` lists every open
    /// session's window.
    Window {
        /// The work-session packet (full uuid or 8+ characters). Omit it
        /// to take the newest open work-session of `--actor`.
        packet: Option<String>,
        /// Whose open session: matched as its `actor` or `opened_by`.
        /// Defaults to the actor running this.
        #[arg(long)]
        actor: Option<String>,
        /// The instant the window ends, RFC3339.
        #[arg(long)]
        until: Option<String>,
        /// The window ends this many hours from now — stored as the
        /// instant, read from the clock at write time.
        #[arg(long)]
        hours: Option<f64>,
        /// Open-ended: the session works until someone sets an end.
        #[arg(long)]
        open: bool,
        /// Close the window; needs `--handoff-file`.
        #[arg(long, requires = "handoff_file")]
        close: bool,
        /// What the closing session leaves for whoever reads next. A
        /// file, so prose keeps its backticks (2376b89e).
        #[arg(long, requires = "close")]
        handoff_file: Option<std::path::PathBuf>,
        /// Why the window is what it is — who asked, and when.
        /// Single-quote it.
        #[arg(long)]
        why: Option<String>,
    },
    /// Start an interactive agent session on the dev pod that is not
    /// running — `codex` (menu option 2, tmux `codex`) or `claude-b`
    /// (option 5, tmux `claude-b`) — through the main checkout's
    /// `infra/dev/dev-session.sh --detached`, the menu's own definition
    /// (backlog 2a2d11b2). A running session is refused, never joined;
    /// nothing is killed or typed. What it saw and did is written as
    /// `session_start_<stamp>` on the agent's newest work-session. Run
    /// it in the dev pod.
    Start {
        /// Which agent's session.
        #[arg(value_enum)]
        agent: session_start::Agent,
        /// Why it is being started — recorded on the note. SINGLE-quote
        /// it, or use --why-file.
        #[arg(long, required_unless_present = "why_file")]
        why: Option<String>,
        /// The reason, read from this file (2376b89e). Exclusive with --why.
        #[arg(long, conflicts_with = "why")]
        why_file: Option<std::path::PathBuf>,
    },
}

/// `boss job file`'s answer to the near-duplicate check (backlog
/// eaa23544; the rules are in `near_duplicate`).
#[derive(clap::Args)]
struct NotDuplicateArgs {
    /// A backlog-item in review-finding, discovery-while-working,
    /// pipeline-failure or telemetry/monitoring with an --area is
    /// REFUSED when an open item of that area already reads like its
    /// title, naming that item. Name each such item here (full id or 8+
    /// characters), with --why, to file anyway; both are recorded as
    /// `metadata.not_duplicate_of`.
    #[arg(long, value_name = "ID")]
    not_duplicate_of: Vec<String>,
    /// How this filing differs from each --not-duplicate-of item.
    #[arg(long = "why", value_name = "TEXT", conflicts_with = "why_file")]
    why_text: Option<String>,
    /// The --why text, read from this file (no shell in the path).
    #[arg(long)]
    why_file: Option<std::path::PathBuf>,
}

/// `boss job file`'s statement of who is asked (backlog 65396fb4).
#[derive(clap::Args)]
struct DeciderArgs {
    /// Who decides, recorded as `metadata.decider`: a registered person
    /// (`emp-…`) or agent (`agent-…`) other than you. An approval's
    /// decide step opens put to them, and admission REFUSES an approval
    /// that names no one, a machine, an unregistered actor or its filer.
    #[arg(long, value_name = "ID")]
    decider: Option<String>,
}

#[derive(Subcommand)]
enum JobAction {
    /// Read and qualify the full main gate for an already measured publish
    /// source. Prints JSON and exits unsuccessfully on a known failure
    /// or unavailable evidence.
    ReadPublishSourceGate {
        /// Full SHA of the measured source.
        source_sha: String,
        /// Full SHA of a different source with a known full main gate.
        #[arg(long, requires = "control_gate")]
        control_sha: Option<String>,
        /// ID of the gate that the same-door control must find.
        #[arg(long, requires = "control_sha")]
        control_gate: Option<uuid::Uuid>,
    },
    /// One packet in a stable shape: kind and protocol version, every
    /// step by slug/kind/status/holder/authority with the ready one
    /// marked, the gate receipt if it carries one, and what metadata
    /// keys exist. An ambiguous reference LISTS the matches.
    Get {
        /// Full uuid, 8+ characters of the id, or the car's branch.
        job: String,
        /// Print the raw API body instead.
        #[arg(long)]
        json: bool,
    },
    /// What is queued at a station: the station's discipline and WIP
    /// limit, its real depth next to this page's size, then one line
    /// per packet. (`boss queue` is the feedback triage board, a
    /// different thing.)
    Station {
        /// Station name, e.g. `loading-dock`, `q.platform-admin.task`.
        station: String,
        /// Print the normalized rows as JSON for a machine reader.
        #[arg(long)]
        json: bool,
    },
    /// One line per job: short id, kind, status, title.
    List {
        /// Filter by kind, e.g. `backlog-item`.
        #[arg(long)]
        kind: Option<String>,
        /// Job status to list (default open).
        #[arg(long, default_value = "open")]
        status: String,
        /// Max rows (default 50).
        #[arg(long, default_value_t = 50)]
        limit: u32,
        /// Only packets whose metadata CONTAINS this key=value (string
        /// values; repeat to require several at once). `--where
        /// branch=feat/x` is the car, not a page that may hold it.
        #[arg(long = "where", value_name = "KEY=VALUE")]
        wheres: Vec<String>,
        /// Only packets carrying this top-level metadata key, whatever
        /// its value (e.g. `--has estate_finding`). One key per run.
        #[arg(long, value_name = "KEY")]
        has: Vec<String>,
        /// Only jobs with an unassigned ready step of this exact slug.
        #[arg(long, value_name = "SLUG")]
        unassigned_ready_step: Option<String>,
    },
    /// Read a batch of oldest aged-triage candidates in one area as JSON.
    /// This read leaves every job and claim as it found it.
    AgedTriage {
        /// Exact recorded backlog area.
        #[arg(long)]
        area: String,
        /// Maximum number of candidates in this batch.
        #[arg(long, default_value_t = 40)]
        batch: usize,
        /// Skip packets swept more recently than this many days ago.
        #[arg(long, default_value_t = 30)]
        skip_days: u16,
    },
    /// Create a packet with the whole envelope defaulted — no more
    /// one-422-per-missing-field guessing. Confirms by reading the
    /// created packet back; a 201 is not proof.
    File {
        /// Workflow kind, e.g. `backlog-item`.
        #[arg(long)]
        kind: String,
        /// The packet's title.
        #[arg(long, required_unless_present = "title_file")]
        title: Option<String>,
        /// The title, read from this file — no shell between the bytes
        /// and the record (backlog 6f1e9b99). Exclusive with --title.
        #[arg(long, conflicts_with = "title")]
        title_file: Option<std::path::PathBuf>,
        /// A number 0..=1000, or a priority band's name
        /// (infra/platform/priority-bands/), which files at that band's
        /// default. The old words emergency, urgent and scheduled are
        /// refused, naming the band. Default standard.
        #[arg(long)]
        priority: Option<String>,
        /// JSON file for the packet's metadata.
        #[arg(long)]
        metadata: Option<std::path::PathBuf>,
        /// Subject id (default bosspipeline; kind is always custom).
        #[arg(long)]
        subject_id: Option<String>,
        /// Which lane this work came in through — RECORDED, not later
        /// guessed from the title's words (c5dc81a1). Required of a
        /// backlog-item; the refusal names the vocabulary. One of:
        /// user-feedback, roadmap, design-resolution, review-finding,
        /// telemetry/monitoring, pipeline-failure,
        /// discovery-while-working, post-mortem, dependency/external,
        /// scheduled.
        #[arg(long, value_name = "LANE")]
        channel: Option<String>,
        /// What produced this packet, recorded as `metadata.source`
        /// {kind, id|branch} and checked against the system of record
        /// before filing: car:<branch or id>, gate-run:<id>,
        /// agent-run:<id>, packet:<id>, review:<the reviewed car's
        /// branch or id>. REQUIRED of a backlog-item in the
        /// review-finding, discovery-while-working and pipeline-failure
        /// lanes (design 3036296f, backlog 9b473d4a).
        #[arg(long, value_name = "KIND:ID_OR_BRANCH")]
        source: Option<String>,
        /// The area it touches, recorded as `metadata.area` — a
        /// lowercase grouping key (e.g. jobs, estate, infra/forge).
        /// Registered agents filing backlog items in review-finding,
        /// discovery-while-working, pipeline-failure, or
        /// telemetry/monitoring must name an area.
        #[arg(long)]
        area: Option<String>,
        /// The class of defect this item is, recorded as
        /// `metadata.defect_class` — two or more lowercase words joined
        /// by - (e.g. probe-reads-unconverged-as-failed). When an OPEN
        /// backlog-item already names the class, the filing is APPENDED
        /// to that item's follow_up_log instead of filed (backlog
        /// f4b0ad41, rule 2). REQUIRED of a backlog-item in the
        /// review-finding and discovery-while-working lanes, and of a
        /// registered agent in pipeline-failure or telemetry/monitoring.
        /// List open classes with `boss job list --kind backlog-item --has
        /// defect_class`.
        #[arg(long, value_name = "CLASS")]
        defect_class: Option<String>,
        /// Boxed: three more fields here pushed this variant past
        /// clippy's large_enum_variant bound.
        #[command(flatten)]
        not_duplicate: Box<NotDuplicateArgs>,
        /// Boxed for the same bound as `not_duplicate`.
        #[command(flatten)]
        asked_of: Box<DeciderArgs>,
    },
    /// Merge keys into a packet's metadata (null removes a key), then
    /// read it back and FAIL unless every key actually took — a 204
    /// here can be a silent no-op, and has been twice.
    ///
    /// A value over 64 KiB is kept whole in the file store, attached to
    /// the packet and read back, and the packet carries its verified
    /// {"$evidence": …} reference instead, so a single value over 64 KiB
    /// no longer counts against the packet's event budget (backlog
    /// 4f8783fb); values of 64 KiB or less stay inline and still do. If
    /// it cannot be stored and read back, nothing is patched, and the
    /// refusal names every original already stored. Bytes the store
    /// already holds for another packet cannot be attached to this one
    /// too (one attachment per stored object), so they stay inline, and
    /// the verb says so by key.
    Patch {
        /// Full uuid, 8+ characters of the id, or the car's branch.
        job: String,
        /// JSON object file: key -> value, null to remove.
        patch: std::path::PathBuf,
    },
    /// ONE-SHOT: map each open backlog-item's ad-hoc provenance keys
    /// (source_car, source_packet, found_by) to the structured
    /// `metadata.source` `boss job file --source` records, each
    /// reference checked against the system of record — so the
    /// receiving yard groups what was filed before the door recorded
    /// it (design 3036296f, backlog 9b473d4a). A DRY RUN unless
    /// `--apply`; what cannot be mapped is named and left unrecorded.
    BackfillSource {
        /// Write the maps (one metadata PATCH per item, read back).
        #[arg(long)]
        apply: bool,
    },
    /// Move a packet to another version of its protocol (design
    /// 7cf202a9): steps not yet completed re-read the target's text,
    /// steps it inserts are created, completed steps keep what they ran
    /// under, and the move is recorded on the packet (`repins`) and in
    /// the log (`jobs.job.repinned`). Prints the plan first; refused
    /// unless you may publish a protocol version. Never automatic.
    ///
    /// `--cohort <kind>@<versions>` judges every OPEN packet of that
    /// kind pinned to those versions with the same per-packet verdict,
    /// moves only the clean ones through the same per-packet move, and
    /// prints the counts and every refused packet with its reasons
    /// (backlog 56b81861).
    Convert {
        /// Full uuid, 8+ characters of the id, or the car's branch.
        #[arg(required_unless_present = "cohort", conflicts_with = "cohort")]
        job: Option<String>,
        /// A cohort in place of one packet: `<kind>@<versions>`, e.g.
        /// `backlog-item@v16-v18` or `backlog-item@16,17` — every open
        /// packet of the kind pinned to one of those versions.
        #[arg(long, value_name = "KIND@VERSIONS")]
        cohort: Option<String>,
        /// Target version, `3` or `v3` (default: the active version).
        #[arg(long, value_name = "VERSION")]
        to: Option<String>,
        /// Print the verdict and the plan; write nothing. A read, so it
        /// can be run across a cohort before anyone moves a packet.
        #[arg(long)]
        dry_run: bool,
        /// With --cohort: move at most N clean packets this run; the
        /// rest stay, and the same command run again resumes.
        #[arg(long, value_name = "N", requires = "cohort")]
        limit: Option<usize>,
    },
    /// Move a packet's large metadata values to the file store, keeping
    /// every original (backlog 4f8783fb): each is stored, read back and
    /// hashed, then one write swaps it for its verified reference, and
    /// every reference on the packet is verified and pinned. Largest
    /// first until the packet is under half the event bound, and only
    /// values whose key carries a date or an id: a fixed name moves when
    /// --key names it, and a key something reads in place never does.
    /// Refused on a packet already under it. Safe to run again.
    Externalise {
        /// Full uuid, 8+ characters of the id, or the car's branch.
        job: String,
        /// Move exactly this key, whatever is left (repeatable).
        #[arg(long = "key", value_name = "KEY")]
        keys: Vec<String>,
        /// Print what would move and what the packet would weigh; store
        /// and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Move a packet's priority, with a reason, on the record (backlog
    /// eb26059d): one narrow write (`PUT /api/jobs/{id}/priority`) that
    /// sets the field and appends from/to/by/why/at to the packet's
    /// `priority_changes` — never a whole-body PUT. Refused on a closed
    /// packet; confirmed by reading it back.
    Priority {
        /// Full uuid, 8+ characters of the id, or the car's branch.
        job: String,
        /// A number 0..=1000, or a priority band's name
        /// (infra/platform/priority-bands/), which sets that band's
        /// default. The old words emergency, urgent and scheduled are
        /// refused, naming the band.
        priority: String,
        /// Why it moves — recorded beside who moved it. Single-quote it.
        #[arg(long, required_unless_present = "why_file")]
        why: Option<String>,
        /// The reason, read from this file — no shell between the bytes
        /// and the record (2376b89e). Exclusive with --why.
        #[arg(long, conflicts_with = "why")]
        why_file: Option<std::path::PathBuf>,
    },
    /// File the packet of an unguarded clock rule before its scheduled firing.
    /// Uses the active dispatcher rule and records `opened_early` with the
    /// rule, version and reason. Guarded rules, event rules and arguments
    /// computed per firing are refused.
    Early {
        /// The unguarded clock rule's name.
        rule: String,
        /// Why it cannot wait for the clock — recorded on the packet.
        /// Single-quote it.
        #[arg(long, required_unless_present = "why_file")]
        why: Option<String>,
        /// The reason, read from this file — no shell between the bytes
        /// and the record (2376b89e). Exclusive with --why.
        #[arg(long, conflicts_with = "why")]
        why_file: Option<std::path::PathBuf>,
    },
    /// Write the `outcome` a CLOSED packet lost, re-derived from its
    /// completed declared terminal under the version it is pinned to —
    /// never typed, and never over a recorded one (228c9a7d: a racing
    /// catch-all close erased car 6b23d135's `disproved`). Confirmed by
    /// reading it back.
    Outcome {
        /// Full uuid, 8+ characters of the id, or the car's branch.
        job: String,
        /// Print what it would write; write nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum ScriptAction {
    /// List registered scripts
    List {
        /// Filter by category (scraper, monitor, health-check, maintenance)
        #[arg(long)]
        category: Option<String>,
    },
    /// Show details for a script
    Info {
        /// Script ID (e.g., fda-510k-scraper)
        id: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .compact()
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::RunLines { run } => run_lines::run(run).await,
        Commands::DevControlContract => {
            println!("{}", door_env::DEV_CONTROL_CONTRACT.trim());
            Ok(())
        }
        Commands::Launch(cmd) => launch::dispatch(cmd).await,
        Commands::Roster(cmd) => roster::dispatch(cmd).await,
        Commands::Browser(cmd) => browser_observation::dispatch(cmd).await,
        Commands::Doctor => doctor::run_install().await,
        Commands::Emit { kind, payload } => cmd_emit(kind, payload).await,
        Commands::Upgrade => upgrade::run().await,
        Commands::Script { action } => match action {
            ScriptAction::List { category } => script::list(category.as_deref()).await,
            ScriptAction::Info { id } => script::info(&id).await,
        },
        Commands::Inspect { action } => match action {
            InspectAction::Invoices {
                status,
                account_id,
                limit,
                json,
                gateway_url,
            } => {
                let gw = inspect::resolve_gateway_url(gateway_url.as_deref());
                inspect::invoices(status.as_deref(), account_id.as_deref(), limit, json, &gw).await
            }
            InspectAction::Accounts {
                name,
                limit,
                json,
                gateway_url,
            } => {
                let gw = inspect::resolve_gateway_url(gateway_url.as_deref());
                inspect::accounts(name.as_deref(), limit, json, &gw).await
            }
            InspectAction::Jobs {
                status,
                kind,
                account_id,
                limit,
                json,
                gateway_url,
            } => {
                let gw = inspect::resolve_gateway_url(gateway_url.as_deref());
                inspect::jobs(
                    status.as_deref(),
                    kind.as_deref(),
                    account_id.as_deref(),
                    limit,
                    json,
                    &gw,
                )
                .await
            }
            InspectAction::Employees {
                role,
                limit,
                json,
                gateway_url,
            } => {
                let gw = inspect::resolve_gateway_url(gateway_url.as_deref());
                inspect::employees(role.as_deref(), limit, json, &gw).await
            }
        },
        Commands::Train { action } => {
            // The cadence loop reads boss-clock time itself (via
            // ClockClient) — it never takes a wallclock argument.
            if let TrainAction::Cadence { once, dry_run } = action {
                return cadence::run(once, dry_run).await;
            }
            let (phase, dry) = match action {
                TrainAction::Preflight { dry_run } => (train::Phase::Preflight, dry_run),
                TrainAction::Reconcile { dry_run } => (train::Phase::Reconcile, dry_run),
                TrainAction::Board { dry_run } => (train::Phase::Board, dry_run),
                TrainAction::Run { dry_run } => (train::Phase::Run, dry_run),
                TrainAction::Refresh { dry_run } => (train::Phase::Refresh, dry_run),
                TrainAction::Cancel {
                    train,
                    reason,
                    dry_run,
                } => (
                    train::Phase::Cancel {
                        handle: train,
                        reason,
                    },
                    dry_run,
                ),
                TrainAction::Cadence { .. } => unreachable!("handled above"),
            };
            // Wall-clock at the CLI boundary: the train window IS the
            // operator's now (the verb entry a person or the cadence
            // loop fires), and nothing here stamps audit_log directly
            // — jobs-api does that on the far side of the HTTP calls.
            train::run(phase, dry, chrono::Utc::now()).await
        }
        Commands::Park {
            branch,
            summary,
            excludes,
            test,
            verified,
            park_file,
            backlog_item,
            dry_run,
        } => {
            let prose = match park_file {
                Some(path) => prose::park_file(&path)?,
                None => prose::ParkProse {
                    summary,
                    excludes,
                    test,
                    verified,
                    ..Default::default()
                },
            };
            park::run(&branch, prose, backlog_item, dry_run, chrono::Utc::now()).await
        }
        Commands::Car { action } => match action {
            CarAction::Open {
                branch,
                summary,
                excludes,
                backlog_item,
                partial_item,
                no_item,
                dry_run,
            } => {
                car::open(
                    &branch,
                    &summary,
                    &excludes,
                    car::ItemAnswer {
                        backlog_item,
                        partial_item,
                        no_item,
                    },
                    dry_run,
                    chrono::Utc::now(),
                )
                .await
            }
            CarAction::WaitsOn {
                car: given,
                on,
                seen,
                owner,
                max_wait_hours,
                next_check_at,
                event_closes,
                event_title,
                clear,
                dry_run,
            } => {
                let fields = car::WaitsOnFields {
                    on,
                    seen,
                    owner,
                    max_wait_hours,
                    next_check_at,
                    clean_window: None,
                    event: event_closes.map(|closes| car::WaitEventFields {
                        closes,
                        title: event_title,
                    }),
                };
                car::waits_on(&given, &fields, clear, dry_run).await
            }
            CarAction::EditorFromGate {
                car: given,
                dry_run,
            } => car::editor_from_gate(&given, dry_run).await,
            CarAction::Retire {
                car: given,
                carried_by,
                superseded_by,
                rejected_by_review,
                decision,
                reason,
                reason_file,
                other_item_why,
                other_item_why_file,
                accept_replay,
                accept_net_diff,
                dry_run,
            } => {
                let other_item_why = crate::prose::opt_text_or_file(
                    "--other-item-why",
                    "--other-item-why-file",
                    other_item_why,
                    other_item_why_file.as_deref(),
                )?;
                let reason = crate::prose::opt_text_or_file(
                    "--reason",
                    "--reason-file",
                    reason,
                    reason_file.as_deref(),
                )?;
                let rejected = match (rejected_by_review.as_deref(), decision.as_deref()) {
                    (Some(review), Some(decision)) => Some(car_retire::Rejected {
                        review,
                        decision,
                        reason: reason.as_deref().ok_or_else(|| {
                            anyhow::anyhow!(
                                "--rejected-by-review needs --reason (or --reason-file): a \
                                 withdrawal records why"
                            )
                        })?,
                    }),
                    _ => None,
                };
                car_retire::retire(
                    &given,
                    carried_by.as_deref(),
                    superseded_by.as_deref(),
                    rejected,
                    other_item_why.as_deref(),
                    accept_replay,
                    accept_net_diff,
                    dry_run,
                )
                .await
            }
            CarAction::Fold {
                car: given,
                into,
                accept_replay,
                undo,
                stranded,
                why,
                why_file,
                dry_run,
            } => match (into, undo) {
                (Some(into), false) => car_fold::fold(&given, &into, accept_replay, dry_run).await,
                (None, true) => {
                    let why = prose::text_or_file("--why", "--why-file", why, why_file.as_deref())?;
                    match stranded {
                        Some(carrier) => {
                            car_fold::undo_stranded(&given, &carrier, &why, dry_run).await
                        }
                        None => car_fold::undo(&given, &why, dry_run).await,
                    }
                }
                _ => anyhow::bail!("name exactly one of --into <carrier> or --undo --why <reason>"),
            },
            CarAction::Unland {
                car: given,
                merge_ref,
                reverted_by,
                superseded_by,
                removed_by,
                dry_run,
            } => {
                car_unland::unland(
                    &given,
                    &merge_ref,
                    reverted_by.as_deref(),
                    superseded_by.as_deref(),
                    removed_by.as_deref(),
                    dry_run,
                    chrono::Utc::now(),
                )
                .await
            }
        },
        Commands::Workflow { action } => match action {
            WorkflowAction::ClaimWorklist => workflow_claim_worklist::run().await,
            WorkflowAction::CheckAuthored { kind, platform_dir } => {
                workflow::check_authored(&kind, &platform_dir)
            }
            WorkflowAction::Publish {
                kind,
                spec,
                dry_run,
                approval,
                signed_path,
            } => workflow::publish(&kind, &spec, dry_run, approval.zip(signed_path)).await,
            WorkflowAction::Request { kind, file } => workflow_request::request(&kind, &file).await,
            WorkflowAction::Discard { kind, version } => workflow::discard(&kind, version).await,
            WorkflowAction::Reject { kind, version } => workflow::reject(&kind, version).await,
        },
        Commands::Ops {
            host,
            verb,
            args,
            wait,
            dry_run,
        } => ops_request::run(host, verb, args, wait, dry_run).await,
        Commands::OpsCheckAuthored { verbs_dir } => ops_request::check_authored(verbs_dir).await,
        Commands::Reach { ip, port } => reach::run(&ip, &port),
        Commands::ProbeDoorCheck => std::process::exit(probe_door_check::run()),
        Commands::Cadence { action } => match action {
            CadenceAction::Retire { name } => cadence::retire(&name).await,
            CadenceAction::Publish { file } => cadence::publish(&file).await,
        },
        Commands::Policy { action } => match action {
            PolicyAction::Change {
                op,
                role,
                user,
                resource,
                action,
                scope,
                expires,
                id,
                reason,
                reason_file,
                dry_run,
            } => {
                let reason = prose::text_or_file(
                    "--reason",
                    "--reason-file",
                    reason,
                    reason_file.as_deref(),
                )?;
                policy::change(policy::Asked {
                    op,
                    role,
                    user,
                    resource,
                    action,
                    scope,
                    expires,
                    id,
                    reason,
                    dry_run,
                })
                .await
            }
            PolicyAction::Check { packet } => policy::check(&packet).await,
        },
        Commands::Pool { action } => match action {
            PoolAction::Publish {
                name,
                file,
                dry_run,
                over,
            } => pool::publish(&name, &file, dry_run, over).await,
            PoolAction::Request { name, file } => pool::request(&name, &file).await,
            PoolAction::Runners { request, records } => {
                pool_runners::runners(request, records).await
            }
            PoolAction::StartRecords { records } => pool_run::start_records(records),
            PoolAction::Run { pool, records } => pool_run::run(&pool, records).await,
        },
        Commands::Rule { action } => match action {
            RuleAction::Show { name, before } => rule::show(&name, before).await,
            RuleAction::Drift { baseline } => rule::drift::run(&baseline).await,
            RuleAction::FileDrift { name } => rule::drift::file_drift(&name).await,
            RuleAction::ClassifySeatLimit {
                provider,
                exit_code,
                turn_output,
            } => rule::seat_limit::classify(provider, exit_code, &turn_output).await,
            RuleAction::Publish {
                name,
                file,
                dry_run,
            } => rule::publish(&name, &file, dry_run).await,
            RuleAction::Revert {
                name,
                to,
                over,
                why,
                why_file,
            } => rule::revert(&name, to, over, why, why_file.as_deref()).await,
        },
        Commands::Job { action } => match action {
            JobAction::ReadPublishSourceGate {
                source_sha,
                control_sha,
                control_gate,
            } => {
                job::read_publish_source_gate(&source_sha, control_sha.as_deref().zip(control_gate))
                    .await
            }
            JobAction::Get { job, json } => job::get(&job, json).await,
            JobAction::Station { station, json } => job::station(&station, json).await,
            JobAction::List {
                kind,
                status,
                limit,
                wheres,
                has,
                unassigned_ready_step,
            } => job::list(kind, status, limit, wheres, has, unassigned_ready_step).await,
            JobAction::AgedTriage {
                area,
                batch,
                skip_days,
            } => job_aged_triage::run(&area, batch, skip_days).await,
            JobAction::File {
                kind,
                title,
                title_file,
                priority,
                metadata,
                subject_id,
                channel,
                source,
                area,
                defect_class,
                not_duplicate,
                asked_of,
            } => {
                let NotDuplicateArgs {
                    not_duplicate_of,
                    why_text,
                    why_file,
                } = *not_duplicate;
                let DeciderArgs { decider } = *asked_of;
                let title = crate::prose::text_or_file(
                    "--title",
                    "--title-file",
                    title,
                    title_file.as_deref(),
                )?;
                let why = crate::prose::opt_text_or_file(
                    "--why",
                    "--why-file",
                    why_text,
                    why_file.as_deref(),
                )?;
                job::file(
                    &kind,
                    &title,
                    priority,
                    metadata,
                    subject_id,
                    channel,
                    decider,
                    job::Origin {
                        source,
                        area,
                        defect_class,
                        not_duplicate: crate::near_duplicate::Waiver {
                            ids: not_duplicate_of,
                            why,
                        },
                    },
                )
                .await
            }
            JobAction::Patch { job, patch } => job::patch(&job, &patch).await,
            JobAction::BackfillSource { apply } => source_backfill::run(apply).await,
            JobAction::Convert {
                job,
                cohort,
                to,
                dry_run,
                limit,
            } => match (job, cohort) {
                (_, Some(cohort)) => {
                    convert_cohort::run(&cohort, to.as_deref(), dry_run, limit).await
                }
                (Some(job), None) => job::convert(&job, to.as_deref(), dry_run).await,
                (None, None) => anyhow::bail!("give a packet, or --cohort <kind>@<versions>"),
            },
            JobAction::Outcome { job, dry_run } => job::outcome(&job, dry_run).await,
            JobAction::Early {
                rule,
                why,
                why_file,
            } => {
                let why =
                    crate::prose::text_or_file("--why", "--why-file", why, why_file.as_deref())?;
                file_early::run(&rule, &why).await
            }
            JobAction::Externalise { job, keys, dry_run } => {
                job_externalise::run(&job, &keys, dry_run).await
            }
            JobAction::Priority {
                job,
                priority,
                why,
                why_file,
            } => {
                let why =
                    crate::prose::text_or_file("--why", "--why-file", why, why_file.as_deref())?;
                job::priority(&job, &priority, &why).await
            }
        },
        Commands::Session {
            action:
                SessionAction::Window {
                    packet,
                    actor,
                    until,
                    hours,
                    open,
                    close: _,
                    handoff_file,
                    why,
                },
        } => {
            session_window::run(session_window::Args {
                packet,
                actor,
                until,
                hours,
                open,
                handoff_file,
                why,
            })
            .await
        }
        Commands::Session {
            action:
                SessionAction::Start {
                    agent,
                    why,
                    why_file,
                },
        } => {
            let why = crate::prose::text_or_file("--why", "--why-file", why, why_file.as_deref())?;
            session_start::run(agent, why.trim()).await
        }
        Commands::Orient { all } => orient::run(all).await,
        Commands::Brief {
            packet,
            profile,
            step,
        } => brief::run(packet, profile, step).await,
        Commands::Dispatch {
            replay_launch: true,
            packet,
            ..
        } => {
            launch_cluster::recover_recorded(
                packet.expect("clap requires the original full run UUID"),
                true,
            )
            .await
        }
        Commands::Dispatch {
            recover_launch: true,
            packet,
            ..
        } => {
            launch_cluster::recover_recorded(
                packet.expect("clap requires the original full run UUID"),
                false,
            )
            .await
        }
        Commands::Dispatch {
            started: true,
            packet,
            local_root,
            car_file,
            ..
        } => {
            dispatch_started::started(
                packet.expect("clap requires an exact run"),
                local_root,
                car_file,
                chrono::Utc::now(),
            )
            .await
        }
        Commands::Dispatch {
            original: Some(which),
            packet,
            ..
        } => start_inputs::original(packet, which).await,
        Commands::Dispatch {
            from_hook: true,
            packet,
            ..
        } => dispatch_hook::run(packet.unwrap_or_default()).await,
        Commands::Station {
            action:
                StationAction::Pull {
                    station,
                    model,
                    budget,
                    effort,
                },
        } => no_room_exits(dispatch::next(station, None, model, budget, effort).await),
        Commands::Station {
            action: StationAction::Pending { reconcile: false },
        } => station_pull::show_pending(chrono::Utc::now).await,
        Commands::Station {
            action: StationAction::Pending { reconcile: true },
        } => station_pull::reconcile_pending().await,
        Commands::Station {
            action:
                StationAction::Publish {
                    name,
                    feed_limit,
                    no_feed_limit,
                    discipline,
                    over,
                    dry_run,
                },
        } => {
            let change = station_publish::Change {
                feed_limit: no_feed_limit.then_some(None).or(feed_limit.map(Some)),
                discipline,
            };
            station_publish::publish(&name, change, over, dry_run).await
        }
        Commands::Station {
            action: StationAction::Route { file, dry_run },
        } => station_route::publish(&file, dry_run).await,
        Commands::Station {
            action:
                StationAction::Revert {
                    name,
                    to,
                    over,
                    dry_run,
                },
        } => station_publish::revert(&name, to, over, dry_run).await,
        Commands::Dispatch {
            next: true,
            station,
            request,
            wait,
            model,
            budget,
            effort,
            ..
        } => {
            let pull = || {
                dispatch::next(
                    station.clone(),
                    request,
                    model.clone(),
                    budget,
                    effort.clone(),
                )
            };
            no_room_exits(match wait {
                true => dispatch_wait::waiting(pull, dispatch::read_room).await,
                false => pull().await,
            })
        }
        Commands::Dispatch {
            from_hook: false,
            packet,
            step,
            resume_recovery,
            model,
            budget,
            effort,
            report,
            summary,
            summary_file,
            spend_usd,
            tokens,
            transcript,
            ending,
            force,
            force_standard,
            why,
            why_file,
            qualify,
            launch,
            launch_dir,
            launch_minutes,
            wait,
            ..
        } => {
            let packet = packet.expect("clap requires a packet without --next");
            if report {
                let dispatch_evidence::Ending {
                    tenant_check_file,
                    tenant_branch,
                    tenant_sha,
                    evidence_only,
                } = ending;
                // Read at the boundary, whole: the receipt is the check's
                // own output, and a file is how it arrives uncopied-by-hand.
                let tenant = match tenant_check_file {
                    Some(path) => Some(dispatch::TenantReceipt {
                        check: anyhow::Context::with_context(
                            std::fs::read_to_string(&path),
                            || format!("reading the tenant check receipt {}", path.display()),
                        )?,
                        branch: tenant_branch.unwrap_or_default(),
                        sha: tenant_sha.unwrap_or_default(),
                    }),
                    None => None,
                };
                dispatch::report(
                    packet,
                    crate::prose::text_or_file(
                        "--summary",
                        "--summary-file",
                        summary,
                        summary_file.as_deref(),
                    )?,
                    spend_usd,
                    tokens,
                    transcript,
                    tenant,
                    evidence_only,
                    chrono::Utc::now(),
                )
                .await
            } else {
                let launch = match (launch, launch_dir) {
                    (true, Some(dir)) => {
                        if launch_minutes == 0 {
                            anyhow::bail!("--launch-minutes must be at least 1");
                        }
                        Some(dispatch_launch::Request {
                            dir,
                            bound: std::time::Duration::from_secs(launch_minutes * 60),
                            search_path: std::env::var_os("PATH"),
                            grace: dispatch_launch::GRACE,
                            heed_stops: true,
                        })
                    }
                    _ => None,
                };
                // The why is required with the flag and read through the
                // one prose door, so an empty or shell-eaten reason is
                // refused before anything is read (backlog 90bff1f3).
                let force_standard = match force_standard {
                    true => Some(crate::prose::text_or_file(
                        "--why",
                        "--why-file",
                        why,
                        why_file.as_deref(),
                    )?),
                    false => None,
                };
                let named = || {
                    dispatch::run(
                        packet.clone(),
                        step.clone(),
                        model.clone(),
                        budget,
                        effort.clone(),
                        force,
                        force_standard.clone(),
                        launch.clone(),
                        resume_recovery,
                        qualify,
                    )
                };
                no_room_exits(match wait {
                    true => dispatch_wait::waiting(named, dispatch::read_room).await,
                    false => named().await,
                })
            }
        }
        Commands::Channels {
            delivery_times,
            compiler_inputs,
            compiler_artifacts,
            compatible_source,
            delivery_evidence,
            publication_head,
            root_tree_reader,
            repository,
            backfill_tiers,
            tiers,
            core_changes,
            stages,
            executor_share,
            since,
            until,
        } => {
            if let Some(head) = compatible_source {
                cli_inputs::run_compatible(
                    &head,
                    repository.as_deref(),
                    root_tree_reader.as_deref(),
                )
                .await
            } else if let Some(messages) = compiler_inputs {
                cli_inputs::run(
                    &messages,
                    compiler_artifacts
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("compiler artifacts required"))?,
                    repository.as_deref(),
                )
                .await
            } else if delivery_times {
                delivery_timing::run().await
            } else if let Some(plan) = delivery_evidence {
                delivery_plan::run(
                    &plan,
                    repository.as_deref(),
                    publication_head
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("publication head required"))?,
                    root_tree_reader.as_deref(),
                )
                .await
            } else if core_changes {
                core_changes::run(since, until, chrono::Utc::now())
            } else if stages {
                stage_timing::run(since, until, chrono::Utc::now()).await
            } else if executor_share {
                executor_share::run(boss_clock_client::wall_now()).await
            } else if backfill_tiers {
                channels::backfill_tiers(since).await
            } else if tiers {
                channels::tiers(since, until, chrono::Utc::now()).await
            } else {
                channels::run(since, until, chrono::Utc::now()).await
            }
        }
        Commands::Design {
            action:
                Some(DesignAction::Revise {
                    design,
                    markdown_file,
                    why,
                    why_file,
                }),
            ..
        } => design::revise_run(design, markdown_file, why, why_file).await,
        Commands::Design {
            action: None,
            title,
            markdown,
            markdown_file,
            questions,
            no_questions,
            doc_path,
            answers,
            exhibits,
            binds,
            replaces,
        } => {
            design::run(
                title.ok_or_else(|| anyhow::anyhow!("a design to file needs its title"))?,
                markdown,
                markdown_file,
                questions,
                no_questions,
                doc_path,
                answers,
                exhibits,
                binds,
                replaces,
            )
            .await
        }

        Commands::Rerail {
            car,
            finish,
            worktree,
            dry_run,
        } => {
            rerail::run(
                &car,
                finish,
                worktree.as_deref(),
                dry_run,
                chrono::Utc::now(),
            )
            .await
        }
        Commands::ObserveProof { contract } => proof_observation::run(&contract),
        Commands::Prove {
            car,
            probe,
            expect,
            record_probe,
            exit_only,
            verified,
            verified_file,
            method,
            method_file,
            recheck,
            replace,
            dry_run,
            from_car,
            unattended,
            probe_anyway,
            disproved,
            superseded_by,
            sweep,
            since,
        } => {
            if sweep {
                return prove_sweep::run(since).await;
            }
            // clap requires the car unless --sweep, which returned above.
            let car = car.unwrap_or_default();
            if unattended {
                return prove::run_unattended(&car, chrono::Utc::now()).await;
            }
            let verified = crate::prose::opt_text_or_file(
                "--verified",
                "--verified-file",
                verified,
                verified_file.as_deref(),
            )?;
            if record_probe {
                return prove::record_probe(
                    &car,
                    probe.as_deref().unwrap_or_default(),
                    expect.as_deref().unwrap_or_default(),
                    verified.as_deref().unwrap_or_default(),
                    dry_run,
                    chrono::Utc::now(),
                )
                .await;
            }
            if disproved {
                return disprove::run(
                    &car,
                    probe,
                    expect,
                    from_car,
                    verified,
                    superseded_by.as_deref().unwrap_or_default(),
                    dry_run,
                    probe_anyway,
                    chrono::Utc::now(),
                )
                .await;
            }
            let method = crate::prose::opt_text_or_file(
                "--method",
                "--method-file",
                method,
                method_file.as_deref(),
            )?;
            prove::run(
                &car,
                probe,
                expect,
                exit_only,
                verified,
                method,
                recheck,
                replace,
                dry_run,
                from_car,
                probe_anyway,
                chrono::Utc::now(),
            )
            .await
        }
        Commands::Publish {
            branch,
            remote,
            dry_run,
        } => publish::run(&branch, &remote, dry_run).await,
        Commands::PublishRequests {
            clone,
            remote,
            dry_run,
        } => {
            // Wall-clock at the CLI boundary: the completion stamp this
            // verb writes derives from the operator's now.
            publish_requests::run(&clone, &remote, dry_run, chrono::Utc::now()).await
        }
        Commands::Gate {
            abort_hung: Some(packet),
            pod,
            binary,
            reason,
            reason_file,
            dry_run,
            ..
        } => {
            let reason = crate::prose::opt_text_or_file(
                "--reason",
                "--reason-file",
                reason,
                reason_file.as_deref(),
            )?;
            gate::abort_hung(
                &packet,
                pod.as_deref().context("--abort-hung requires --pod")?,
                binary
                    .as_deref()
                    .context("--abort-hung requires --binary")?,
                reason
                    .as_deref()
                    .context("--abort-hung requires --reason or --reason-file")?,
                dry_run,
                chrono::Utc::now,
            )
            .await
        }
        Commands::Gate {
            withdraw: Some(packet),
            reason,
            reason_file,
            namespace,
            dry_run,
            ..
        } => {
            let reason = crate::prose::opt_text_or_file(
                "--reason",
                "--reason-file",
                reason,
                reason_file.as_deref(),
            )?;
            gate::withdraw(&packet, reason, &namespace, dry_run, chrono::Utc::now()).await
        }
        Commands::Gate {
            retire: Some(packet),
            superseded_by,
            green_anyway,
            dry_run,
            ..
        } => {
            // clap requires --superseded-by beside --retire.
            let by = superseded_by.ok_or_else(|| {
                anyhow::anyhow!("boss gate --retire: --superseded-by <landed> is required")
            })?;
            gate_retire::retire(&packet, &by, green_anyway.as_deref(), dry_run).await
        }
        Commands::Gate {
            branch,
            expected_head,
            abort_hung: _,
            pod: _,
            binary: _,
            withdraw: _,
            retire: _,
            superseded_by: _,
            green_anyway: _,
            reason: _,
            reason_file: _,
            mode,
            manifest,
            namespace,
            wait,
            submit,
            ask,
            dry_run,
            park_summary,
            park_excludes,
            park_test,
            park_verified,
            park_backlog_item,
            park_partial_item,
            park_item_waits,
            park_no_item,
            park_design,
            park_after,
            park_also_answers,
            park_bundle_leaves,
            park_probe,
            park_probe_file,
            park_expect,
            park_expect_file,
            park_proof_event,
            park_waits_on,
            park_waits_on_seen,
            park_waits_on_owner,
            park_waits_on_max_wait_hours,
            park_file,
            force_regate,
            stale_base_anyway,
            rebase,
            hold,
            despite_hold,
            trial,
            arm,
            measurement_only,
        } => {
            // clap requires each of --trial and --arm beside the other.
            let trial = match (trial, arm) {
                (Some(trial), Some(arm)) => Some(gate::trial_arm::TrialArm::parse(&trial, &arm)?),
                _ => None,
            };
            // clap holds --park-file exclusive with every flag it
            // carries, so at most one side of each `or` is present.
            let from_file = park_file
                .as_deref()
                .map(crate::prose::park_file)
                .transpose()?
                .unwrap_or_default();
            let park = gate::ParkIntent {
                summary: park_summary.or(from_file.summary),
                excludes: park_excludes.or(from_file.excludes),
                test: park_test.or(from_file.test),
                verified: park_verified.or(from_file.verified),
                backlog_item: park_backlog_item,
                partial_item: park_partial_item,
                item_waits: park_item_waits,
                no_item: park_no_item,
                design: park_design,
                boards_after: park_after,
                also_answers: park_also_answers,
                bundle_leaves: park_bundle_leaves,
                probe: crate::prose::opt_text_or_file(
                    "--park-probe",
                    "--park-probe-file",
                    park_probe,
                    park_probe_file.as_deref(),
                )?
                .or(from_file.probe),
                expect: crate::prose::opt_text_or_file(
                    "--park-expect",
                    "--park-expect-file",
                    park_expect,
                    park_expect_file.as_deref(),
                )?
                .or(from_file.expect),
                proof_event: park_proof_event.or(from_file.proof_event),
                waits_on: from_file.waits_on.unwrap_or(car::WaitsOnFields {
                    on: park_waits_on,
                    seen: park_waits_on_seen,
                    owner: park_waits_on_owner,
                    max_wait_hours: park_waits_on_max_wait_hours,
                    next_check_at: None,
                    clean_window: None,
                    event: None,
                }),
            };
            // clap requires the branch unless --withdraw is present, and
            // that arm is matched above.
            let branch =
                branch.ok_or_else(|| anyhow::anyhow!("boss gate: a branch to gate is required"))?;
            let gated = gate::run(
                &branch,
                mode,
                manifest,
                &namespace,
                wait,
                submit,
                dry_run,
                park,
                force_regate,
                stale_base_anyway,
                rebase,
                hold,
                despite_hold,
                // Wall-clock at the CLI boundary, minted once: the queue's
                // ordering key and its heartbeat are real elapsed time on
                // a real build node, not a business date. The waiting loop
                // carries this forward with monotonic elapsed time rather
                // than reading the clock again.
                chrono::Utc::now(),
                trial,
                expected_head.as_deref(),
                measurement_only.as_deref(),
                ask,
            )
            .await;
            // A wait that lost the record judged nothing, so it does not
            // exit as a red gate does (backlog 22c142af).
            if let Err(error) = &gated
                && let Some(code) = gate::lost_contact_exit(error)
            {
                eprintln!("Error: {error:#}");
                std::process::exit(code);
            }
            gated
        }
        Commands::Queue { column } => queue::run(&column).await,
        Commands::Packet { action } => match action {
            PacketAction::Census {
                stale_days,
                json,
                max_open,
                max_scan,
                jobs_url,
            } => {
                // Wall-clock at the CLI boundary: the census's `now`
                // IS the operator's now, and it stamps nothing — every
                // call it makes is a GET.
                census::run(
                    census::Options {
                        stale_days,
                        json,
                        max_open,
                        max_scan,
                        jobs_url,
                    },
                    chrono::Utc::now(),
                )
                .await
            }
        },
        Commands::Audit {
            kind,
            source,
            limit,
            json,
        } => ops::audit(kind.as_deref(), source.as_deref(), limit, json).await,
        Commands::Sim { action } => match action {
            SimAction::Replay {
                config,
                catalog,
                api_url,
                live,
            } => cmd_sim_replay(&config, catalog.as_deref(), &api_url, live).await,
        },
        // Per-module verbs, one arm each, ALPHABETIZED — the note on
        // `Commands` says why (84f9fbc0).
        Commands::Attach(cmd) => attach::dispatch(cmd).await,
        Commands::Automations(cmd) => automations::dispatch(cmd, chrono::Utc::now()).await,
        Commands::Block(cmd) => block::dispatch(cmd, chrono::Utc::now()).await,
        Commands::Bundle(cmd) => bundle::dispatch(cmd, chrono::Utc::now()).await,
        Commands::Check(cmd) => check::dispatch(cmd).await,
        Commands::Classify(cmd) => classify::dispatch(cmd).await,
        Commands::Correct(cmd) => correct::dispatch(cmd).await,
        Commands::Flag(cmd) => flag::dispatch(cmd).await,
        Commands::Credential(cmd) => credential::dispatch(cmd).await,
        Commands::Events(cmd) => events::dispatch(cmd).await,
        Commands::Experiment(cmd) => experiment::dispatch(cmd, chrono::Utc::now).await,
        Commands::Factory(cmd) => factory::dispatch(cmd).await,
        Commands::GateHold(cmd) => gate_hold::dispatch(cmd, chrono::Utc::now()).await,
        Commands::Handoff(cmd) => handoff::dispatch(cmd).await,
        Commands::Ledger(cmd) => ledger::dispatch(cmd).await,
        Commands::Merged(cmd) => merged::dispatch(cmd),
        Commands::Receipt(cmd) => receipt::dispatch(cmd).await,
        Commands::Repair(cmd) => repair::dispatch(cmd).await,
        Commands::Reservation(cmd) => reservation::dispatch(cmd).await,
        Commands::Running(cmd) => running::dispatch(cmd).await,
        Commands::Steps(cmd) => steps::dispatch(cmd).await,
        Commands::Tenant(cmd) => tenant::dispatch(cmd).await,
        Commands::Estate(cmd) => estate::dispatch(cmd),
        Commands::Recovery(cmd) => recovery::dispatch(cmd, chrono::Utc::now()).await,
    }
}

/// A dispatch that found no room exits 75, distinct from a refusal
/// (design 3425caf6): a named dispatch that read a full pool, or a slot
/// kept for another profile (backlog e88ca65c), before it claimed
/// ([`dispatch::NoDispatchRoom`], D2), and a station pull whose
/// run met one and was ended with its step handed back
/// ([`dispatch::NoPullRoom`], D4). Neither holds anything, so a seat
/// reads it as no admissible work, never as a failed turn.
fn no_room_exits(dispatched: Result<()>) -> Result<()> {
    if let Err(error) = &dispatched
        && dispatch::is_no_room(error)
    {
        eprintln!("{error:#}");
        std::process::exit(75);
    }
    dispatched
}

/// `--request`: a uuid spelled as the claim door echoes it back —
/// lowercase and hyphenated — and never nil, so the caller's saved id
/// and the receipt's compare as the same string (backlog 06d3a8f2).
fn parse_request_id(text: &str) -> std::result::Result<uuid::Uuid, String> {
    let id = uuid::Uuid::try_parse(text).map_err(|error| error.to_string())?;
    if id.is_nil() {
        return Err("the nil uuid names no request".into());
    }
    if id.to_string() != text {
        return Err(format!("spell the request id as the receipt will: {id}"));
    }
    Ok(id)
}

/// Thin wrapper: forward every flag to the installed `boss-sim`
/// binary and inherit stdio so progress lines stream live.
async fn cmd_sim_replay(
    config: &std::path::Path,
    catalog: Option<&std::path::Path>,
    api_url: &str,
    live: bool,
) -> Result<()> {
    let mut cmd = std::process::Command::new("boss-sim");
    cmd.arg("replay")
        .arg("--config")
        .arg(config)
        .arg("--api-url")
        .arg(api_url);
    if let Some(c) = catalog {
        cmd.arg("--catalog").arg(c);
    }
    if live {
        cmd.arg("--live");
    }
    let status = cmd
        .status()
        .map_err(|e| anyhow::anyhow!("failed to spawn boss-sim: {e}. Is `boss-sim` on PATH?"))?;
    if !status.success() {
        anyhow::bail!("boss-sim exited with status {status}");
    }
    Ok(())
}

async fn cmd_emit(kind: String, payload: String) -> Result<()> {
    let payload: serde_json::Value = serde_json::from_str(&payload)?;
    // CLI one-off — boundary tool that builds an Event for stdout
    // inspection (not for publishing). Wall-clock at the boundary
    // matches the operator's `now`; nothing reads this event.
    let event = boss_core::event::Event::new("cli", kind, payload, chrono::Utc::now());
    println!("{}", serde_json::to_string_pretty(&event)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn job_list_accepts_an_unassigned_ready_step_filter() {
        let cli = Cli::try_parse_from([
            "boss",
            "job",
            "list",
            "--kind",
            "approval",
            "--unassigned-ready-step",
            "decide",
        ])
        .expect("the CLI can request the server's exact ready unassigned step filter");
        assert!(matches!(
            cli.command,
            Commands::Job {
                action: JobAction::List {
                    kind: Some(kind),
                    unassigned_ready_step: Some(slug),
                    ..
                }
            } if kind == "approval" && slug == "decide"
        ));
    }

    #[test]
    fn reservation_correction_requires_an_explicit_approval() {
        let car = "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa";
        let approval = "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb";
        let apply = ["boss", "reservation", "apply", car];
        assert!(Cli::try_parse_from(apply).is_err());
        assert!(Cli::try_parse_from(apply.into_iter().chain(["--approval", approval])).is_ok());
        let request = [
            "boss",
            "reservation",
            "request",
            car,
            "--new-releaser",
            "agent-fixture",
            "--expires-at",
            "2099-01-01T00:00:00Z",
            "--why",
            "The fixture car has a legacy reservation",
        ];
        assert!(Cli::try_parse_from(request).is_ok());
        assert!(Cli::try_parse_from(request.into_iter().chain(["--approval", approval])).is_err());
    }

    #[test]
    fn abort_hung_takes_an_exact_target_and_no_launch_flags() {
        use clap::Parser;

        let args = [
            "boss",
            "gate",
            "--abort-hung",
            "12345678",
            "--pod",
            "4c6cb1a6-42d1-4c43-8e64-70d0cf495a82",
            "--binary",
            "smoke-0123456789abcdef",
        ];
        assert!(
            super::Cli::try_parse_from(args.into_iter().chain(["--reason", "test did not move"]))
                .is_ok()
        );
        assert!(
            super::Cli::try_parse_from(args.into_iter().chain(["--reason-file", "reason.txt"]))
                .is_ok()
        );
        for option in ["--submit", "--wait", "--rebase"] {
            assert!(super::Cli::try_parse_from(args.into_iter().chain([option])).is_err());
        }
        for (option, value) in [
            (
                "--expected-head",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ),
            ("--park-bundle-leaves", "packet|reason"),
        ] {
            assert!(super::Cli::try_parse_from(args.into_iter().chain([option, value])).is_err());
        }
        assert!(super::Cli::try_parse_from(&args[..6]).is_err());
        assert!(
            super::Cli::try_parse_from([
                "boss",
                "gate",
                "--withdraw",
                "12345678",
                "--reason",
                "redundant gate",
            ])
            .is_ok()
        );
    }

    #[test]
    fn channels_executor_share_is_a_distinct_read_mode() {
        let args = ["boss", "channels", "--executor-share"];
        Cli::try_parse_from(args).expect("the weekly executor-share report is available");
        for other in [
            "--backfill-tiers",
            "--stages",
            "--tiers",
            "--delivery-times",
        ] {
            assert!(Cli::try_parse_from(args.into_iter().chain([other])).is_err());
        }
    }

    #[test]
    fn read_publish_source_gate_requires_both_control_locators() {
        use clap::Parser;

        let mut args = vec![
            "boss",
            "job",
            "read-publish-source-gate",
            "1111111111111111111111111111111111111111",
        ];
        assert!(super::Cli::try_parse_from(&args).is_ok());
        args.extend(["--control-sha", "2222222222222222222222222222222222222222"]);
        assert!(super::Cli::try_parse_from(&args).is_err());
        args.extend(["--control-gate", "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa"]);
        assert!(super::Cli::try_parse_from(&args).is_ok());
        args.drain(4..6);
        assert!(super::Cli::try_parse_from(&args).is_err());
    }

    #[test]
    fn a_robot_can_explicitly_pull_the_company_root() {
        use clap::Parser;
        let answer =
            super::Cli::try_parse_from(["boss", "station", "pull", "--station", "company"]);
        assert!(
            answer.is_ok(),
            "the root pull door must parse: {}",
            answer.err().unwrap()
        );
    }

    /// `boss brief <packet> --step <slug>` parses to the selector the
    /// renderer takes (05b9a54d); without it there is none.
    #[test]
    fn boss_brief_takes_a_step() {
        use clap::Parser;
        let parsed = super::Cli::try_parse_from(["boss", "brief", "05b9a54d", "--step", "proven"])
            .expect("parses");
        assert!(
            matches!(
                parsed.command,
                super::Commands::Brief { step: Some(ref s), .. } if s == "proven"
            ),
            "the step reaches the command"
        );
        let bare = super::Cli::try_parse_from(["boss", "brief", "05b9a54d"]).expect("parses");
        assert!(matches!(
            bare.command,
            super::Commands::Brief { step: None, .. }
        ));
    }

    /// `--stages` is its own reading, and `--until` ends every reading
    /// that has a window: it never reaches the backfill, which writes.
    #[test]
    fn a_channels_window_has_an_end_and_stages_is_its_own_reading() {
        use clap::Parser;
        let parses = |args: &[&str]| {
            super::Cli::try_parse_from(["boss", "channels"].iter().chain(args)).is_ok()
        };
        let until = ["--since", "2026-10-12", "--until", "2026-10-18"];
        for mode in [&[][..], &["--tiers"], &["--core-changes"], &["--stages"]] {
            assert!(parses(&[mode, &until].concat()), "{mode:?}");
        }
        assert!(parses(&["--stages"]));
        for refused in [
            &["--backfill-tiers", "--until", "2026-10-18"][..],
            &["--delivery-times", "--until", "2026-10-18"],
            &["--stages", "--tiers"],
            &["--stages", "--core-changes"],
            &["--stages", "--backfill-tiers"],
            &["--stages", "--delivery-times"],
        ] {
            assert!(!parses(refused), "{refused:?}");
        }
    }

    #[test]
    fn compiler_input_collection_is_an_exclusive_local_read() {
        use clap::Parser;
        assert!(
            super::Cli::try_parse_from([
                "boss",
                "channels",
                "--compiler-inputs",
                "cargo.jsonl",
                "--compiler-artifacts",
                "/out",
                "--repository",
                "/source"
            ])
            .is_ok()
        );
        assert!(
            super::Cli::try_parse_from(["boss", "channels", "--compiler-inputs", "cargo.jsonl"])
                .is_err()
        );
        assert!(
            super::Cli::try_parse_from(["boss", "channels", "--compiler-artifacts", "/out"])
                .is_err()
        );
        assert!(
            super::Cli::try_parse_from([
                "boss",
                "channels",
                "--compiler-inputs",
                "cargo.jsonl",
                "--compiler-artifacts",
                "/out",
                "--tiers"
            ])
            .is_err()
        );
    }

    #[test]
    fn compatible_source_requires_an_exclusive_source_read() {
        use clap::Parser;
        assert!(
            super::Cli::try_parse_from([
                "boss",
                "channels",
                "--compatible-source",
                "HEAD",
                "--repository",
                "/source"
            ])
            .is_ok()
        );
        assert!(
            super::Cli::try_parse_from([
                "boss",
                "channels",
                "--compatible-source",
                "HEAD",
                "--tiers"
            ])
            .is_err()
        );
        assert!(
            super::Cli::try_parse_from([
                "boss",
                "channels",
                "--compatible-source",
                "HEAD",
                "--delivery-evidence",
                "plan",
                "--publication-head",
                "HEAD"
            ])
            .is_err()
        );
    }
    #[test]
    fn delivery_times_is_an_exclusive_complete_population_read() {
        use clap::Parser;
        assert!(super::Cli::try_parse_from(["boss", "channels", "--delivery-times"]).is_ok());
        for other in ["--tiers", "--backfill-tiers", "--core-changes"] {
            assert!(
                super::Cli::try_parse_from(["boss", "channels", "--delivery-times", other])
                    .is_err()
            );
        }
        assert!(
            super::Cli::try_parse_from([
                "boss",
                "channels",
                "--delivery-times",
                "--since",
                "2026-10-01"
            ])
            .is_err()
        );
    }
    #[test]
    fn delivery_observation_requires_its_frozen_publication_and_cannot_mix_reports() {
        use clap::Parser;
        let args = [
            "boss",
            "channels",
            "--delivery-evidence",
            "plan.json",
            "--publication-head",
            "0123456789012345678901234567890123456789",
        ];
        assert!(super::Cli::try_parse_from(args).is_ok());
        let mut root = args.to_vec();
        root.extend([
            "--root-tree-reader",
            "/managed/gen/infra/forge/root-tree.sh",
        ]);
        assert!(super::Cli::try_parse_from(root).is_ok());
        assert!(
            super::Cli::try_parse_from(["boss", "channels", "--root-tree-reader", "/arbitrary"])
                .is_err()
        );
        assert!(
            super::Cli::try_parse_from(["boss", "channels", "--delivery-evidence", "plan.json"])
                .is_err()
        );
        let mut mixed = args.to_vec();
        mixed.push("--tiers");
        assert!(super::Cli::try_parse_from(mixed).is_err());
    }
    #[test]
    fn the_published_cli_can_state_its_dev_routing_contract_before_activation() {
        use clap::Parser;
        assert!(super::Cli::try_parse_from(["boss", "dev-control-contract"]).is_ok());
    }

    /// THE PRINTED REPAIR IS A COMMAND THE PARSER TAKES (backlog
    /// 5314fb42; review 7fb6193c on car ba6ee9e3). The ALREADY ON MAIN
    /// refusal printed `boss car unland` without the `--merge-ref` the
    /// verb requires, and a substring test repeated the incomplete
    /// spelling. So this reads the line the refusal actually renders,
    /// fills only the operator's two placeholders, and hands it to the
    /// real clap tree — with a control that the same fill of a command
    /// missing `--merge-ref` is refused, so a parser that took anything
    /// cannot pass it.
    #[test]
    fn the_landed_refusals_unland_repair_parses_as_printed() {
        use clap::Parser;
        let item = "5314fb42-497d-4f8f-b258-41c96fd56548";
        let landed = serde_json::json!({
            "id": "526974b0-0000-0000-0000-000000000000",
            "status": "open",
            "metadata": { "backlog_item": item,
                          "branch": "fix/postgres-runs-on-the-data-node",
                          "merged": "true", "merge_ref": "d6c3a70378e8" },
        });
        let why =
            super::dispatch::landed_work_refusal(item, std::slice::from_ref(&landed), "`build`")
                .expect("refused");
        let line = why
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with("boss car unland"))
            .unwrap_or_else(|| panic!("no unland repair in: {why}"));
        let fill = |l: &str| {
            l.replace("<revert car|sha>", "f325cf542")
                .replace("<car>", "6c272983")
        };
        let filled = fill(line);
        assert!(
            !filled.contains('<'),
            "a placeholder the operator cannot fill from the refusal: {filled}"
        );
        assert!(filled.contains("--merge-ref d6c3a70378e8"), "{filled}");
        let argv: Vec<&str> = filled.split_whitespace().collect();
        if let Err(e) = super::Cli::try_parse_from(&argv) {
            panic!("the printed repair does not parse: {filled}\n{e}");
        }
        // Control: the parser refuses the spelling the review caught.
        let bare =
            fill("boss car unland 526974b0 --reverted-by <revert car|sha> --superseded-by <car>");
        let bare: Vec<&str> = bare.split_whitespace().collect();
        assert!(super::Cli::try_parse_from(&bare).is_err());
    }
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn a_seat_is_stopped_only_with_an_order_and_a_reason() {
        assert!(Cli::try_parse_from(["boss", "seat", "list"]).is_ok());
        assert!(Cli::try_parse_from(["boss", "seat", "list", "--json"]).is_ok());
        let stop = [
            "boss",
            "seat",
            "stop",
            "codex-factory",
            "--order",
            "1a2b/david_x",
        ];
        assert!(Cli::try_parse_from(stop).is_err());
        assert!(Cli::try_parse_from(stop.iter().chain(&["--why", "w"])).is_ok());
        let unordered = ["boss", "seat", "stop", "codex-factory", "--why", "w"];
        assert!(Cli::try_parse_from(unordered).is_err());
        // Design d7d6420a Q2: no stop cuts a turn.
        assert!(Cli::try_parse_from(stop.iter().chain(&["--why", "w", "--now"])).is_err());
        let start = ["boss", "seat", "start", "codex-factory"];
        assert!(Cli::try_parse_from(start).is_err());
        assert!(Cli::try_parse_from(start.iter().chain(&["--why", "w"])).is_ok());
    }

    #[test]
    fn a_design_cannot_claim_no_questions_while_asking_one() {
        let err = Cli::try_parse_from([
            "boss",
            "design",
            "A decision",
            "--no-questions",
            "--question",
            "Q1|Which host?|forge",
        ])
        .err()
        .expect("contradictory review intent must be refused before filing");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        for args in [
            vec!["boss", "design", "A decision", "--no-questions"],
            vec![
                "boss",
                "design",
                "A question",
                "--question",
                "Q1|Which host?|forge",
            ],
        ] {
            Cli::try_parse_from(args).expect("each legitimate review intent is accepted");
        }
    }

    /// `boss design revise` is a subcommand beside the filing form, and
    /// the filing form still parses (backlog 94df1e06).
    #[test]
    fn a_design_is_revised_through_its_own_subcommand() {
        let parsed = Cli::try_parse_from([
            "boss",
            "design",
            "revise",
            "ac03ddee",
            "--markdown-file",
            "doc.md",
            "--why",
            "fold D9",
        ])
        .expect("revise parses");
        assert!(matches!(
            parsed.command,
            Commands::Design {
                action: Some(DesignAction::Revise { ref design, .. }),
                ..
            } if design == "ac03ddee"
        ));
        // No reason, no revision.
        assert!(
            Cli::try_parse_from([
                "boss",
                "design",
                "revise",
                "ac03ddee",
                "--markdown-file",
                "doc.md"
            ])
            .is_err()
        );
        // The filing form is unchanged, and still needs its title.
        let filed = Cli::try_parse_from(["boss", "design", "A title", "--no-questions"])
            .expect("filing parses");
        assert!(matches!(
            filed.command,
            Commands::Design { action: None, title: Some(ref t), .. } if t == "A title"
        ));
        assert!(Cli::try_parse_from(["boss", "design", "--no-questions"]).is_err());
    }

    /// clap's own structural validation of the whole command tree —
    /// catches a misconfigured `#[command(flatten)]`, a duplicate verb
    /// name, or a broken arg definition at test time instead of at
    /// first invocation.
    #[test]
    fn command_tree_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn prove_help_states_the_probe_locale_and_timezone() {
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("prove")
            .unwrap()
            .render_long_help()
            .to_string();
        for promise in ["LC_ALL=C", "TZ=UTC", "rehearsal", "unattended"] {
            assert!(help.contains(promise), "missing {promise}: {help}");
        }
        let words = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            words.contains("host-free recheck, --disproved and unattended doors"),
            "the locale promise must name the disproved door too: {help}"
        );
    }

    /// THE GATE'S HELP SAYS WHAT THE BOUND DOES (review 19fde614 F1). Since
    /// the process-held waiter was retired (7d9fdff2) a gate at the bound
    /// is filed and queued with or without `--wait`, and the workspace is
    /// the pod's own `runs/<pod>` directory of the gate claim (52ea56ac),
    /// yet the help still promised a refusal that files nothing and a
    /// per-run emptyDir: an operator reading it expects the wrong outcome.
    #[test]
    fn gate_help_says_the_bound_queues_and_names_the_workspace_it_mounts() {
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("gate")
            .unwrap()
            .render_long_help()
            .to_string();
        let words = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for promise in ["QUEUES with or without --wait", "gate_hosts", "runs/<pod>"] {
            assert!(words.contains(promise), "missing {promise}: {words}");
        }
        for retired in ["filing nothing", "emptyDir"] {
            assert!(
                !words.contains(retired),
                "still promises {retired}: {words}"
            );
        }
    }

    /// NO VERB DEFAULTS TO A DATABASE (backlog 05cd6572, 52dc6ffb). Five
    /// verbs — `ledger lock`/`unlock`/`rebuild`/`periods` and `assets
    /// rebuild-projection` — defaulted `--postgres-url` to
    /// the demo credentials on 127.0.0.1: a write past boss-policy,
    /// credited to `automation:operator-cli`, into whatever database
    /// answered on that port, which need not be the system of record (a
    /// wrong target answers instead of erroring, CLAUDE.md §Doors). A
    /// verb reaches a service through its signed door; a rebuild is
    /// `boss-rebuild-all`, which takes its URL spelled out. Walks the
    /// whole tree, so a new verb cannot bring the default back.
    #[test]
    fn no_verb_defaults_to_a_database_url() {
        fn walk(cmd: &clap::Command, path: &str, found: &mut Vec<String>) {
            for arg in cmd.get_arguments() {
                for v in arg.get_default_values() {
                    let v = v.to_string_lossy();
                    if v.contains("postgres://") || v.contains("postgresql://") {
                        found.push(format!("{path} --{}: {v}", arg.get_id()));
                    }
                }
            }
            for sub in cmd.get_subcommands() {
                walk(sub, &format!("{path} {}", sub.get_name()), found);
            }
        }
        let mut found = Vec::new();
        walk(&Cli::command(), "boss", &mut found);
        assert!(
            found.is_empty(),
            "a verb defaults to a database instead of reaching its service's door: {found:#?}"
        );
    }

    /// The lines of `src` that spell a database URL, outside any item
    /// marked `#[cfg(test)]`. A test-only item is skipped from its
    /// attribute to the end of the item it marks: the first line ending
    /// in `;` before any brace opens (a `use`), or the line where the
    /// braces it opened balance again (a `mod`, `fn`, `impl`). Brace
    /// counting does not parse strings, so a lone brace in a literal
    /// could end a skip early — which reports a line, loudly, and never
    /// hides one outside a test item.
    fn database_url_literals(file: &str, src: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut skipping = false;
        let mut depth = 0i64;
        let mut opened = false;
        for (n, line) in src.lines().enumerate() {
            let t = line.trim();
            let rest = if let Some(after) = t.strip_prefix("#[cfg(test)]") {
                skipping = true;
                depth = 0;
                opened = false;
                after.trim()
            } else {
                t
            };
            if skipping {
                for c in rest.chars() {
                    match c {
                        '{' => {
                            depth += 1;
                            opened = true;
                        }
                        '}' => depth -= 1,
                        _ => {}
                    }
                }
                if (opened && depth <= 0) || (!opened && rest.ends_with(';')) {
                    skipping = false;
                }
                continue;
            }
            if line.contains("postgres://") || line.contains("postgresql://") {
                found.push(format!("{file}:{}: {t}", n + 1));
            }
        }
        found
    }

    #[test]
    fn the_database_url_scan_skips_test_items_and_nothing_else() {
        let src = concat!(
            "#[cfg(test)]\n",
            "use x::y;\n",
            "const A: &str = \"postgres://a\";\n",
            "#[cfg(test)]\n",
            "#[derive(Default)]\n",
            "struct S {\n",
            "    url: &'static str, // postgres://in-a-test-struct\n",
            "}\n",
            "fn live() -> String { \"postgresql://b\".into() }\n",
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    fn f() { let _ = \"postgres://in-tests\"; }\n",
            "}\n",
        );
        assert_eq!(
            database_url_literals("f.rs", src),
            vec![
                "f.rs:3: const A: &str = \"postgres://a\";".to_string(),
                "f.rs:9: fn live() -> String { \"postgresql://b\".into() }".to_string(),
            ]
        );
    }

    /// NO DATABASE URL IS SPELLED IN THE CLI (backlog df6aedb4). The walk
    /// above sees only clap defaults; an `unwrap_or("postgres://…")`, a
    /// `const`, or a `format!` puts the same default into a verb and it
    /// never reaches clap. So this reads every file under `src/` and
    /// refuses any postgres URL outside a `#[cfg(test)]` item: a verb
    /// that needs the database takes its URL from the operator, spelled
    /// out, or reaches its service through the signed door.
    #[test]
    fn no_database_url_is_spelled_in_the_cli_source() {
        fn walk(dir: &std::path::Path, root: &std::path::Path, found: &mut Vec<String>) {
            let mut entries: Vec<_> = std::fs::read_dir(dir)
                .expect("read boss-cli src")
                .map(|e| e.expect("dir entry").path())
                .collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    walk(&path, root, found);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    let src = std::fs::read_to_string(&path).expect("read source");
                    let rel = path
                        .strip_prefix(root)
                        .unwrap_or(&path)
                        .display()
                        .to_string();
                    found.extend(database_url_literals(&rel, &src));
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        walk(&root, &root, &mut found);
        assert!(
            found.is_empty(),
            "boss-cli spells a database URL outside a test item: {found:#?}"
        );
    }

    /// EVERY HAND-OFF VERB IS A SUBCOMMAND (design e765b3fc §2b, car R2):
    /// a `verb:<name>` row in `infra/platform/yard/handoffs.toml` sources
    /// a route on the IT map, and boss-jobs — which serves the routes —
    /// cannot see this command tree. So the pin lives here: a verb
    /// renamed or removed fails this test naming the row, rather than
    /// leaving a route sourced by a verb that no longer exists.
    #[test]
    fn every_hand_off_verb_is_a_subcommand() {
        let rows = boss_jobs::routes::hand_offs(boss_jobs::routes::HANDOFFS_TOML)
            .expect("handoffs.toml parses");
        let cmd = Cli::command();
        let verbs: Vec<&str> = rows
            .iter()
            .filter_map(|h| h.by.strip_prefix("verb:"))
            .collect();
        assert!(
            !verbs.is_empty(),
            "the verbs that file packets declare theirs"
        );
        for verb in verbs {
            assert!(
                cmd.find_subcommand(verb).is_some(),
                "handoffs.toml names `verb:{verb}`, and `boss {verb}` is no subcommand"
            );
        }
    }

    /// The prose flags that carry a sentence have a shell-free twin,
    /// and clap holds the pair exclusive and one-of. Prose through argv
    /// has already been through word expansion, so a backticked word
    /// inside double quotes reaches the record as a hole and no verb
    /// can tell (backlog 2376b89e; see `crate::prose` for why the
    /// obvious refusal points the wrong way). The file door is what
    /// keeps the shell out of the path, as `--markdown-file` already
    /// does for a design body.
    #[test]
    fn a_durable_gate_submission_has_an_explicit_control_door() {
        assert!(Cli::try_parse_from(["boss", "gate", "feat/source", "--submit"]).is_ok());
        assert!(Cli::try_parse_from(["boss", "gate", "feat/source", "--submit", "--wait"]).is_ok());
        assert!(Cli::try_parse_from(["boss", "gate", "--withdraw", "packet", "--submit"]).is_err());
    }

    #[test]
    fn a_prose_flag_has_a_file_door() {
        for (verb, args, text, file) in [
            (
                "triage",
                vec!["boss", "triage", "abcd1234", "fixed"],
                "--evidence",
                "--evidence-file",
            ),
            (
                "fold",
                vec!["boss", "fold", "abcd1234"],
                "--change",
                "--change-file",
            ),
            (
                "retire",
                vec!["boss", "retire", "abcd1234", "stale"],
                "--evidence",
                "--evidence-file",
            ),
            (
                "job file",
                vec!["boss", "job", "file", "--kind", "backlog-item"],
                "--title",
                "--title-file",
            ),
        ] {
            // One of the pair is required.
            assert!(
                Cli::try_parse_from(args.clone()).is_err(),
                "{verb} without {text} or {file} is refused"
            );
            // Either alone parses.
            for flag in [text, file] {
                let mut with = args.clone();
                with.push(flag);
                with.push("what was measured");
                Cli::try_parse_from(with)
                    .unwrap_or_else(|e| panic!("{verb} {flag} should parse: {e}"));
            }
            // Both together do not.
            let mut both = args.clone();
            both.extend([text, "inline", file, "docs/design/x.md"]);
            assert!(
                Cli::try_parse_from(both).is_err(),
                "{verb} {text} and {file} are exclusive"
            );
        }
    }

    /// `boss gate --withdraw <gate-run>` names a packet, not a branch
    /// (backlog 8d7d0a2b): the branch is required only without it, the
    /// two are exclusive, and a withdrawal carries none of a launch's
    /// flags — a reason means nothing without the withdrawal it explains.
    #[test]
    fn a_withdrawal_names_a_gate_run_instead_of_a_branch() {
        Cli::try_parse_from(["boss", "gate", "--withdraw", "8c2f644a"])
            .unwrap_or_else(|e| panic!("a bare withdrawal parses: {e}"));
        Cli::try_parse_from(["boss", "gate", "feat/x", "--wait", "--mode", "auto"])
            .unwrap_or_else(|e| panic!("a launch still parses: {e}"));
        for refused in [
            vec!["boss", "gate"],
            vec!["boss", "gate", "feat/x", "--withdraw", "8c2f644a"],
            vec!["boss", "gate", "--withdraw", "8c2f644a", "--wait"],
            vec!["boss", "gate", "--withdraw", "8c2f644a", "--rebase"],
            vec!["boss", "gate", "feat/x", "--reason", "why"],
        ] {
            assert!(
                Cli::try_parse_from(refused.clone()).is_err(),
                "{refused:?} must be refused"
            );
        }
    }

    /// `boss gate --retire <gate-run> --superseded-by <landed>` names a
    /// packet too (backlog c9c48222): the successor is required with it
    /// and means nothing without it, and a retirement carries none of a
    /// launch's or a withdrawal's flags.
    #[test]
    fn a_retirement_names_a_gate_run_and_its_successor() {
        Cli::try_parse_from([
            "boss",
            "gate",
            "--retire",
            "02686d0a",
            "--superseded-by",
            "feat/x-2",
            "--dry-run",
        ])
        .unwrap_or_else(|e| panic!("a retirement parses: {e}"));
        for refused in [
            vec!["boss", "gate", "--retire", "02686d0a"],
            vec!["boss", "gate", "feat/x", "--superseded-by", "feat/x-2"],
            vec![
                "boss",
                "gate",
                "feat/x",
                "--retire",
                "02686d0a",
                "--superseded-by",
                "feat/x-2",
            ],
            vec![
                "boss",
                "gate",
                "--retire",
                "02686d0a",
                "--superseded-by",
                "feat/x-2",
                "--withdraw",
                "02686d0a",
            ],
            vec![
                "boss",
                "gate",
                "--retire",
                "02686d0a",
                "--superseded-by",
                "feat/x-2",
                "--wait",
            ],
            vec![
                "boss",
                "gate",
                "--retire",
                "02686d0a",
                "--superseded-by",
                "feat/x-2",
                "--reason",
                "why",
            ],
        ] {
            assert!(
                Cli::try_parse_from(refused.clone()).is_err(),
                "{refused:?} must be refused"
            );
        }
    }

    #[test]
    fn gate_accepts_a_full_expected_forge_head_for_a_branch() {
        let head = "0123456789abcdef0123456789abcdef01234567";
        Cli::try_parse_from(["boss", "gate", "feat/x", "--expected-head", head])
            .unwrap_or_else(|e| panic!("a gate can pin the forge head: {e}"));
    }

    #[test]
    fn expected_gate_head_refuses_a_rebase_or_override() {
        let head = "0123456789abcdef0123456789abcdef01234567";
        let pinned = ["boss", "gate", "feat/x", "--expected-head", head];
        for flags in [
            &["--rebase"][..],
            &["--force-regate", "reason"],
            &["--stale-base-anyway", "reason"],
            &["--despite-hold", "reason"],
        ] {
            let error = Cli::try_parse_from(pinned.into_iter().chain(flags.iter().copied()))
                .err()
                .expect("an exact-head submission cannot override normal admission");
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
            assert!(error.to_string().contains("--expected-head"), "{error}");
        }
    }

    /// A gate that only measures says so at launch (backlog 68c9d3b7), and
    /// the two doors that launch nothing refuse the flag by name.
    #[test]
    fn a_gate_can_be_declared_a_measurement() {
        let flag = ["--measurement-only", "Time the web phase"];
        Cli::try_parse_from(["boss", "gate", "exp/x"].into_iter().chain(flag))
            .unwrap_or_else(|e| panic!("a measurement gate parses: {e}"));
        for door in [
            &["boss", "gate", "--withdraw", "02686d0a", "--reason", "why"][..],
            &[
                "boss",
                "gate",
                "--retire",
                "02686d0a",
                "--superseded-by",
                "feat/x-2",
            ],
        ] {
            let error = Cli::try_parse_from(door.iter().copied().chain(flag))
                .err()
                .expect("a door that launches nothing takes no launch flag");
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    /// A retirement launches nothing and files no car, so a park or
    /// namespace flag beside it is REFUSED by name, never dropped in
    /// silence (F4 of review 10cfcb8b, backlog 1fb357f4) — and
    /// --namespace's default does not count as typing it. A green's
    /// reason means nothing without the retirement it explains.
    #[test]
    fn a_retirement_refuses_the_park_and_namespace_flags_by_name() {
        let retire = [
            "boss",
            "gate",
            "--retire",
            "02686d0a",
            "--superseded-by",
            "feat/x-2",
        ];
        Cli::try_parse_from(retire)
            .unwrap_or_else(|e| panic!("the namespace default is not a conflict: {e}"));
        Cli::try_parse_from(retire.iter().copied().chain(["--green-anyway", "why"]))
            .unwrap_or_else(|e| panic!("a green retired on purpose parses: {e}"));
        for (flag, value) in [
            ("--namespace", "boss-dev"),
            ("--park-summary", "s"),
            ("--park-excludes", "e"),
            ("--park-test", "t"),
            ("--park-verified", "v"),
            ("--park-backlog-item", "1fb357f4"),
            ("--park-partial-item", "1fb357f4"),
            ("--park-no-item", "why"),
            ("--park-design", "d"),
            ("--park-after", "c"),
            ("--park-also-answers", "i"),
            ("--park-probe", "true"),
            ("--park-probe-file", "p.sh"),
            ("--park-expect", "ok"),
            ("--park-expect-file", "e.txt"),
            ("--park-proof-event", "ev"),
            ("--park-waits-on", "w"),
            ("--park-waits-on-seen", "true"),
            ("--park-waits-on-owner", "world"),
            ("--park-waits-on-max-wait-hours", "4"),
            ("--park-file", "park.toml"),
        ] {
            let e = Cli::try_parse_from(retire.iter().copied().chain([flag, value]))
                .err()
                .unwrap_or_else(|| panic!("--retire beside {flag} must be refused"));
            assert_eq!(
                e.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{flag}: {e}"
            );
            let said = e.to_string();
            assert!(
                said.contains("--retire") && said.contains(flag),
                "{flag}: the refusal names both flags: {said}"
            );
        }
        assert!(
            Cli::try_parse_from(["boss", "gate", "feat/x", "--green-anyway", "why"]).is_err(),
            "--green-anyway needs --retire"
        );
    }

    /// The OPTIONAL prose flags get the same twin (backlog 6f1e9b99):
    /// absent is still absent, either alone parses, both together are
    /// refused. `boss prove --verified` and `--method` are sentences a
    /// reader relies on; `boss dispatch --summary` is a builder's whole
    /// handback, the longest prose any verb takes.
    #[test]
    fn an_optional_prose_flag_has_a_file_door() {
        for (verb, args, text, file) in [
            (
                "prove",
                vec!["boss", "prove", "abcd1234"],
                "--verified",
                "--verified-file",
            ),
            (
                "prove",
                vec!["boss", "prove", "abcd1234"],
                "--method",
                "--method-file",
            ),
            (
                "dispatch --report",
                vec!["boss", "dispatch", "abcd1234", "--report"],
                "--summary",
                "--summary-file",
            ),
            (
                "gate --withdraw",
                vec!["boss", "gate", "--withdraw", "abcd1234"],
                "--reason",
                "--reason-file",
            ),
        ] {
            for flag in [text, file] {
                let mut with = args.clone();
                with.extend([flag, "what was measured"]);
                Cli::try_parse_from(with)
                    .unwrap_or_else(|e| panic!("{verb} {flag} should parse: {e}"));
            }
            let mut both = args.clone();
            both.extend([text, "inline", file, "handback.md"]);
            assert!(
                Cli::try_parse_from(both).is_err(),
                "{verb} {text} and {file} are exclusive"
            );
        }
        // --report still needs a handback, and either spelling is one.
        assert!(Cli::try_parse_from(["boss", "dispatch", "abcd1234", "--report"]).is_err());
        // A handback file without --report means nothing and is refused.
        assert!(
            Cli::try_parse_from(["boss", "dispatch", "abcd1234", "--summary-file", "h.md"])
                .is_err()
        );
        // The unattended door records nothing typed, so it refuses both
        // spellings of the prose it would ignore.
        for flag in ["--verified-file", "--method-file"] {
            assert!(
                Cli::try_parse_from([
                    "boss",
                    "prove",
                    "abcd1234",
                    "--from-car",
                    "--unattended",
                    flag,
                    "x.md"
                ])
                .is_err(),
                "--unattended with {flag}"
            );
        }
    }

    /// THE CALLER'S REQUEST ID (backlog 06d3a8f2). The build-runner
    /// reserves a robot under a request id and settles only on the
    /// outcome for that exact id (design cccd9440), so the robot's pull
    /// takes it as `--request`: on one named station, a canonical
    /// non-nil uuid, and never on a named dispatch.
    #[test]
    fn dispatch_next_takes_the_callers_request_id_on_one_named_station() {
        let id = "5f0c6a4e-2b8d-4e5a-9a51-1d2f3c4b5a69";
        let parsed = Cli::try_parse_from([
            "boss",
            "dispatch",
            "--next",
            "--station",
            "build",
            "--request",
            id,
        ])
        .expect("a pull at one named station takes the caller's request id");
        match parsed.command {
            Commands::Dispatch { request, .. } => {
                assert_eq!(request.map(|r| r.to_string()).as_deref(), Some(id));
            }
            _ => panic!("parsed as another command"),
        }
        let refused = |args: &[&str], why: &str| {
            let full = ["boss", "dispatch"].iter().chain(args).copied();
            assert!(Cli::try_parse_from(full).is_err(), "{why}: {args:?}");
        };
        refused(
            &["--next", "--station", "build", "--request", "not-a-uuid"],
            "a malformed id",
        );
        refused(
            &[
                "--next",
                "--station",
                "build",
                "--request",
                "00000000-0000-0000-0000-000000000000",
            ],
            "the nil id",
        );
        refused(
            &[
                "--next",
                "--station",
                "build",
                "--request",
                "5f0c6a4e2b8d4e5a9a511d2f3c4b5a69",
            ],
            "a non-canonical spelling the receipt would not echo",
        );
        refused(
            &["--next", "--request", id],
            "a request id names one pull, so it names its station",
        );
        refused(
            &["abcd1234", "--request", id],
            "a named dispatch pulls nothing",
        );
        let default = Cli::try_parse_from(["boss", "dispatch", "--next", "--station", "build"])
            .expect("without the flag the pull is unchanged");
        assert!(matches!(
            default.command,
            Commands::Dispatch { request: None, .. }
        ));
    }

    /// THE RUNNER'S PULL PARSES HERE (review 0dd9b538 F1, backlog
    /// 06d3a8f2). The build-runner (boss_jobs::build_pool_runner) is the
    /// flag's one caller, and each half once pinned only its own shape:
    /// the runner sent `--next --request <id>` with no station, which this
    /// parser refuses, so every robot pull would have exited on a usage
    /// error and its reservation waited for a receipt that cannot exist.
    /// Every row of the shipped runner file, as it ships (switched off: a
    /// robot's command is the row's, and only the file's column can make a
    /// runner that starts one, review 650f860c F2), builds a robot whose
    /// pull this CLI's own parser takes as a pull at the build station
    /// under the reserved id.
    #[test]
    fn the_build_runners_robot_pull_parses_as_a_build_station_pull() {
        use boss_jobs::build_pool_runner::{RUNNERS_FILE, parse_rows};
        // Read at test time, not by include_str!: the image's cargo stage
        // does not carry the runner file (the-image-carries-what-build-scripts-read).
        let text = std::fs::read_to_string(boss_testing::repo_root().join(RUNNERS_FILE))
            .expect("the runner file reads");
        let rows = parse_rows(&text).expect("the shipped runner rows parse");
        assert!(!rows.is_empty(), "the runner file declares its pools");
        for row in rows {
            let pool = row.pool.clone();
            let reserved = uuid::Uuid::new_v4();
            let robot = row.robot(1, reserved);
            let parsed = Cli::try_parse_from(&robot.pull).unwrap_or_else(|error| {
                panic!(
                    "{pool}: the robot's pull {:?} must parse: {error}",
                    robot.pull
                )
            });
            match parsed.command {
                Commands::Dispatch {
                    next: true,
                    station,
                    request,
                    ..
                } => {
                    assert_eq!(station.as_deref(), Some("build"), "{pool}");
                    assert_eq!(request, Some(reserved), "{pool}");
                }
                _ => panic!("{pool}: the robot's pull is not a dispatch --next"),
            }
        }
    }

    /// `--wait` rides a named dispatch and a pull (design 3425caf6 D3),
    /// and never a caller's `--request`: each attempt is a fresh request,
    /// so a waiting pull never replays one the server already answered.
    #[test]
    fn dispatch_waits_on_a_named_dispatch_and_a_pull_never_on_a_kept_request() {
        let waits = |args: &[&str]| match Cli::try_parse_from(args) {
            Ok(Cli {
                command: Commands::Dispatch { wait, .. },
                ..
            }) => wait,
            other => panic!("{args:?} is not a dispatch: {:?}", other.err()),
        };
        assert!(waits(&["boss", "dispatch", "abcd1234", "--wait"]));
        assert!(waits(&["boss", "dispatch", "--next", "--wait"]));
        assert!(!waits(&["boss", "dispatch", "--next"]));
        let request = uuid::Uuid::new_v4().to_string();
        assert!(
            Cli::try_parse_from([
                "boss",
                "dispatch",
                "--next",
                "--station",
                "build",
                "--request",
                &request,
                "--wait"
            ])
            .is_err(),
            "a kept request id is one ask; waiting would ask again"
        );
        // A launch skips the room read, so --wait could never wait on it
        // (review 05af5230 F2): refused together, not accepted and inert.
        assert!(
            Cli::try_parse_from([
                "boss",
                "dispatch",
                "abcd1234",
                "--launch",
                "--launch-dir",
                "/nonexistent/launch",
                "--wait"
            ])
            .is_err(),
            "--launch never meets the no-room exit --wait waits on"
        );
        assert!(
            Cli::try_parse_from([
                "boss",
                "dispatch",
                "abcd1234",
                "--launch",
                "--launch-dir",
                "/nonexistent/launch"
            ])
            .is_ok(),
            "the control: the same launch without --wait parses"
        );
        assert!(
            Cli::try_parse_from([
                "boss",
                "dispatch",
                "run",
                "--report",
                "--summary",
                "x",
                "--wait"
            ])
            .is_err()
        );
    }

    #[test]
    fn named_recovery_dispatch_requires_a_named_self_claim() {
        let args = ["boss", "dispatch", "abcd1234", "--resume-recovery"];
        Cli::try_parse_from(args).expect("a named self-dispatch can request resumption");
        assert!(
            Cli::try_parse_from(["boss", "dispatch", "--next", "--resume-recovery"]).is_err(),
            "queue pulls stay ordinary"
        );
        assert!(
            Cli::try_parse_from(
                args.into_iter()
                    .chain(["--launch", "--launch-dir", "launch"])
            )
            .is_err(),
            "an executor cannot confer someone else's intent"
        );
    }

    #[test]
    fn bounded_original_reads_and_worker_binding_keep_their_distinct_flags() {
        assert!(
            Cli::try_parse_from([
                "boss",
                "dispatch",
                "own-run",
                "--started",
                "--local-root",
                "/workspace/source",
                "--car-file",
                "intent.json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["boss", "dispatch", "own-run", "--car-file", "intent.json"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "boss",
                "dispatch",
                "own-run",
                "--started",
                "--local-root",
                "/workspace/source"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "boss",
                "dispatch",
                "own-run",
                "--local-root",
                "/workspace/source"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from(["boss", "dispatch", "own-run", "--original", "snapshot"]).is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "boss",
                "dispatch",
                "own-run",
                "--original",
                "snapshot",
                "--started"
            ])
            .is_err()
        );
    }

    /// ONE FILE FOR A PARK, NOT SIX TWINS (backlog 6f1e9b99). The park
    /// prose is one object about one car, so `--park-file` carries all
    /// of it and conflicts with every flag it replaces — a value given
    /// twice would be a question of which one the car records.
    #[test]
    fn the_park_file_replaces_the_prose_flags_it_carries() {
        let base = [
            "boss",
            "gate",
            "feat/x",
            "--park-backlog-item",
            "abcd1234",
            "--park-file",
            "park.toml",
        ];
        Cli::try_parse_from(base).unwrap_or_else(|e| panic!("--park-file parses: {e}"));
        for flag in [
            "--park-summary",
            "--park-excludes",
            "--park-test",
            "--park-verified",
            "--park-probe",
            "--park-probe-file",
            "--park-expect",
            "--park-expect-file",
            "--park-proof-event",
            "--park-waits-on",
            "--park-waits-on-seen",
            "--park-waits-on-owner",
        ] {
            let mut with = base.to_vec();
            with.extend([flag, "x"]);
            assert!(
                Cli::try_parse_from(with).is_err(),
                "--park-file with {flag} must be refused"
            );
        }
        let mut with = base.to_vec();
        with.extend(["--park-waits-on-max-wait-hours", "48"]);
        assert!(Cli::try_parse_from(with).is_err());
    }

    /// THE PRINTED RECOVERY IS A COMMAND THAT RUNS (review da52a9fb on
    /// car 36db7b0e). It named `--park-file` and no item answer, and the
    /// gate refuses a car without one before it looks for the packet. So
    /// each saved answer, with all that rides beside it, goes from the
    /// packet through a shell and this parser and comes back as saved.
    #[test]
    fn a_saved_car_comes_back_through_the_flags_orient_prints() {
        let answers = [
            ("park_backlog_item", "aaaaaaaa-0000-4000-8000-000000000001"),
            ("park_partial_item", "aaaaaaaa-0000-4000-8000-000000000001"),
            ("park_no_item", "David's own words: \"do it\" `now`"),
        ];
        for (key, said) in answers {
            let mut packet = serde_json::json!({
                key: said,
                "park_boards_after": "cccccccc-0000-4000-8000-000000000001",
                "hold": "waits for David's $HOME",
            });
            if key == "park_partial_item" {
                packet["park_item_waits"] = serde_json::json!(true);
            }
            if key != "park_no_item" {
                packet["park_also_answers"] = serde_json::json!([
                    "aaaaaaaa-0000-4000-8000-000000000002",
                    "aaaaaaaa-0000-4000-8000-000000000003"
                ]);
                packet["park_bundle_leaves"] = serde_json::json!([{"member": "aaaaaaaa-0000-4000-8000-000000000004", "reason": "it's later"}]);
            }
            let line = format!(
                "boss gate fix/x --wait --rebase {} --park-file park.toml",
                gate::car_flags(&packet)
            );
            let words = std::process::Command::new("bash")
                .args(["-c", &format!("printf '%s\\0' {line}")])
                .output()
                .expect("run bash");
            let words = String::from_utf8(words.stdout).expect("utf8");
            let cli = Cli::try_parse_from(words.trim_end_matches('\0').split('\0'))
                .unwrap_or_else(|e| panic!("{line}: {e}"));
            let Commands::Gate {
                park_backlog_item,
                park_partial_item,
                park_item_waits,
                park_no_item,
                park_after,
                park_also_answers,
                park_bundle_leaves,
                hold,
                ..
            } = cli.command
            else {
                panic!("{line}: not a gate");
            };
            let back = gate::ParkIntent {
                backlog_item: park_backlog_item,
                partial_item: park_partial_item,
                item_waits: park_item_waits,
                no_item: park_no_item,
                boards_after: park_after,
                also_answers: park_also_answers,
                bundle_leaves: park_bundle_leaves,
                ..Default::default()
            };
            back.require_item_answer()
                .unwrap_or_else(|e| panic!("{line}: {e}"));
            let mut stated = back.metadata_patch().expect("a patch");
            stated["hold"] = serde_json::json!(hold);
            assert_eq!(stated, packet, "{line}");
        }
        // No answer was saved: it is asked for, never guessed.
        assert!(
            gate::car_flags(&serde_json::json!({"park_summary": "s"}))
                .starts_with("<one of --park-")
        );
    }

    #[test]
    fn the_manual_park_accepts_file_or_legacy_flags() {
        let file = [
            "boss",
            "park",
            "feat/x",
            "--park-file",
            "park.toml",
            "--backlog-item",
            "abcd1234",
            "--dry-run",
        ];
        Cli::try_parse_from(file).unwrap_or_else(|e| panic!("manual park file parses: {e}"));
        for flag in ["--summary", "--excludes", "--test", "--verified"] {
            let mut mixed = file.to_vec();
            mixed.extend([flag, "inline"]);
            assert!(Cli::try_parse_from(mixed).is_err(), "mixed {flag}");
        }

        let inline = [
            "boss",
            "park",
            "feat/x",
            "--summary",
            "summary",
            "--excludes",
            "excludes",
            "--test",
            "test",
            "--verified",
            "verified",
        ];
        assert!(Cli::try_parse_from(inline).is_ok());
        assert!(Cli::try_parse_from(&inline[..9]).is_err());
    }

    /// `boss car waits-on` MERGES (backlog e9b164a1 piece 3), so `--on`
    /// is no longer required: an owner or a patience can be added to a
    /// car that already declares its event. `--clear` still stands alone.
    #[test]
    fn the_waits_on_verb_takes_an_owner_without_restating_the_event() {
        let ok = [
            "boss",
            "car",
            "waits-on",
            "feat/x",
            "--owner",
            "world",
            "--max-wait-hours",
            "336",
        ];
        Cli::try_parse_from(ok).unwrap_or_else(|e| panic!("--owner alone parses: {e}"));
        let with_clear = [
            "boss", "car", "waits-on", "feat/x", "--owner", "world", "--clear",
        ];
        assert!(Cli::try_parse_from(with_clear).is_err());
    }

    /// `boss tenant publish` takes the machine door as export does
    /// (backlog e32a423e), and `--door` and `--gateway` are exclusive
    /// on both: one publish has one route.
    #[test]
    fn tenant_publish_takes_the_machine_door_exclusive_of_the_gateway() {
        for verb in ["publish", "export"] {
            let base = ["boss", "tenant", verb, "dir"];
            let mut door = base.to_vec();
            door.extend(["--door", "http://door:7900"]);
            Cli::try_parse_from(door.clone())
                .unwrap_or_else(|e| panic!("tenant {verb} --door should parse: {e}"));
            let mut both = door;
            both.extend(["--gateway", "http://gw:8080"]);
            assert!(
                Cli::try_parse_from(both).is_err(),
                "tenant {verb} --door and --gateway are exclusive"
            );
        }
        Cli::try_parse_from([
            "boss",
            "tenant",
            "publish",
            "dir",
            "--door",
            "http://door:7900",
            "--dry-run",
        ])
        .unwrap_or_else(|e| panic!("--door with --dry-run prints the plan: {e}"));
    }

    /// Every top-level verb resolves. This is the smoke contract for
    /// the per-module registration pattern (84f9fbc0): moving a
    /// variant out of `Commands` into its module's `Cmd` enum must not
    /// change what `boss --help` offers.
    #[test]
    fn every_verb_still_resolves() {
        let cmd = Cli::command();
        let names: Vec<&str> = cmd.get_subcommands().map(|c| c.get_name()).collect();
        for expected in [
            // `assets` left on purpose: its one verb became
            // boss-rebuild-all's `assets` step (backlog 05cd6572).
            "doctor", "emit", "upgrade", "script", "sim", "ledger", "inspect", "train", "gate",
            "park", "merged", "receipt", "running", "workflow", "job", "prove", "publish", "queue",
            "packet", "audit", "triage", "fold", "hold", "release", "check",
        ] {
            assert!(
                names.contains(&expected),
                "subcommand `{expected}` missing from the CLI; present: {names:?}"
            );
        }
    }

    /// The two queue-shaped surfaces are different things, and stay
    /// different. `boss queue` is the FEEDBACK TRIAGE BOARD (columns:
    /// waiting / with-agent / routed / done); `boss job station <name>`
    /// is a station's packet queue. Backlog d44f6152 proposed the
    /// station reader as `boss queue <station>`, which would have
    /// silently changed what the existing verb answers — a reader asking
    /// one and getting the other is the same class of confident wrong
    /// answer the verb exists to end. Pinned so neither absorbs the
    /// other, and so the station reader cannot be orphaned out of
    /// `JobAction` by a conflict resolution (84f9fbc0).
    #[test]
    fn the_station_reader_lives_under_job_and_the_feedback_board_keeps_queue() {
        let cmd = Cli::command();
        let job = cmd
            .get_subcommands()
            .find(|c| c.get_name() == "job")
            .expect("no `job` subcommand");
        let under_job: Vec<&str> = job.get_subcommands().map(|c| c.get_name()).collect();
        for expected in ["get", "station", "list", "file", "patch"] {
            assert!(
                under_job.contains(&expected),
                "`boss job {expected}` is gone; present: {under_job:?}"
            );
        }
        // Reading a station stays under job. The top-level station command
        // owns the native pull and, since design 73e6ed27 (backlog
        // b1b5c0aa), the view of a pull still pending — which reads the
        // caller's own journal entry and what the server holds for it, and
        // is no second reader of a station or a packet: it names neither,
        // and takes only `--reconcile`. `publish` and `revert`
        // (backlog 2e49ef93) write a station's feed limit or queue order,
        // and `route` (backlog 4d416279) publishes a station's routes from
        // a reviewed file; none is a reader, so `boss job station` stays
        // the one way to read a station.
        let top: Vec<&str> = cmd.get_subcommands().map(|c| c.get_name()).collect();
        let station = cmd
            .get_subcommands()
            .find(|c| c.get_name() == "station")
            .expect("native station pull");
        assert_eq!(
            station
                .get_subcommands()
                .map(|c| c.get_name())
                .collect::<Vec<_>>(),
            vec!["pull", "pending", "publish", "route", "revert"]
        );
        let pending = station
            .find_subcommand("pending")
            .expect("the pending pull view");
        assert_eq!(
            pending
                .get_arguments()
                .map(|argument| argument.get_id().as_str())
                .collect::<Vec<_>>(),
            vec!["reconcile"],
            "`boss station pending` takes no station and no packet: only the switch from \
             showing the caller's one pending pull to reconciling it"
        );
        assert!(
            !top.contains(&"show"),
            "`boss job get` already reads a packet — a second way to read one is the \
             thing d44f6152 asked us NOT to add; present: {top:?}"
        );
    }

    /// Each verb owns its own about-text. Pinned because a car
    /// inserting `Gate` at the contended enum anchor (2158ec9 →
    /// 2026-08-27 window) orphaned `Queue`'s doc comment on top of
    /// `Gate`'s — clap concatenated them, `boss --help` described
    /// `gate` as the feedback triage board, and `queue` had no
    /// about-text at all. The scar is exactly the collision class
    /// 84f9fbc0 measures; this test fails if it re-forms.
    #[test]
    fn about_text_stays_with_its_verb() {
        let cmd = Cli::command();
        let about = |name: &str| -> String {
            cmd.get_subcommands()
                .find(|c| c.get_name() == name)
                .unwrap_or_else(|| panic!("no `{name}` subcommand"))
                .get_about()
                .map(|s| s.to_string())
                .unwrap_or_default()
        };
        let cases = [
            ("gate", "Launch a gate for a branch"),
            ("queue", "Read the feedback triage board"),
            ("merged", "Did this branch actually land on main?"),
            (
                "receipt",
                "What does this car's gate receipt actually vouch for?",
            ),
            (
                "running",
                "Merged, deployed and running are three different facts",
            ),
        ];
        for (name, prefix) in cases {
            let got = about(name);
            assert!(
                got.starts_with(prefix),
                "`{name}` about-text drifted: expected it to start with {prefix:?}, got {got:?}"
            );
        }
    }

    /// `boss prove --disproved` (08664157) always names its remedy, and
    /// the remedy means nothing without it; it cannot ride a recheck, a
    /// replace, an exit-only assertion or the unattended door.
    #[test]
    fn a_disproof_names_its_remedy_and_rides_no_other_mode() {
        let base = [
            "boss",
            "prove",
            "6b23d135",
            "--probe",
            "exit 1",
            "--verified-file",
            "why.md",
        ];
        let with = |extra: &[&'static str]| {
            let mut v: Vec<&str> = base.to_vec();
            v.extend_from_slice(extra);
            Cli::try_parse_from(v)
        };
        with(&["--disproved", "--superseded-by", "fix/the-scratch-floor"])
            .unwrap_or_else(|e| panic!("a disproof with its remedy parses: {e}"));
        assert!(with(&["--disproved"]).is_err(), "no remedy");
        assert!(
            with(&["--superseded-by", "08664157"]).is_err(),
            "a remedy with nothing disproved"
        );
        for other in ["--recheck", "--replace", "--exit-only"] {
            assert!(
                with(&["--disproved", "--superseded-by", "x", other]).is_err(),
                "--disproved with {other}"
            );
        }
    }
}
