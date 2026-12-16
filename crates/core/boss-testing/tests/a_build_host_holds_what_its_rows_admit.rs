//! What the station rows admit to a build host fits that host, in CPU and
//! in memory, beside the platform's own pods (backlog ef0c2ab9).
//!
//! WHY. The rows book a host's vCPU and nothing else: a pool has one unit
//! (infra/platform/pools/host+w-1.toml). From 2026-12-12 20:31Z three
//! workers were admitted onto w-4 and refused by the scheduler,
//! "Insufficient memory", with every pin green. The CPU pins
//! (`the_engineering_allocations_are_the_manifests_numbers`,
//! `every_build_node_is_a_host_engineering_reserves_for_builders`) hold the
//! rows to the box's raw cores, and the one memory pin
//! (`the_bays_and_the_train_gate_fit_the_build_nodes_memory`) counts gates
//! and the dev pod on w-1 alone: no worker, no check, no w-4 (ef7e386a).
//!
//! WHAT IS HELD. For each host of infra/estate/build-host-load.toml, the
//! pods its rows admit AT ONCE: its gates, the check lane's one pod, and
//! one worker per worker claim engineering floats there. Each request is
//! read from the file that defines the pod, and the platform's own pods and
//! the allocatable from that file's readings.
//!
//! THE DEV POD IS WHERE THE ROWS DO NOT FIT, and no test here says they do.
//! Its manifest prefers a build node and names neither one, so any roll may
//! put it on w-1 or w-4. The rows were sized with it on w-1 (engineering.toml
//! version 9); a roll on 2026-12-12 12:38Z put it on w-4. Written first as
//! "every build host has room for the dev pod beside what its rows admit",
//! the second test was RED on w-4: 21.04 of 19.95 vCPU and 36.57 of 30.5Gi.
//! It stayed false on w-4 until checks v2 moved the check lane to w-2
//! (backlog 9161d217), and it is false on w-2, so it is not asserted. The host's row states
//! the answer instead (`dev_pod_fits_beside_full_rows`), and the second test
//! holds each answer to the arithmetic, so a `false` cannot outlive its
//! repair nor a `true` outlive its truth. The repair is a decision: where
//! the dev pod stands, or what w-4 admits.
//!
//! tree-wide pin — it reads station rows, manifests and the worker program
//! under infra/, which no changed-file map attributes to this crate, so
//! every scoped gate runs it whatever its scope (`tree_wide_pins` in
//! infra/gate.sh).

use std::collections::BTreeSet;

use boss_jobs::StationSpec;
use boss_testing::rbac::{self, Node, Value};
use boss_testing::repo_root;

const HOSTS: &str = "infra/estate/build-host-load.toml";
const RUNNER: &str = "infra/gate-runner/gate-runner.yaml";
const CHECK: &str = "infra/check-lane/check-lane.yaml";
const DEV: &str = "infra/cluster/manifests/boss-dev.yaml";
const WORKER: &str = "infra/dev/dev-build.py";

/// What the scheduler counts a pod by: cores, and GiB of memory.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Request {
    cpu: f64,
    memory: f64,
}

impl Request {
    fn plus(self, other: Request) -> Request {
        Request {
            cpu: self.cpu + other.cpu,
            memory: self.memory + other.memory,
        }
    }

    fn times(self, n: u32) -> Request {
        Request {
            cpu: self.cpu * f64::from(n),
            memory: self.memory * f64::from(n),
        }
    }

    fn larger(self, other: Request) -> Request {
        Request {
            cpu: self.cpu.max(other.cpu),
            memory: self.memory.max(other.memory),
        }
    }

    fn fits(self, room: Request) -> bool {
        self.cpu <= room.cpu && self.memory <= room.memory
    }
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo_root().join(rel)).unwrap_or_else(|e| panic!("reading {rel}: {e}"))
}

fn toml_of(rel: &str) -> toml::Table {
    read(rel).parse().unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// A CPU quantity in cores: `4`, `250m`.
fn cores(q: &str) -> f64 {
    let (number, scale) = match q.trim().strip_suffix('m') {
        Some(milli) => (milli, 1000.0),
        None => (q.trim(), 1.0),
    };
    let n: f64 = number
        .parse()
        .unwrap_or_else(|e| panic!("CPU quantity {q}: {e}"));
    n / scale
}

/// A memory quantity in GiB. Any unit but these two is a red naming it,
/// never a zero.
fn gib(q: &str) -> f64 {
    let (number, scale) = if let Some(n) = q.trim().strip_suffix("Gi") {
        (n, 1.0)
    } else if let Some(n) = q.trim().strip_suffix("Mi") {
        (n, 1024.0)
    } else {
        panic!("memory quantity {q} is in a unit this pin does not read")
    };
    let n: f64 = number
        .parse()
        .unwrap_or_else(|e| panic!("memory quantity {q}: {e}"));
    n / scale
}

fn items(node: Option<&Node>) -> Vec<&Node> {
    match node.map(|n| &n.value) {
        Some(Value::Seq(items)) => items.iter().collect(),
        _ => Vec::new(),
    }
}

/// One container's request. `lane_cpu` is what `boss check` puts in place of
/// the check manifest's `$CHECK_CPU`.
fn request_of(container: &Node, lane_cpu: Option<f64>) -> Request {
    let name = container.get("name").and_then(Node::str).unwrap_or("?");
    let of = |which: &str| {
        container
            .path(&["resources", "requests", which])
            .and_then(Node::str)
            .unwrap_or_else(|| panic!("container {name} requests no {which}"))
    };
    let cpu = match of("cpu") {
        "$CHECK_CPU" => lane_cpu.expect("only the check lane's manifest carries $CHECK_CPU"),
        q => cores(q),
    };
    Request {
        cpu,
        memory: gib(of("memory")),
    }
}

/// What the scheduler reserves for a pod: its containers with its sidecars
/// (init containers that restart Always), or any one ordinary init container
/// with the sidecars started before it, whichever is larger.
fn pod_request(pod: &Node, lane_cpu: Option<f64>) -> Request {
    let mut sidecars = Request::default();
    let mut starting = Request::default();
    for c in items(pod.get("initContainers")) {
        let r = request_of(c, lane_cpu);
        if c.get("restartPolicy").and_then(Node::str) == Some("Always") {
            sidecars = sidecars.plus(r);
            starting = starting.larger(sidecars);
        } else {
            starting = starting.larger(sidecars.plus(r));
        }
    }
    let containers = items(pod.get("containers"));
    assert!(!containers.is_empty(), "a pod with no container was read");
    containers
        .into_iter()
        .map(|c| request_of(c, lane_cpu))
        .fold(sidecars, Request::plus)
        .larger(starting)
}

/// The pod spec of the one `kind` in `rel`.
fn pod_in(rel: &str, kind: &str) -> Node {
    let mut pods: Vec<Node> = rbac::parse_stream(rel, &read(rel))
        .unwrap_or_else(|e| panic!("{e}"))
        .iter()
        .filter(|d| d.get("kind").and_then(Node::str) == Some(kind))
        .filter_map(|d| d.path(&["spec", "template", "spec"]).cloned())
        .collect();
    assert_eq!(pods.len(), 1, "{rel} defines one {kind}");
    pods.remove(0)
}

/// A dev-build worker's request: the two containers infra/dev/dev-build.py
/// gives its Job, each a `"requests": {"cpu": …, "memory": …}` of the
/// program's own source.
fn worker_request() -> Request {
    let source = read(WORKER);
    let found: Vec<Request> = source
        .lines()
        .filter_map(|l| l.split_once(r#""requests": {"cpu": ""#).map(|(_, r)| r))
        .map(|rest| {
            let (cpu, rest) = rest.split_once('"').expect("a closed cpu quantity");
            let memory = rest
                .split_once(r#""memory": ""#)
                .and_then(|(_, m)| m.split_once('"'))
                .unwrap_or_else(|| panic!("{WORKER}: a cpu request with no memory: {rest}"))
                .0;
            Request {
                cpu: cores(cpu),
                memory: gib(memory),
            }
        })
        .collect();
    assert_eq!(
        found.len(),
        2,
        "{WORKER} requests for a worker and its database: {found:?}"
    );
    found.into_iter().fold(Request::default(), Request::plus)
}

struct Host {
    node: String,
    allocatable: Request,
    /// The platform's own standing pods there.
    platform: Request,
    /// The row's own answer, held true by the second test.
    says_dev_pod_fits: bool,
}

/// A whole or fractional TOML number; anything else is a red naming it.
fn number(table: &toml::Table, key: &str) -> f64 {
    match &table[key] {
        toml::Value::Float(f) => *f,
        toml::Value::Integer(i) => {
            f64::from(i32::try_from(*i).unwrap_or_else(|e| panic!("{key}: {e}")))
        }
        other => panic!("{key} is no number: {other}"),
    }
}

fn hosts() -> Vec<Host> {
    let reading = |t: &toml::Value| {
        let t = t.as_table().expect("a table of cpu and memory_gib");
        Request {
            cpu: number(t, "cpu"),
            memory: number(t, "memory_gib"),
        }
    };
    let hosts: Vec<Host> = toml_of(HOSTS)["host"]
        .as_array()
        .expect("[[host]] rows")
        .iter()
        .map(|h| {
            for source in ["read_at", "read_from"] {
                assert!(
                    h[source].as_str().is_some_and(|s| !s.is_empty()),
                    "a reading names its {source}: {h}"
                );
            }
            Host {
                node: h["node"].as_str().expect("a node").to_string(),
                allocatable: reading(&h["allocatable"]),
                platform: h["pod"]
                    .as_array()
                    .expect("the platform's pods on a host are read, never assumed none")
                    .iter()
                    .map(reading)
                    .fold(Request::default(), Request::plus),
                says_dev_pod_fits: h["dev_pod_fits_beside_full_rows"]
                    .as_bool()
                    .expect("true or false"),
            }
        })
        .collect();
    // Every host engineering reserves is here, and no other: a third build
    // host is a red until its reading is taken. That includes w-2, which it
    // reserves only for the check lane (engineering v12, backlog 9161d217).
    let booked: BTreeSet<String> = row(&stations(), "engineering")
        .allocation
        .keys()
        .filter_map(|pool| pool.strip_prefix("host:").map(str::to_string))
        .collect();
    assert_eq!(
        hosts
            .iter()
            .map(|h| h.node.clone())
            .collect::<BTreeSet<_>>(),
        booked,
        "{HOSTS} reads exactly the hosts engineering reserves"
    );
    hosts
}

fn stations() -> Vec<StationSpec> {
    boss_jobs::seed_loader::load_stations(boss_jobs::station_seed::platform_stations_path())
        .expect("the station bundle loads")
}

fn row<'a>(rows: &'a [StationSpec], name: &str) -> &'a StationSpec {
    rows.iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("a {name} row"))
}

/// How many whole pods of `each` cores `held` cores admit.
fn whole(held: f64, each: f64) -> u32 {
    let mut n = 0;
    while f64::from(n + 1) * each <= held {
        n += 1;
    }
    n
}

/// What `station` holds of `node`, in cores; nothing where its row
/// reserves none.
fn held_by(rows: &[StationSpec], station: &str, node: &str) -> Option<f64> {
    row(rows, station)
        .allocation
        .get(&format!("host:{node}"))
        .map(|q| cores(&q.to_string()))
}

/// The gates `node` admits: the whole gate pods the gates station's share
/// of it covers.
fn gates_on(rows: &[StationSpec], node: &str, gate: Request) -> u32 {
    whole(held_by(rows, "gates", node).unwrap_or(0.0), gate.cpu)
}

/// The worker claims engineering's float of `node` admits, from the books
/// the claim door keeps. A float that is no whole number of claims admits
/// its whole part.
fn worker_claims_on(rows: &[StationSpec], node: &str) -> u32 {
    let pool = format!("host:{node}");
    let capacity = boss_jobs::pools::load_pools(boss_jobs::pools::platform_pools_path())
        .expect("the pool bundle loads")
        .into_iter()
        .find(|p| p.name == pool)
        .and_then(|p| match p.capacity {
            boss_jobs::pools::PoolCapacity::Configured { amount } => Some(amount.amount()),
            boss_jobs::pools::PoolCapacity::Unknown {} => None,
        })
        .unwrap_or_else(|| panic!("{pool} has a configured capacity"))
        .expect("a capacity reads as an amount");
    let float = boss_jobs::flow_resources::books(rows, &pool, &capacity, &[])
        .unwrap_or_else(|e| panic!("the books of {pool}: {e}"))
        .iter()
        .find(|l| l.station == "engineering")
        .expect("engineering keeps a book")
        .floating()
        .unwrap_or_else(|e| panic!("{pool}: {e}"))
        .to_string();
    let claim = boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
        .expect("the platform bundle parses")
        .iter()
        .find(|w| w.kind == "agent-run")
        .and_then(|w| w.steps.iter().find(|s| s.title == "building"))
        .and_then(|s| s.resources.as_ref())
        .and_then(|r| r.vcpu.as_ref())
        .map(|q| cores(&q.to_string()))
        .expect("agent-run's building bills a worker's vCPU");
    assert_eq!(
        worker_request().cpu,
        claim,
        "a worker pod requests the vCPU its claim books"
    );
    whole(cores(&float), claim)
}

/// Everything the rows admit to `host` at once, beside the platform's pods
/// there, and the sum spelled out for a reader of a red.
fn full(host: &Host) -> (Request, String) {
    let rows = stations();
    let gate = pod_request(&pod_in(RUNNER, "Job"), None);
    let gates = gates_on(&rows, &host.node, gate);
    let workers = worker_claims_on(&rows, &host.node);
    let lane = held_by(&rows, "checks", &host.node).map(|held| {
        // The verb gives the check container the row's amount less the
        // database sidecar's (infra/platform/stations/checks.toml).
        let pod = pod_in(CHECK, "Job");
        let db = items(pod.get("initContainers"))
            .into_iter()
            .find(|c| c.get("restartPolicy").and_then(Node::str) == Some("Always"))
            .map(|c| request_of(c, None).cpu)
            .expect("the check lane's database sidecar");
        let r = pod_request(&pod, Some(held - db));
        assert_eq!(r.cpu, held, "the check pod requests what the lane holds");
        // Since checks v2 (backlog 9161d217) the row's host budget, not the
        // template's literals, is the pod's memory: check.rs renders it as
        // the containers' requests and limits, the fetch stage alone within
        // it, then Postgres and the check summing to it.
        match row(&rows, "checks")
            .host_budgets
            .get(&format!("host:{}", host.node))
        {
            Some(budget) => Request {
                memory: f64::from(budget.memory_mib.get()) / 1024.0,
                ..r
            },
            None => r,
        }
    });
    // Control: no host can pass on an empty read. A host the gates hold a
    // share of admits gates and workers; one they do not is here only for
    // the check lane engineering hands it whole (w-2, engineering v12).
    if held_by(&rows, "gates", &host.node).is_some() {
        assert!(
            gates > 0 && workers > 0,
            "{} admits gates ({gates}) and workers ({workers})",
            host.node
        );
    } else {
        assert!(
            lane.is_some() && gates == 0 && workers == 0,
            "{} holds no gate, so it is here for the check lane alone: gates {gates}, workers \
             {workers}, check {lane:?}",
            host.node
        );
    }
    let parts = [
        ("platform pods".to_string(), host.platform),
        (format!("{gates} gate(s)"), gate.times(gates)),
        ("the check".to_string(), lane.unwrap_or_default()),
        (
            format!("{workers} worker(s)"),
            worker_request().times(workers),
        ),
    ];
    let sum = parts
        .iter()
        .map(|(_, r)| *r)
        .fold(Request::default(), Request::plus);
    let said = parts
        .iter()
        .map(|(what, r)| format!("{what} {:.2} vCPU {:.2}Gi", r.cpu, r.memory))
        .collect::<Vec<_>>()
        .join(" + ");
    (
        sum,
        format!(
            "{}: {said} = {:.2} of {:.2} vCPU, {:.2} of {:.2}Gi allocatable",
            host.node, sum.cpu, host.allocatable.cpu, sum.memory, host.allocatable.memory
        ),
    )
}

/// The gates counted per host are the gates station's whole capacity, so a
/// share that covers fewer pods than the station seats is a red here and
/// not a short sum below.
#[test]
fn the_gates_counted_on_each_host_are_the_gates_the_station_seats() {
    let rows = stations();
    let gate = pod_request(&pod_in(RUNNER, "Job"), None);
    let counted: u32 = hosts().iter().map(|h| gates_on(&rows, &h.node, gate)).sum();
    assert_eq!(
        row(&rows, "gates")
            .capacity
            .and_then(|c| u32::try_from(c).ok()),
        Some(counted)
    );
}

#[test]
fn a_build_host_holds_everything_its_rows_admit_at_once() {
    for host in hosts() {
        let (sum, said) = full(&host);
        println!("{said}");
        assert!(
            sum.fits(host.allocatable),
            "the rows admit more than the host can place, so a claim is granted and its pod is \
             refused by the scheduler — {said}"
        );
    }
}

/// Each host's row says whether the dev pod fits there beside everything the
/// rows admit, and says it truly. This is no pass for a host whose answer is
/// `false`: see the header.
#[test]
fn each_build_host_says_whether_the_dev_pod_fits_beside_its_full_rows() {
    let pod = pod_in(DEV, "Deployment");
    let affinity = pod.get("affinity").expect("the dev pod states an affinity");
    let named: BTreeSet<&str> = affinity
        .walk()
        .into_iter()
        .filter_map(|(_, n)| n.str())
        .collect();
    assert!(
        named.contains("boss.dev/purpose") && !named.contains("kubernetes.io/hostname"),
        "{DEV} prefers a build node and names none, which is why the question is asked of every \
         build host. A manifest that names one answers it: then assert that the dev pod FITS \
         there ({named:?})"
    );
    let dev = pod_request(&pod, None);
    for host in hosts() {
        let (sum, said) = full(&host);
        let with = sum.plus(dev);
        let said = format!(
            "{said}; with the dev pod ({:.2} vCPU {:.2}Gi) {:.2} vCPU {:.2}Gi",
            dev.cpu, dev.memory, with.cpu, with.memory
        );
        println!("{said}");
        assert_eq!(
            host.says_dev_pod_fits,
            with.fits(host.allocatable),
            "{HOSTS}: dev_pod_fits_beside_full_rows is not what the numbers say — {said}"
        );
    }
}
