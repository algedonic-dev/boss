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
//! (backlog 9161d217), and it was false on w-2, so it is not asserted. The host's row states
//! the answer instead (`dev_pod_fits_beside_full_rows`), and the second test
//! holds each answer to the arithmetic, so a `false` cannot outlive its
//! repair nor a `true` outlive its truth. The repair is a decision: where
//! the dev pod stands, or what w-4 admits.
//!
//! tree-wide pin — it reads station rows, manifests and the worker program
//! under infra/, which no changed-file map attributes to this crate, so
//! every scoped gate runs it whatever its scope (`tree_wide_pins` in
//! infra/gate.sh).

use std::collections::{BTreeMap, BTreeSet};

use boss_jobs::StationSpec;
use boss_jobs::resources::Quantity;
use boss_testing::rbac::{self, Node, Value};
use boss_testing::repo_root;

const HOSTS: &str = "infra/estate/build-host-load.toml";
const RUNNER: &str = "infra/gate-runner/gate-runner.yaml";
const CHECK: &str = "infra/check-lane/check-lane.yaml";
const DEV: &str = "infra/cluster/manifests/boss-dev.yaml";
const CRAWL: &str = "infra/cluster/manifests/boss-playground-crawl.yaml";
const SHEET: &str = "infra/cluster/manifests/boss-recovery-sheet.yaml";
const CONSIST: &str = "infra/consist-worker/job.json";
const ESTATE: &str = "infra/estate/estate.toml";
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

/// The pod spec of the one CronJob in `rel`.
fn pod_in_cron(rel: &str) -> Node {
    let found = rbac::read_stream(rel, &read(rel)).unwrap_or_else(|e| panic!("{e}"));
    let pods: Vec<&Node> = found
        .iter()
        .filter(|o| o.kind == "CronJob")
        .filter_map(|o| o.pod_spec())
        .collect();
    assert_eq!(pods.len(), 1, "{rel} defines one CronJob");
    pods[0].clone()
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

/// The pod spec of the conductor's consist worker. No rendered manifest
/// carries it: the conductor creates one for each train it assembles, from
/// this template (consist_job.rs). JSON on one line is a flow mapping, which
/// the manifest reader reads.
fn consist_worker() -> Node {
    let job: serde_json::Value =
        serde_json::from_str(&read(CONSIST)).unwrap_or_else(|e| panic!("{CONSIST}: {e}"));
    let spec = job["spec"]["template"]["spec"].to_string();
    let mut pods = rbac::parse_stream(CONSIST, &spec).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(pods.len(), 1, "{CONSIST} states one pod");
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

fn host_named(node: &str) -> Host {
    hosts()
        .into_iter()
        .find(|h| h.node == node)
        .unwrap_or_else(|| panic!("{node}'s reading"))
}

/// Every worker node and the labels a placement may ask of it, off the
/// estate registry's source: its role, and the `boss.dev/purpose` its notes
/// state. A worker stating none is a red, not a node with no label.
fn workers() -> Vec<(String, BTreeMap<String, String>)> {
    toml_of(ESTATE)["node"]
        .as_array()
        .expect("[[node]] rows")
        .iter()
        .filter(|n| n["role"].as_str() == Some("talos-worker"))
        .map(|n| {
            let id = n["id"].as_str().expect("an id").to_string();
            let purpose: String = n["notes"]
                .as_str()
                .and_then(|t| t.split_once("boss.dev/purpose="))
                .map(|(_, rest)| {
                    rest.chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                        .collect()
                })
                .unwrap_or_else(|| panic!("{ESTATE}: {id} states no boss.dev/purpose"));
            let labels = BTreeMap::from([
                ("kubernetes.io/hostname".to_string(), id.clone()),
                ("boss.dev/purpose".to_string(), purpose),
            ]);
            (id, labels)
        })
        .collect()
}

/// Whether the scheduler may place `pod` on a node carrying `labels`, by
/// what the pod REQUIRES. A preference keeps it off nothing.
fn may_stand_on(pod: &Node, labels: &BTreeMap<String, String>) -> bool {
    let selected = match pod.get("nodeSelector").map(|n| &n.value) {
        Some(Value::Map(all)) => all
            .iter()
            .all(|(k, v)| labels.get(k).map(String::as_str) == v.str()),
        _ => true,
    };
    let meets = |e: &Node| {
        let key = e.get("key").and_then(Node::str).expect("a key");
        let has = labels.get(key).map(String::as_str);
        let named = || {
            items(e.get("values"))
                .iter()
                .any(|v| has.is_some() && v.str() == has)
        };
        match e.get("operator").and_then(Node::str) {
            Some("In") => named(),
            Some("NotIn") => !named(),
            Some("Exists") => has.is_some(),
            Some("DoesNotExist") => has.is_none(),
            other => panic!("a placement by {other:?} is one this pin does not read"),
        }
    };
    let terms = items(pod.path(&[
        "affinity",
        "nodeAffinity",
        "requiredDuringSchedulingIgnoredDuringExecution",
        "nodeSelectorTerms",
    ]));
    selected
        && (terms.is_empty()
            || terms.iter().any(|t| {
                assert!(t.get("matchFields").is_none(), "matchFields is not read");
                items(t.get("matchExpressions")).into_iter().all(meets)
            }))
}

/// What one container of a rendered manifest asks: its request, else the
/// limit the API server copies there, else nothing.
fn stated(container: &Node) -> Request {
    let of = |which: &str| {
        ["requests", "limits"]
            .iter()
            .find_map(|k| container.path(&["resources", k, which]))
            .and_then(Node::str)
    };
    Request {
        cpu: of("cpu").map_or(0.0, cores),
        memory: of("memory").map_or(0.0, gib),
    }
}

/// Every pod of the converge's rendered manifests that may stand on `node`,
/// and one consist worker where it may, all of them at once, and their
/// names. The dev pod is left out: each test adds it by name. A pod asking
/// nothing adds nothing and is not named.
fn placeable_on(node: &str, estate: &rbac::Estate) -> (Request, String) {
    let labels = workers()
        .into_iter()
        .find(|(id, _)| id == node)
        .unwrap_or_else(|| panic!("{node} is a worker of {ESTATE}"))
        .1;
    let mut sum = Request::default();
    let mut names = Vec::new();
    let consist = consist_worker();
    if may_stand_on(&consist, &labels) {
        let asks = pod_request(&consist, None);
        assert!(asks != Request::default(), "{CONSIST} asks for something");
        sum = sum.plus(asks);
        names.push(format!(
            "one consist worker {:.2} vCPU {:.2}Gi",
            asks.cpu, asks.memory
        ));
    }
    for instance in &estate.instances {
        for object in estate
            .objects_in(instance)
            .unwrap_or_else(|e| panic!("{e}"))
        {
            let Some(pod) = object.pod_spec() else {
                continue;
            };
            if (object.kind == "Deployment" && object.name == "boss-dev")
                || !may_stand_on(pod, &labels)
            {
                continue;
            }
            let ordinary = items(pod.get("containers"))
                .into_iter()
                .map(stated)
                .fold(Request::default(), Request::plus);
            let one = items(pod.get("initContainers"))
                .into_iter()
                .inspect(|c| {
                    assert!(c.get("restartPolicy").is_none(), "a sidecar: {object:?}");
                })
                .map(stated)
                .fold(ordinary, Request::larger);
            let copies: u32 = object
                .root
                .path(&["spec", "replicas"])
                .and_then(Node::str)
                .map_or(1, |n| n.parse().expect("replicas is a number"));
            if copies > 0 && one != Request::default() {
                sum = sum.plus(one.times(copies));
                names.push(format!(
                    "{instance}/{} x{copies} {:.2} vCPU {:.2}Gi",
                    object.name, one.cpu, one.memory
                ));
            }
        }
    }
    (sum, format!("[{}]", names.join(", ")))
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
    // host is a red until its reading is taken. That includes w-2, whose 3
    // it holds only for the check lane (engineering v12, backlog 9161d217).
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
    full_with_rows(host, &stations())
}

fn full_with_rows(host: &Host, rows: &[StationSpec]) -> (Request, String) {
    let gate = pod_request(&pod_in(RUNNER, "Job"), None);
    let gates = gates_on(rows, &host.node, gate);
    let workers = worker_claims_on(rows, &host.node);
    // The lane's one pod stands on the host its row BUDGETS; a host it only
    // reserves (w-2, checks v3) seats none (`lane_from` in check.rs).
    let budgets = &row(rows, "checks").host_budgets;
    let seated = budgets.is_empty() || budgets.contains_key(&format!("host:{}", host.node));
    let lane = held_by(rows, "checks", &host.node)
        .filter(|_| seated)
        .map(|held| {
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
            match budgets.get(&format!("host:{}", host.node)) {
                Some(budget) => Request {
                    memory: f64::from(budget.memory_mib.get()) / 1024.0,
                    ..r
                },
                None => r,
            }
        });
    // Control: no host can pass on an empty read. A host the gates hold a
    // share of admits gates and workers; one they do not is here only for
    // the check lane engineering hands it whole (w-2, engineering v12),
    // seated there or, since checks v3, only reserved.
    if held_by(rows, "gates", &host.node).is_some() {
        assert!(
            gates > 0 && workers > 0,
            "{} admits gates ({gates}) and workers ({workers})",
            host.node
        );
    } else {
        assert!(
            held_by(rows, "checks", &host.node).is_some() && gates == 0 && workers == 0,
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

/// Checks v6 restores the v4 reservation after three w-1 checks ended
/// at fetch (a4c04c2b). The generic host sum checks w-2 with its check
/// and w-1 with five workers, the trial of backlog 9dda3cad: five at
/// 2 vCPU and 4Gi ask what four at 2.5 and 5Gi asked.
#[test]
fn the_check_lane_leaves_every_worker_claim_on_w_1_to_builders() {
    let rows = stations();
    let checks = row(&rows, "checks");
    let held: Vec<_> = checks.allocation.keys().map(String::as_str).collect();
    let budgeted: Vec<_> = checks.host_budgets.keys().map(String::as_str).collect();
    assert_eq!(held, ["host:w-2"]);
    assert_eq!(budgeted, ["host:w-2"]);
    assert_eq!(worker_claims_on(&rows, "w-1"), 5);
}

/// Keep the w-1 placement safety tests on the v5 shape while the live
/// row seats the check on w-2. The w-2 reservation makes earlier launchers
/// refuse this two-host shape instead of launching beside unseen workers.
fn rows_with_check_beside_builders() -> Vec<StationSpec> {
    let mut rows = stations();
    let checks = rows
        .iter_mut()
        .find(|s| s.name == "checks")
        .expect("checks");
    let budget = std::mem::take(&mut checks.host_budgets)
        .into_values()
        .next()
        .expect("the check lane's budget");
    checks.host_budgets.insert("host:w-1".into(), budget);
    checks
        .allocation
        .insert("host:w-1".into(), Quantity::from(5));
    checks
        .borrow_limit
        .insert("host:w-1".into(), Quantity::from(0));
    rows
}

/// WITH THE CHECK LANE ON w-1, NO GATE NEEDS ITS MEMORY (design
/// 7940f128 Q1, David 2026-12-24, amending b1559f5f Q1: "the fastest host
/// whose memory no gate reclaims"). At equal cores w-1 compiled 2.25x and
/// tested 2.7x as fast as w-2 (runs f33c0c54 and c2f9e92b, 2026-12-17/18).
/// A gate reclaims a check's memory only when the host cannot place the gate
/// beside it: the check ranks below the gates (PriorityClass boss-check), so
/// the scheduler preempts it, as gate-77503c4a did on w-4 on 2026-12-13,
/// when the rows there admitted more than w-4 held. So the lane's host is a
/// build host where everything the rows admit AT ONCE, the dev pod among
/// it, fits: no admitted gate then needs the check's room.
///
/// AND EVERY POD A MANIFEST LETS ONTO THAT HOST IS IN THE SUM (review
/// 3c9c026b F2). The nightly playground crawl asked 1.05 vCPU and 2.06Gi,
/// preferred a build node, and stood in no row and no sum: with it a legal
/// third gate needed 32.03 of 31.95 vCPU and 62.64 of 62.22Gi, and took
/// the check's room. So the pods are read off the manifests the converge
/// renders, by the placement each one states, and never listed here. One
/// pod comes from no manifest: the conductor's consist worker, about 2
/// minutes a train. It stood in no sum either, and its 0.25Gi was more than
/// the 0.07 the first repair left, so the nightly recovery sheet (0.5 vCPU,
/// 1Gi) gave up its build host as the crawl did.
#[test]
fn the_check_lane_stands_on_w_1_where_no_gate_needs_its_memory() {
    let rows = rows_with_check_beside_builders();
    // The host the lane is SEATED on: the one its row budgets.
    let lane: Vec<&str> = row(&rows, "checks")
        .host_budgets
        .keys()
        .filter_map(|pool| pool.strip_prefix("host:"))
        .collect();
    assert_eq!(lane, ["w-1"], "the checks row seats the lane on w-1 alone");
    // A `boss` built before check_host.rs looks at no worker, and refuses a
    // row only for naming two hosts. So the row that seats the lane beside
    // workers reserves a second host (item 275c78d1; checks v5).
    let held = row(&rows, "checks").allocation.keys();
    let held: Vec<_> = held.filter_map(|pool| pool.strip_prefix("host:")).collect();
    assert_eq!(
        held,
        ["w-1", "w-2"],
        "a checks row naming w-1 alone is launched by an old `boss` with no look at its workers"
    );
    let host = host_named("w-1");
    let (sum, said) = full_with_rows(&host, &rows);
    let with = sum.plus(pod_request(&pod_in(DEV, "Deployment"), None));
    let (others, names) = placeable_on("w-1", rbac::estate());
    let with = with.plus(others);
    println!(
        "{said}; with the dev pod and {names} {:.2} vCPU {:.2}Gi",
        with.cpu, with.memory
    );
    assert!(
        with.fits(host.allocatable) && host.says_dev_pod_fits,
        "w-1 cannot place everything its rows admit beside the dev pod and every pod a \
         manifest lets there, so a gate would reclaim the check's room. Count less, or place it \
         elsewhere — {said}; with the dev pod and {names} {:.2} vCPU {:.2}Gi",
        with.cpu,
        with.memory
    );
}

/// ONE WORKER MORE THAN THE ROWS FLOAT, WITH AND WITHOUT THE CHECK (review
/// 4627c18d F4). A worker's pod can outlive its claim, and the claim door
/// then grants the same room again. w-1 holds that third worker beside three
/// gates, the dev pod and everything a manifest lets there, but not beside
/// the check too. So a check and a third worker must never share it, in any
/// mix of old and new programs:
///
/// | `boss check` | controller | most on w-1 at once |
/// |---|---|---|
/// | old | any | no check: it refuses a row naming two hosts |
/// | new | old | no check: the record shows no controller that asks |
/// | new | new | the check and the two workers the rows float |
///
/// The worker's own client is no column: all of them run the one controller.
/// The rows of the table are held where they are decided: check.rs,
/// check_host.rs and dev-build_test.py's WorkersBesideACheck.
#[test]
fn a_third_worker_fits_on_the_check_lanes_host_only_without_the_check() {
    let rows = rows_with_check_beside_builders();
    let host = host_named("w-1");
    let checks = row(&rows, "checks");
    let check = Request {
        cpu: held_by(&rows, "checks", "w-1").expect("the lane's cores"),
        memory: f64::from(checks.host_budgets["host:w-1"].memory_mib.get()) / 1024.0,
    };
    assert_eq!(worker_claims_on(&rows, "w-1"), 2);
    let worker = worker_request();
    // Three gates, two workers, the check, the dev pod, every manifest's pods.
    let rows_let = full_with_rows(&host, &rows)
        .0
        .plus(pod_request(&pod_in(DEV, "Deployment"), None))
        .plus(placeable_on("w-1", rbac::estate()).0);
    let third = rows_let.plus(worker);
    let no_check = Request {
        cpu: third.cpu - check.cpu,
        memory: third.memory - check.memory,
    };
    let said = format!(
        "of {:.2} vCPU {:.2}Gi: check and 2 workers {:.2} {:.2}, check and 3 {:.2} {:.2}, no \
         check and 3 {:.2} {:.2}",
        host.allocatable.cpu,
        host.allocatable.memory,
        rows_let.cpu,
        rows_let.memory,
        third.cpu,
        third.memory,
        no_check.cpu,
        no_check.memory
    );
    println!("{said}");
    assert!(rows_let.fits(host.allocatable), "{said}");
    assert!(no_check.fits(host.allocatable), "{said}");
    // The day this fits, the controller's guard is no longer needed.
    assert!(!third.fits(host.allocatable), "{said}");
}

/// THE NIGHTLY CRAWL AND THE RECOVERY SHEET STAND OFF THE BUILD HOSTS AND
/// STILL HAVE A NODE (review 3c9c026b F2). Each manifest refuses a node
/// labelled boss.dev/purpose=build, and w-2 holds both beside its daemons,
/// the other manifest pods. The nightly jobs outrank a check, so they can
/// take the check's room when w-3 cannot place them.
#[test]
fn the_nightly_browser_jobs_may_not_stand_on_a_build_host_and_fit_on_another() {
    let estate = rbac::estate();
    for job in [CRAWL, SHEET] {
        let pod = pod_in_cron(job);
        let may: Vec<String> = workers()
            .into_iter()
            .filter(|(_, labels)| may_stand_on(&pod, labels))
            .map(|(node, _)| node)
            .collect();
        assert!(
            !may.contains(&"w-1".to_string()) && !may.contains(&"w-4".to_string()),
            "{job} may take a build host's room, which no row counts: {may:?}"
        );
        assert!(may.contains(&"w-2".to_string()), "{job}: {may:?}");
    }
    let host = host_named("w-2");
    // Both are pods w-2 admits, so they are in this sum.
    let (others, names) = placeable_on("w-2", estate);
    for job in [
        "boss-playground-crawl",
        "boss-recovery-sheet",
        "consist worker",
    ] {
        assert!(names.contains(job), "{job}: {names}");
    }
    let with = host.platform.plus(others);
    assert!(
        with.fits(host.allocatable),
        "w-2's platform pods with {names} {:.2} vCPU {:.2}Gi",
        with.cpu,
        with.memory
    );
    // CONTROL: the manifest as it was, which preferred a build node and
    // refused none, is seen on w-1 and overfills it.
    let text = estate
        .files
        .iter()
        .find(|f| f.label.ends_with("/boss-playground-crawl.yaml"))
        .expect("the crawl's manifest is rendered");
    let was = estate.edited(
        &text.label,
        "{key: boss.dev/purpose, operator: NotIn, values: [\"build\"]}",
        "{key: node-role.kubernetes.io/control-plane, operator: DoesNotExist}",
    );
    let (before, after) = (placeable_on("w-1", &was), placeable_on("w-1", estate));
    assert!(before.1.contains("boss-playground-crawl"), "{}", before.1);
    assert!(!after.1.contains("boss-playground-crawl"), "{}", after.1);
    let w1 = host_named("w-1");
    let dev = pod_request(&pod_in(DEV, "Deployment"), None);
    assert!(!full(&w1).0.plus(dev).plus(before.0).fits(w1.allocatable));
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
