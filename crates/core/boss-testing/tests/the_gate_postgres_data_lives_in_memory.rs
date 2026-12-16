//! A gate's Postgres data directory is memory, sized from a measurement,
//! and the memory it can take is in the numbers the scheduler and the
//! kernel judge the pod by (backlog 9cd74fd5, design 3a8a44c1 step 2).
//!
//! WHY. Design 8457c07b moved a gate's disk I/O to the gate volume (w-1's
//! second NVMe) and left one writer behind: each gate's Postgres kept its
//! data directory in an emptyDir, and the kubelet puts every emptyDir on
//! the install disk's EPHEMERAL, beside the dev pod's builders. Measured on
//! backlog 17f6170c: a gate's test check (30 of its 37 minutes alone)
//! barely writes the gate drive and writes the Samsung, with write await
//! spikes of 40 to 143 ms there, and two false reds on loopback timeouts on
//! 2026-10-07 came with three gates plus five builders. The database
//! already runs with fsync, synchronous_commit and full_page_writes off:
//! its data is disposable by design, so it belongs in memory.
//!
//! WHAT A MEMORY VOLUME COSTS, AND WHY EACH NUMBER IS PINNED. A tmpfs
//! page is charged to the cgroup of the process that wrote it (the
//! postgres container) and is not reclaimable: there is no swap. So:
//!
//!   * the volume has a `sizeLimit` — without one a tmpfs is as large as
//!     the pod's memory limit, and a leak of scratch databases takes the
//!     node's memory instead of filling a volume;
//!   * the postgres container's memory LIMIT covers the whole volume, the
//!     /dev/shm volume beside it and the server's own processes — else the
//!     kernel OOM-kills the database BELOW the volume's size, and a gate
//!     reads that as its tests failing;
//!   * its memory REQUEST covers the measured peak, so the scheduler
//!     reserves what a gate really takes and an ordinary gate is not in
//!     the kubelet's "usage exceeds request" class under memory pressure
//!     — whose other face is that the dev pod, over its own smaller
//!     request, is then the likely first eviction (the manifest says so);
//!   * the gates station's bays (the train gate counts inside them,
//!     gates.toml), at those requests, fit w-1 beside the dev pod, and
//!     every one of them FILLING its volume still leaves the node room.
//!
//! THE MEASUREMENT NOW (backlog 7423e9d8; David, 89ffbed5 Q5, 2026-11-30):
//! the receipts. Read 2026-12-10 08:08Z, the 200 newest closed gate-runs
//! (closed 2026-12-08 05:48Z to 2026-12-10 07:44Z), 199 carrying
//! `runtime_evidence.pgdata`, every one at capacity 6442450944 (6Gi): the
//! peak's median 2.46 GiB, p90 5.21, p95 5.55, max 6.00; 24 over half, 4
//! `full` (main's full gate ee119546 among them, which went red with four
//! boss-views test binaries out of space), `oom_kill` 0 on all. Two modes,
//! not a tail: the ordinary gate at 2-3 GiB and the full-scope and wide
//! gates at 5-6. So the pin keeps two numbers, each named for what it
//! sizes: [`ORDINARY_PEAK_GIB`] the request, [`LARGEST_PEAK_GIB`] the
//! volume. The largest is a floor, not the demand: the volume stopped it.
//!
//! THE FIRST MEASUREMENT (2026-10-07 23:18Z to 2026-10-08 00:42Z, three `--auto`
//! gates on w-1: two car gates and the 23:36 train gate). Read from each
//! running gate's own Postgres every 20 to 25 s — the sum of
//! `pg_database_size` over every database plus the size of `pg_wal` —
//! because the kubelet's stats are not readable by the dev session. The
//! shape repeated on all three: about ten minutes in, 110 to 120 scratch
//! databases appear within 90 seconds (16 MB each, copies of the schema
//! template) and stay for most of the test check; the data directory
//! peaks at 1.78, 1.85 and 1.93 GiB, with pg_wal never above 0.08 GiB, and
//! the train gate ended at 0.19 GiB once they were dropped — which is why
//! the receipt carries the PEAK and a watcher reads between boundaries.
//! The largest reading was 1.93 GiB and the volume was three times it.
//! NOT measured then: a full-scope gate (`--mode full`, every crate's
//! suite), the first ten minutes of two of the three, and anything
//! between two reads. That is what the factor of three stood for, and why
//! the receipt carries the number (`runtime_evidence.pgdata`), so the
//! limit is checked on every gate rather than argued once — and the
//! receipts above are what that bought: the full-scope gate measured.
//!
//! tree-wide pin — it reads every manifest under infra/ for a pod that
//! runs a throwaway Postgres, which no changed-file map attributes to this
//! crate, so every scoped gate runs it whatever its scope
//! (`tree_wide_pins` in infra/gate.sh).

use boss_testing::rbac::{self, Node, Value};
use boss_testing::repo_root;

const RUNNER: &str = "infra/gate-runner/gate-runner.yaml";
const CHECK: &str = "infra/check-lane/check-lane.yaml";
const DEV: &str = "infra/cluster/manifests/boss-dev.yaml";
const CONSIST: &str = "infra/consist-worker/job.json";
/// Where the gate capacity lives since item 0a78f8f8: the `gates`
/// equipment station's bays (it was the delivery policy's
/// gate_max_concurrent).
const GATES: &str = "infra/platform/stations/gates.toml";

/// The ORDINARY gate's data-directory peak, which sizes the REQUEST: the
/// median of the 199 receipts in the header. Half the gates peak above
/// it, nearly all of them in the full-scope mode the request does not
/// reserve for (asking 6Gi of every gate would reserve full-scope memory
/// for the ones that never use it; design d9191675).
const ORDINARY_PEAK_GIB: f64 = 2.46;

/// The LARGEST data-directory peak, which sizes the VOLUME: 6,440,263,680
/// bytes, main's full gate ee119546 (2026-12-10 07:44Z closed), which
/// FILLED the 6Gi volume — so the demand was at least this, and the
/// volume stopped it. Three other receipts of the 199 read full too.
const LARGEST_PEAK_GIB: f64 = 6.0;

/// The share of the volume the largest peak may reach. Under the
/// collector's `full` mark (PGDATA_FULL, 95% in runtime-evidence.py), and
/// what the landed probe holds every receipt to (David, 89ffbed5 Q5:
/// under half is unreachable at 8Gi, so the line is never full, under
/// 90%).
const LARGEST_PEAK_SHARE: f64 = 0.9;

/// The volume is at least this many ordinary peaks. Restated from the
/// receipts (it stood on three scoped gates' 1.93 GiB): the largest
/// receipt is 2.44 ordinary peaks, so three holds the full-scope mode with
/// half an ordinary gate to spare.
const SAFETY_FACTOR: f64 = 3.0;

/// What the Postgres server's own processes may take beside its two
/// memory volumes: 128 MB of shared buffers and up to 100 backends. The
/// container's whole limit was 4Gi while its data was on disk, most of it
/// reclaimable page cache; nothing on a tmpfs is cached twice.
const SERVER_ROOM_GIB: f64 = 2.0;

/// The check lane's largest one-crate demand, data plus WAL in MiB.
/// Measured 2026-12-15 (run 8887ce5e) in a dev-build worker, two test
/// threads as the lane runs them, max_wal_size 128 MB, a reading every 0.3
/// to 0.5 s off the server itself: boss-dispatcher 374 (21 databases),
/// boss-content 286, boss-views 224, the nine other crates with `postgres`
/// on by default 122 to 209. `cargo test -p boss-jobs` opens no database at
/// all (its 164 database targets need a feature that command leaves off)
/// and stood at 153 MiB with WAL at its default (run b80f6165).
///
/// WHAT DOES NOT FIT, by the same readings: those eleven crates in ONE
/// check (858 MiB), and boss-jobs beside a crate that turns its `postgres`
/// feature on, such as boss-cli (over 1647 MiB, 72 of 156 files in). Such a
/// check ends NOT JUDGED, DATABASE FULL, and is asked for crate by crate.
const CHECK_PEAK_MIB: f64 = 374.0;

/// The check lane's data volume is at least this many of those peaks.
const CHECK_PEAK_FACTOR: f64 = 1.5;

/// What the check lane's server takes beside its volumes, in MiB: anon,
/// shared buffers and kernel memory together peaked at 212 on one crate
/// and 265 on the eleven at once, 27 backends (the same readings, off the
/// container's own memory.stat).
const CHECK_SERVER_ROOM_MIB: f64 = 320.0;

/// w-1's memory, read from /proc/meminfo in the dev pod, which runs on
/// w-1 (MemTotal 65,735,920 kB, 2026-10-07). The dev session cannot get
/// nodes, so the kubelet's allocatable is not read; the pins below leave
/// a tenth of this for the kubelet's reservation and the node's own pods.
/// That tenth is an ASSUMPTION, not a reading, and the pin counts the
/// pods of this namespace only (review bc011e92, F8).
const W1_MEMORY_GIB: f64 = 62.69;

/// MemAvailable on w-1 with FIVE gates running, 44 GB (backlog 17f6170c,
/// the measurement the design quotes), in GiB.
const W1_AVAILABLE_UNDER_FIVE_GATES_GIB: f64 = 40.98;

fn read(rel: &str) -> String {
    let path = repo_root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// A memory or storage quantity in GiB. `Gi` and `Mi` are the units these
/// manifests use; any other is a red naming it, never a zero.
fn gib(quantity: &str) -> f64 {
    let q = quantity.trim();
    if let Some(n) = q.strip_suffix("Gi") {
        n.parse().unwrap_or_else(|e| panic!("quantity {q}: {e}"))
    } else if let Some(n) = q.strip_suffix("Mi") {
        n.parse::<f64>()
            .unwrap_or_else(|e| panic!("quantity {q}: {e}"))
            / 1024.0
    } else {
        panic!("a quantity in a unit this pin does not read: {q}")
    }
}

fn items(node: Option<&Node>) -> Vec<&Node> {
    match node.map(|n| &n.value) {
        Some(Value::Seq(items)) => items.iter().collect(),
        _ => Vec::new(),
    }
}

fn text<'a>(node: &'a Node, key: &str) -> Option<&'a str> {
    node.get(key).and_then(Node::str)
}

/// Every container of a pod spec, init containers (where a native sidecar
/// lives) included.
fn containers(pod: &Node) -> Vec<&Node> {
    items(pod.get("initContainers"))
        .into_iter()
        .chain(items(pod.get("containers")))
        .collect()
}

fn env<'a>(container: &'a Node, name: &str) -> Option<&'a str> {
    items(container.get("env"))
        .into_iter()
        .find(|e| text(e, "name") == Some(name))
        .and_then(|e| text(e, "value"))
}

/// A container that runs a Postgres SERVER whose data nobody will read
/// again: it names a data directory and turns durability off.
fn is_throwaway_postgres(container: &Node) -> bool {
    env(container, "PGDATA").is_some()
        && items(container.get("args"))
            .iter()
            .any(|a| a.str() == Some("fsync=off"))
}

/// The pod volume a container's `PGDATA` sits on: the mount whose path is
/// the longest prefix of the data directory.
fn pgdata_volume<'a>(pod: &'a Node, container: &Node) -> &'a Node {
    let data = env(container, "PGDATA").expect("the caller checked PGDATA");
    let mount = items(container.get("volumeMounts"))
        .into_iter()
        .filter(|m| {
            text(m, "mountPath").is_some_and(|p| {
                data == p || data.starts_with(&format!("{}/", p.trim_end_matches('/')))
            })
        })
        .max_by_key(|m| text(m, "mountPath").map_or(0, str::len))
        .unwrap_or_else(|| {
            panic!(
                "PGDATA {data} is under no volume mount: it would be the container's writable \
                 layer, which is the install disk"
            )
        });
    let name = text(mount, "name").expect("a mount names its volume");
    items(pod.get("volumes"))
        .into_iter()
        .find(|v| text(v, "name") == Some(name))
        .unwrap_or_else(|| panic!("volume {name} is mounted and not declared"))
}

fn memory(container: &Node, which: &str) -> f64 {
    let q = container
        .path(&["resources", which, "memory"])
        .and_then(Node::str)
        .unwrap_or_else(|| {
            panic!(
                "container {:?} declares no memory {which}",
                text(container, "name")
            )
        });
    gib(q)
}

fn size_limit(volume: &Node) -> f64 {
    gib(volume
        .path(&["emptyDir", "sizeLimit"])
        .and_then(Node::str)
        .unwrap_or_else(|| {
            panic!(
                "volume {:?} has no sizeLimit: a tmpfs without one is as large as the pod's \
                 memory limit, so leaked scratch databases take the node's memory",
                text(volume, "name")
            )
        }))
}

/// A Job file's pod spec, read with the estate's YAML reader — which
/// REFUSES a shape it does not read rather than reading it as empty.
fn job_pod(rel: &str) -> Node {
    let docs = rbac::parse_stream(rel, &read(rel)).unwrap_or_else(|e| panic!("{e}"));
    docs.into_iter()
        .find(|d| text(d, "kind") == Some("Job"))
        .and_then(|job| job.path(&["spec", "template", "spec"]).cloned())
        .unwrap_or_else(|| panic!("{rel} carries no Job with a pod template"))
}

fn runner_pod() -> Node {
    job_pod(RUNNER)
}

/// What the memory-backed volumes a container mounts may hold, in GiB:
/// every one is charged to it.
fn memory_volumes(pod: &Node, container: &Node) -> f64 {
    let mounted: Vec<&str> = items(container.get("volumeMounts"))
        .into_iter()
        .filter_map(|m| text(m, "name"))
        .collect();
    items(pod.get("volumes"))
        .into_iter()
        .filter(|v| text(v, "name").is_some_and(|n| mounted.contains(&n)))
        .filter(|v| v.path(&["emptyDir", "medium"]).and_then(Node::str) == Some("Memory"))
        .map(size_limit)
        .sum()
}

fn named<'a>(pod: &'a Node, name: &str) -> &'a Node {
    containers(pod)
        .into_iter()
        .find(|c| text(c, "name") == Some(name))
        .unwrap_or_else(|| panic!("the pod has no container named {name}"))
}

/// THE DATA DIRECTORY IS NOT ON THE INSTALL DISK.
#[test]
fn the_gate_postgres_data_directory_is_a_bounded_memory_volume() {
    let pod = runner_pod();
    let pg = named(&pod, "postgres");
    assert!(
        is_throwaway_postgres(pg),
        "{RUNNER}: the postgres sidecar no longer reads as a server with durability off — \
         this pin's subject moved, and so did the reason its data may live in memory"
    );
    let volume = pgdata_volume(&pod, pg);
    assert_eq!(
        volume.path(&["emptyDir", "medium"]).and_then(Node::str),
        Some("Memory"),
        "{RUNNER}: the gate's PGDATA volume `{}` must be `emptyDir: {{medium: Memory, …}}`. \
         A plain emptyDir is a directory on the node's EPHEMERAL — the install disk, beside \
         the dev pod's builders — and a gate's 30-minute test check wrote there with 40 to \
         143 ms write await while builders compiled (backlog 17f6170c). The fallback, if the \
         receipts show memory pressure, is the gate volume (a `runs/<pod>` subPath of the \
         `gate` claim), never EPHEMERAL again",
        text(volume, "name").unwrap_or("?")
    );
    let limit = size_limit(volume);
    assert!(
        limit >= SAFETY_FACTOR * ORDINARY_PEAK_GIB,
        "the PGDATA volume's sizeLimit is {limit} GiB, under {SAFETY_FACTOR} x the ordinary \
         gate's {ORDINARY_PEAK_GIB} GiB peak. At the limit Postgres gets `No space left on \
         device` and every DB-backed test after it fails, and that run is recorded `failed` \
         (the receipt marks the volume full; nothing rewrites the verdict): a limit near the \
         peak turns a gate into a red on a correct branch"
    );
    assert!(
        LARGEST_PEAK_GIB <= LARGEST_PEAK_SHARE * limit,
        "the largest data-directory peak on the receipts, {LARGEST_PEAK_GIB} GiB, is over \
         {LARGEST_PEAK_SHARE} of the {limit} GiB volume. Main's full gate ee119546 FILLED a \
         6Gi volume at that peak and went red with four boss-views test binaries out of space \
         (backlog 7423e9d8); David raised it to 8Gi once, as the one exception to 'raise no \
         bound' (89ffbed5 Q5). Past this, measure what fills it before raising it again"
    );
}

/// THE MEMORY IT CAN TAKE IS IN THE CONTAINER'S NUMBERS.
#[test]
fn the_postgres_container_is_sized_for_the_memory_its_volumes_take() {
    let pod = runner_pod();
    let pg = named(&pod, "postgres");
    let tmpfs = memory_volumes(&pod, pg);
    let data = size_limit(pgdata_volume(&pod, pg));
    assert!(
        tmpfs >= data && data > 0.0,
        "the memory volumes read ({tmpfs} GiB) do not include PGDATA ({data} GiB)"
    );
    let limit = memory(pg, "limits");
    assert!(
        limit >= tmpfs + SERVER_ROOM_GIB,
        "the postgres container's memory limit is {limit} GiB; its memory volumes may hold \
         {tmpfs} GiB and the server needs {SERVER_ROOM_GIB} GiB beside them. Below that sum \
         the kernel OOM-kills the database BEFORE the volume is full, the gate container \
         cannot see why, and the run reads as tests failing on a correct branch"
    );
    let request = memory(pg, "requests");
    assert!(
        request >= ORDINARY_PEAK_GIB + 0.5,
        "the postgres container requests {request} GiB of memory; the ordinary gate's data \
         directory peaks at {ORDINARY_PEAK_GIB} GiB on the receipts and the server asked \
         512Mi before its data moved to memory. A request under real use puts every ordinary \
         gate in the kubelet's 'usage exceeds request' class, first to be evicted under \
         memory pressure"
    );
    assert!(
        request <= limit,
        "request {request} GiB above limit {limit} GiB"
    );
}

/// THE BAYS FIT w-1's MEMORY, BY REQUEST AND AT THE WORST CASE. The same
/// arithmetic `a_gate_requests_what_the_new_layout_uses_and_the_bays_fit`
/// pins for disk: the gates station's bays, and the train gate is one of
/// them. It launched outside the bay bound once (0f4224bc) and this pin
/// counted `bays + 1`; gates.toml has counted trains inside the bays
/// since design 1e787fc2, and a live train gate (5e6de46c) occupied
/// `gate-bay-2` (design d9191675). Counting a fourth gate that cannot run
/// is what held the volume at 6Gi.
#[test]
fn the_bays_and_the_train_gate_fit_the_build_nodes_memory() {
    let pod = runner_pod();
    let gate_pod: f64 = containers(&pod)
        .into_iter()
        .map(|c| memory(c, "requests"))
        .sum();
    // w-1's own bays (design f0a10a23 D1: a bay is a node's), not the
    // station's total: a w-4 bay draws nothing of w-1's memory.
    let gates: toml::Value = toml::from_str(&read(GATES)).expect("gates.toml is TOML");
    let bays = gates["station"][0]["gate_hosts"]
        .as_array()
        .expect("gates.toml declares gate_hosts")
        .iter()
        .find(|h| h["node"].as_str() == Some("w-1"))
        .and_then(|h| h["bays"].as_integer())
        .expect("gates.toml declares w-1's bays") as f64;
    let dev_docs = rbac::parse_stream(DEV, &read(DEV)).unwrap_or_else(|e| panic!("{e}"));
    let dev: f64 = dev_docs
        .iter()
        .filter(|d| text(d, "kind") == Some("Deployment"))
        .filter_map(|d| d.path(&["spec", "template", "spec"]))
        .flat_map(containers)
        .map(|c| memory(c, "requests"))
        .sum();
    assert!(dev > 0.0, "the dev pod's memory requests were read ({DEV})");

    let gates = bays;
    let admitted = gates * gate_pod + dev;
    assert!(
        admitted <= 0.9 * W1_MEMORY_GIB,
        "{bays} bays, the train gate among them, at {gate_pod} GiB of memory requests \
         each, beside the dev pod's {dev:.2} GiB, is {admitted:.1} GiB of w-1's \
         {W1_MEMORY_GIB}: the last \
         gate would sit Pending and read as a running slot. (The bound is nine tenths of \
         MemTotal, standing in for an allocatable the dev session cannot read, and only \
         this namespace's pods are counted.)"
    );
    // The manifest's fixed FIFTH-gate claim is about five gate pods,
    // independently of the policy's configured bay count. Policy v11's
    // two bays made `gates + 1` count FOUR while calling it fifth
    // (9a460e74). Keep the admitted and worst-case budgets above/below,
    // and hold this literal five-pod claim to its own request arithmetic.
    let fifth = 5.0 * gate_pod + dev;
    let says_pending = read(RUNNER).contains("a FIFTH concurrent gate");
    assert_eq!(
        says_pending,
        fifth > 0.9 * W1_MEMORY_GIB,
        "{RUNNER} {} that a fifth concurrent gate would sit Pending, and by request five \
         gates beside the dev pod ask {fifth:.1} GiB of w-1's {W1_MEMORY_GIB} (bound: nine \
         tenths). Make the comment beside the `pgdata` volume say what the numbers say",
        if says_pending { "says" } else { "does not say" }
    );
    let worst = gates * size_limit(pgdata_volume(&pod, named(&pod, "postgres")));
    assert!(
        W1_AVAILABLE_UNDER_FIVE_GATES_GIB - worst >= 0.25 * W1_MEMORY_GIB,
        "{gates} gates each FILLING their PGDATA volume take {worst} GiB that cannot be \
         reclaimed; w-1 had {W1_AVAILABLE_UNDER_FIVE_GATES_GIB} GiB available under five \
         gates (backlog 17f6170c), and less than a quarter of the node would be left. Build \
         the fallback instead: PGDATA on the gate volume"
    );
}

/// THE CHECK LANE'S DATABASE CANNOT OUTGROW ITS LIMIT (backlog 9161d217,
/// review ce643188 F1). `boss check` renders this container at request =
/// limit once the `checks` row carries a host budget, so the template's
/// request IS the kernel's limit. At 1Gi under a 4Gi data volume and a
/// 1Gi /dev/shm the kernel would have killed the database first.
#[test]
fn the_check_lanes_postgres_volumes_fill_before_its_limit() {
    let pod = job_pod(CHECK);
    let pg = named(&pod, "postgres");
    assert!(is_throwaway_postgres(pg), "{CHECK}: this pin's subject");
    let data = size_limit(pgdata_volume(&pod, pg)) * 1024.0;
    let volumes = memory_volumes(&pod, pg) * 1024.0;
    assert!(volumes > data && data > 0.0, "/dev/shm is counted too");
    let limit = memory(pg, "limits") * 1024.0;
    assert_eq!(
        memory(pg, "requests") * 1024.0,
        limit,
        "{CHECK}: the budget renders the request as the limit, so the template says one number"
    );
    assert!(
        volumes + CHECK_SERVER_ROOM_MIB <= limit,
        "{CHECK}: the database's memory volumes may hold {volumes} MiB and its server needs \
         {CHECK_SERVER_ROOM_MIB} beside them, of a {limit} MiB limit. Past it the kernel kills \
         the database before a volume is full"
    );
    assert!(
        data >= CHECK_PEAK_FACTOR * CHECK_PEAK_MIB,
        "{CHECK}: the data volume is {data} MiB, under {CHECK_PEAK_FACTOR} times the largest \
         one-crate check measured, {CHECK_PEAK_MIB} MiB. A full volume is NOT JUDGED (check.rs, \
         database_full), so a volume near the peak is a lane that answers nothing"
    );
    // The WAL is in the data volume, and Postgres's default lets it take
    // 1 GB there before it recycles any.
    let wal: f64 = items(pg.get("args"))
        .iter()
        .filter_map(|a| a.str()?.strip_prefix("max_wal_size=")?.strip_suffix("MB"))
        .map(|mb| mb.parse().expect("a whole number of MB"))
        .next_back()
        .unwrap_or_else(|| panic!("{CHECK}: the server's max_wal_size is not set in MB"));
    assert!(
        CHECK_PEAK_MIB + wal <= data,
        "{CHECK}: {wal} MB of WAL beside a {CHECK_PEAK_MIB} MiB peak is over the {data} MiB \
         volume"
    );
}

/// EVERY POD THAT RUNS A THROWAWAY POSTGRES IS NAMED HERE. A second gate
/// template (the consist worker, a new runner) that brings its own
/// database on a plain emptyDir would put the writes this car removed
/// straight back on the install disk, with every pin above still green.
#[test]
fn every_job_that_runs_a_throwaway_postgres_keeps_its_data_in_memory() {
    let objects = rbac::estate().objects().unwrap_or_else(|e| panic!("{e}"));
    let mut seen = Vec::new();
    for object in &objects {
        let Some(pod) = object.pod_spec() else {
            continue;
        };
        for container in containers(pod)
            .into_iter()
            .filter(|c| is_throwaway_postgres(c))
        {
            let medium = pgdata_volume(pod, container)
                .path(&["emptyDir", "medium"])
                .and_then(Node::str)
                .unwrap_or("disk");
            seen.push(format!("{} {}: {medium}", object.kind, object.source));
        }
    }
    seen.sort();
    seen.dedup();
    // The dev pod is the one exception, and it is a Deployment, not a
    // gate: its sidecar is the builders' harness database, its scratch
    // databases accumulate across days (4,603 measured), and its pod
    // carries the operator's session — moving it is a decision about the
    // dev pod's memory, not this car's.
    let dev = seen
        .iter()
        .filter(|s| s.starts_with("Deployment ") && s.contains("boss-dev.yaml"))
        .count();
    // The check lane's Job (item 0ce148fc, design 71deb9bf) is the
    // second: a builder's `cargo test -p` with the gate's sidecar shape,
    // its data in memory like the gate's, so it adds no install-disk
    // writes either.
    let gates: Vec<&String> = seen.iter().filter(|s| s.starts_with("Job ")).collect();
    assert!(
        dev >= 1 && gates.len() == 2 && seen.len() == dev + 2,
        "the pods under infra/ that run a Postgres with durability off are expected to be \
         the gate Job, the check lane's Job and the dev pod; read {seen:?}. A new one is \
         argued here."
    );
    assert_eq!(
        gates,
        [
            &format!("Job {CHECK}: Memory"),
            &format!("Job {RUNNER}: Memory")
        ],
        "the gate Job's and the check lane Job's Postgres data must be memory-backed"
    );
    // The consist worker is a JSON template the conductor fills, outside
    // the YAML estate: it runs no database today.
    let consist: serde_json::Value =
        serde_json::from_str(&read(CONSIST)).unwrap_or_else(|e| panic!("{CONSIST}: {e}"));
    let images: Vec<String> = ["initContainers", "containers"]
        .iter()
        .flat_map(|k| {
            consist["spec"]["template"]["spec"][k]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .map(|c| c.to_string())
        .collect();
    assert!(
        !images.is_empty() && images.iter().all(|c| !c.contains("PGDATA")),
        "{CONSIST} now runs a Postgres: its data directory must be a bounded memory volume, \
         pinned the way the gate Job's is"
    );
}

/// THE NUMBER REACHES THE RECEIPT. The gate container mounts the data
/// volume read-only at the path it tells the collector about, so every
/// receipt says how full the volume got; without the mount the limit
/// above is an argument again.
#[test]
fn the_gate_container_can_read_how_full_the_data_volume_is() {
    let pod = runner_pod();
    let gate = named(&pod, "gate");
    let pg = named(&pod, "postgres");
    let volume = text(pgdata_volume(&pod, pg), "name").expect("named");
    let path = env(gate, "BOSS_GATE_PGDATA").unwrap_or_else(|| {
        panic!(
            "{RUNNER}: the gate container must set BOSS_GATE_PGDATA to where it mounts the \
             Postgres data volume — runtime-evidence.py reads the volume's use there"
        )
    });
    let mount = items(gate.get("volumeMounts"))
        .into_iter()
        .find(|m| text(m, "name") == Some(volume))
        .unwrap_or_else(|| panic!("the gate container does not mount `{volume}`"));
    assert_eq!(text(mount, "mountPath"), Some(path));
    assert_eq!(
        mount.get("readOnly").and_then(rbac::yaml_bool),
        Some(true),
        "the gate container reads the volume's size; code a gate runs must not be able to \
         write the database's files"
    );
    let collector = read("infra/gate-runner/runtime-evidence.py");
    assert!(
        collector.contains("BOSS_GATE_PGDATA"),
        "runtime-evidence.py no longer reads BOSS_GATE_PGDATA"
    );
    let run_sh: String = read("infra/gate-runner/run.sh")
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    let watcher: Vec<&str> = run_sh
        .lines()
        .filter(|l| l.contains("runtime-evidence.py watch \"$BOSS_GATE_RUNTIME_EVIDENCE\""))
        .collect();
    assert_eq!(
        watcher.len(),
        1,
        "run.sh must start the collector's watcher, once: a check boundary is all the \
         collector otherwise sees, and the test check is one 30-minute boundary"
    );
    // HEARD, NOT SILENCED (review bc011e92, F5). The collector moves its
    // own output onto the file the receipt reads back; a redirect here
    // would discard what a watcher that cannot start has to say, and a
    // dead watcher would read as one never started.
    assert!(
        !watcher[0].contains("/dev/null") && !watcher[0].contains('>'),
        "run.sh starts the watcher with its output redirected: `{}`. Leave it inherited — \
         runtime-evidence.py writes its start line and its first failed reading to \
         <journal>.watch itself, and the receipt carries them as \
         runtime_evidence.pgdata.watcher",
        watcher[0].trim()
    );
    assert!(
        collector.contains("def watcher_report(") && collector.contains("os.dup2("),
        "runtime-evidence.py no longer records what the watcher says about itself"
    );
    // THE COLLECTOR WRITES NO VERDICT (review bc011e92, F1). Its merge adds
    // runtime_evidence and nothing else; gate_pgdata_evidence.rs pins the
    // behaviour, this pins that no line of it assigns the receipt's word.
    let assigns: Vec<&str> = collector
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter(|l| l.contains("body[\"verdict\"]") || l.contains("refused_because"))
        .collect();
    assert!(
        assigns.is_empty(),
        "runtime-evidence.py touches the receipt's verdict: {assigns:?}. A full volume or an \
         OOM kill beside a red is co-occurrence, not cause, and a `refused` is relaunched \
         without bound: the evidence goes on the receipt, the verdict stays gate.sh's"
    );
}
