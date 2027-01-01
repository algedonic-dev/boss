//! `boss brief <packet>` — the handover a builder is dispatched with:
//! the packet verbatim from the system of record, and the invariants
//! derived from the files that decide them.
//!
//! THE CASE (backlog cc9ddc5d, measured on this pipeline 2026-09-11).
//! About ten builder briefs were written in one session. Every one
//! restated the same invariants from memory — the gate's check list, the
//! uid to verify under, fixture paths, the push-before-check order, the
//! base check, the forbidden database, and `CARGO_BUILD_JOBS` — and
//! every one retyped them. That is CLAUDE.md §9a at its most expensive:
//! not a fact living twice but a fact living ten times, in prose nothing
//! can check.
//!
//! It had already cost. The uid invariant was WRONG IN ALL TEN: "verify
//! in a workspace owned by uid 65534" is not achievable on this pod,
//! because `CapEff` is 0xc0 — CAP_SETUID and CAP_SETGID, no CAP_CHOWN —
//! so `chown 65534` fails on /tmp, /scratch and /work alike. Three
//! builders resolved that three different ways in one day, because the
//! instruction named a requirement and not a method.
//!
//! And a second, separate damage: briefs SUMMARISED PACKETS from memory
//! instead of pointing at them. Two were materially wrong about the
//! packet's own defect class, and one was built around a code shape that
//! has zero instances on main.
//!
//! ## What this verb does about each
//!
//! Two halves, one for each measured failure.
//!
//! **The packet half** reads the packet live and prints every metadata
//! key VERBATIM AND UNTRUNCATED. This is the one thing it does that
//! `boss job get` deliberately does not: that verb FITS values to the
//! terminal, which is right for a list and wrong here, because a
//! truncated claim is exactly what sends a brief-writer back to memory
//! for the rest of the sentence. The contract is different, so the
//! renderer is separate — not a second copy of a shared one.
//!
//! **The invariant half** derives every statement from a file in the
//! tree and PRINTS THE FILE NEXT TO IT. Nothing here is a sentence
//! somebody typed about the gate: the uid and gid are read out of the
//! gate-runner manifest, the cargo bound out of the one env file that
//! holds it, the forbidden database out of `TestDb`'s own default, the
//! phase list out of `infra/gate.sh`'s `check` call sites, and the
//! pre-flight roster by ASKING `infra/gate.sh --roster` rather than
//! re-deriving what it already derives. A derivation cannot drift from
//! its authority; a paragraph can, and did, ten times.
//!
//! The method for the uid — the fact that was wrong every time — is not
//! described at all. It is a command: `infra/dev/as-gate-uid.sh`, which
//! has the target uid CREATE the workspace (the only route that works
//! without CAP_CHOWN) and prints what it did, so a receipt's `verified`
//! field can quote it instead of claiming it.
//!
//! **The rules half** (design c87fb59b car 2, backlog 39d0b528) prints
//! the profile's document from `infra/platform/documents/` after the
//! invariants — the same tree the invariants are derived from, read the
//! same way (`documents.rs`). Which profile is the step's own
//! `agent_profile`, projected from its Workflow row's `agent` block;
//! `builder` when it declares none. `boss dispatch` prints the same
//! rendering as its prompt, through the one `render`.
//!
//! Read-only, and it writes nothing. The packet read goes through
//! `crate::sor_client::api`, so it inherits the no-default `BOSS_JOBS_URL` rule and
//! is signed as the caller.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The lanes an invariant can be filed under, and a profile's document
/// declares which one it is briefed in (`lane:` in its front-matter,
/// `boss_cli::documents::lane_of`).
///
/// `car` is the lane that ships one: base, gate, push. `step` is the
/// lane whose deliverable is the step itself — it opens no worktree and
/// enters no gate, so the gate's phase list, uid, fixture paths and
/// probe-time rule are forty lines it cannot act on (backlog c8faa7f3,
/// measured on analyst run d5e0f287).
///
/// `tenant` is the lane that ships a car to ANOTHER repository — a
/// tenant repo an instance declares in `infra/cluster/instances.toml`
/// (design fd8b5143, backlog 6a34e9bc). It builds a branch like the car
/// lane, but in the tenant's tree, checked by `boss tenant check` rather
/// than by this tree's gate, so none of the car lane's forty lines
/// apply and the two it needs — which repo, and which instance answers
/// — are filed under it.
pub(crate) const LANE_CAR: &str = "car";
pub(crate) const LANE_STEP: &str = "step";
pub(crate) const LANE_TENANT: &str = "tenant";
pub(crate) const LANES: [&str; 3] = [LANE_CAR, LANE_STEP, LANE_TENANT];

/// The file that names each instance's tenant source — the ONE place a
/// tenant repo is spelled, read by the converge that delivers it and by
/// `merge-tenant-main.sh` that lands on it.
pub(crate) const INSTANCES: &str = "infra/cluster/instances.toml";

/// An instance whose tenant comes from a repository: `tenant_repo` and
/// the `tenant_ref` the converge delivers, under the instance's section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TenantSource {
    pub(crate) instance: String,
    pub(crate) repo: String,
    pub(crate) reference: String,
}

/// Every instance in `instances_toml` that names a tenant REPOSITORY,
/// in file order. The file is read the way its own header says every
/// reader reads it — one `key = "value"` per line under a `[section]`,
/// by the shell, not a TOML parser — so this reader takes the same
/// lines render-instance.sh does. An instance with a repo and no ref is
/// left out: the converge cannot deliver it, so no car can land on it.
pub(crate) fn tenant_sources(instances_toml: &str) -> Vec<TenantSource> {
    let mut out = Vec::new();
    let mut section: Option<(String, Option<String>, Option<String>)> = None;
    let flush = |s: Option<(String, Option<String>, Option<String>)>,
                 out: &mut Vec<TenantSource>| {
        if let Some((instance, Some(repo), Some(reference))) = s {
            out.push(TenantSource {
                instance,
                repo,
                reference,
            });
        }
    };
    for line in instances_toml.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            flush(section.take(), &mut out);
            section = Some((name.trim().to_string(), None, None));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().split('"').nth(1).map(str::to_string);
        if let Some(s) = section.as_mut() {
            match key.trim() {
                "tenant_repo" => s.1 = value.filter(|v| !v.is_empty()),
                "tenant_ref" => s.2 = value.filter(|v| !v.is_empty()),
                _ => {}
            }
        }
    }
    flush(section, &mut out);
    out
}

/// Where the dev pod keeps its checkout of a tenant repo: `/work/<name>`,
/// beside `/work/boss`. The name is the repo's own last segment.
pub(crate) fn tenant_checkout(repo: &str) -> String {
    format!("/work/{}", repo.rsplit('/').next().unwrap_or(repo))
}

/// Preserve the first declared pair's established checkout, while giving
/// every additional pair sharing its basename a distinct repo/ref identity.
/// The actual shell reader is held equal to this selection by runtime tests.
fn tenant_source_checkout(source: &TenantSource, sources: &[TenantSource]) -> String {
    let legacy = tenant_checkout(&source.repo);
    let primary = sources
        .iter()
        .find(|candidate| tenant_checkout(&candidate.repo) == legacy);
    if primary.is_some_and(|first| first.repo == source.repo && first.reference == source.reference)
    {
        return legacy;
    }
    format!(
        "/work/.tenant-checkouts/{}/{}",
        hex::encode(source.repo.as_bytes()),
        hex::encode(source.reference.as_bytes())
    )
}

/// How an invariant's lines RELATE to the file named beside them
/// (backlog c94ddc6f, 2026-09-19).
///
/// Until this, the only check on `authority` was that the named path
/// EXISTS; nothing asked whether the file had anything to do with the
/// text next to it. The base-check invariant carried a hand-typed
/// `git diff` command under a label naming `freshness.rs` — a file
/// that refuses a stale base but runs no such command — and that
/// derived-looking label misled TWO readers in ONE day into reporting
/// the defect's location as that file: the builder of 8d054cb2, and
/// the operator afterwards in a triage evidence field marked
/// `verified`.
///
/// Prose wearing derived clothes is the hole cc9ddc5d closed one level
/// up. Most invariants here really are read out of their authority, so
/// the reader cannot tell the one that is not — unless the rendering
/// says so, which is what this decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Grounding {
    /// The values this invariant SUBSTITUTED into its lines, each
    /// naming the file it was read out of. Every one is pinned to be
    /// present both in that file and in the lines printed, so the
    /// label cannot outlive the reading it claims.
    Derived(Vec<Reading>),
    /// The authority ENFORCES the rule; the sentences are ours. Marked
    /// in the rendered output with `WRITTEN_MARK`, because a written
    /// claim wearing a derived label is worse than one wearing none —
    /// a reader trusts it.
    Written,
}

/// What a `Written` invariant prints beside its authority. The file is
/// still named — it is the right file to go read — but the reader is
/// told the sentences did not come out of it.
pub(crate) const WRITTEN_MARK: &str = "— written here, not read from that file";

/// ONE SUBSTITUTED VALUE and the file it was read out of (backlog
/// d334116c, 2026-09-20).
///
/// An invariant names ONE authority, and until this every value it
/// printed rode under that one name. `verify as the gate` printed
/// `uid 65534 / gid 1500` beside `infra/dev/as-gate-uid.sh`: the
/// script contains `65534` four times and `1500` zero times, because
/// BOTH numbers are read at runtime out of the gate-runner manifest
/// (the script's own `ids()` awk pass over `$MANIFEST`). So under a
/// plain derived-looking label one number was checkable against the
/// named file and the other was not, and nothing said which.
///
/// That is the cc9ddc5d trap one layer in — the reader stops trusting
/// memory and trusts the label instead, and the label was right about
/// half of it. A value now carries its own source, the pin checks each
/// value against THAT file, and a source that is not the invariant's
/// authority is printed, so a mixed invariant reads as two
/// attributions rather than one misleading one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reading {
    /// The exact text substituted into the lines a reader sees.
    pub(crate) value: String,
    /// Repo-relative path of the file it came out of. Checked to
    /// exist and to contain `value`.
    pub(crate) from: String,
}

impl Reading {
    /// A value read out of `from`. Both halves are stated at the call
    /// site: the point of this type is that neither is inferred.
    pub(crate) fn read(from: &str, value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            from: from.to_string(),
        }
    }
}

/// How a reading whose source is NOT its invariant's authority is
/// printed, under the invariant's lines: the values, then their file.
pub(crate) fn foreign_source_line(values: &[String], from: &str) -> String {
    format!("({} read from {from})", values.join(", "))
}

/// One invariant a brief can reference instead of restating, and the
/// file in the tree that DECIDES it.
///
/// `authority` is repo-relative and is checked to exist: an invariant
/// whose authority is missing is not a weaker invariant, it is a
/// sentence, and this verb exists to stop printing those.
///
/// `lanes` is which readers it is TRUE FOR. An invariant printed to a
/// profile that cannot act on it is not free: it crowds out the rules
/// that profile does act on, and it teaches the reader to skim the
/// section (c8faa7f3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Invariant {
    pub(crate) name: &'static str,
    pub(crate) authority: String,
    pub(crate) lines: Vec<String>,
    pub(crate) lanes: Vec<&'static str>,
    pub(crate) grounding: Grounding,
}

/// The gate container's uid and gid, read from the gate-runner manifest.
///
/// Scoped to the container named `gate`: the postgres sidecar above it
/// runs as 999/999, and a scan that took the first `runAsUser` in the
/// file would confidently answer with the database's uid. Stops at the
/// next container so a third one added later cannot be read either.
pub(crate) fn gate_ids(manifest: &str) -> Option<(u32, u32)> {
    let mut uid = None;
    let mut gid = None;
    let mut inside = false;
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with("- name:") {
            if inside {
                break;
            }
            inside = t == "- name: gate";
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(v) = t.strip_prefix("runAsUser:") {
            uid = v.trim().parse().ok();
        } else if let Some(v) = t.strip_prefix("runAsGroup:") {
            gid = v.trim().parse().ok();
        }
    }
    Some((uid?, gid?))
}

/// The cargo job bound, read from `infra/dev/pod-build.env` — the one
/// file that holds it, and the file a builder sources rather than
/// retyping the number.
pub(crate) fn cargo_jobs(env_file: &str) -> Option<String> {
    env_file
        .lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("CARGO_BUILD_JOBS="))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// The manifest that DECLARES the dev pod's cgroup — the pod every
/// builder works in, and the ceiling a bare `cargo` drives to.
pub(crate) const DEV_MANIFEST: &str = "infra/cluster/manifests/boss-dev.yaml";

/// The door a HELD brief's local commands run through (backlog 9a37d9d8,
/// 2026-10-18): it reads the isolation selector again when the builder
/// RUNS the line, and refuses (exit 75) once one exists, because the
/// brief's own reading is as old as the brief.
pub(crate) const HELD_DOOR: &str = "infra/dev/run-while-held.sh";

/// The resource limits the dev container declares, verbatim — the
/// cgroup a builder is actually inside (backlog 28fc3a39, 2026-09-22).
///
/// Returned as the manifest's own line rather than parsed into numbers
/// and reassembled: the figure printed to a builder is then the same
/// string the declaration holds, so `Reading` can pin it against the
/// file and neither unit nor spelling can drift between them. The two
/// typed copies it replaces said 16 GiB where the manifest declares
/// 32Gi, and one of them said 8 CPU where it declares 16 — the pod was
/// resized for two builders and an operator (5ee0ff2a) and both copies
/// stayed at the old size.
///
/// Scoped to the container named `dev`, for the same reason `gate_ids`
/// is scoped: the postgres and reclaim sidecars declare limits of their
/// own, and a scan that took the first (or the last) would confidently
/// answer with a database's 4Gi.
pub(crate) fn pod_cgroup_limits(manifest: &str) -> Option<String> {
    let mut inside = false;
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with("- name:") {
            if inside {
                break;
            }
            inside = t == "- name: dev";
            continue;
        }
        if inside && t.starts_with("limits:") {
            return Some(t.to_string());
        }
    }
    None
}

/// The admin URL `TestDb` connects to by default — i.e. the one a test
/// reaches when nothing overrides it, which is the address a
/// `kubectl port-forward` turns into the production cluster database.
///
/// Read from the constant rather than stated, so the prohibition names
/// whatever `TestDb` actually binds today.
pub(crate) fn test_db_admin_url(test_db_rs: &str) -> Option<String> {
    test_db_rs
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("const DEFAULT_ADMIN_URL"))
        .and_then(|l| l.split('"').nth(1))
        .map(str::to_string)
}

/// The lint that counts the rows still in v1 words, and the ONE place the
/// two vocabularies are written (backlog 53abeb8d, David 2026-11-08). The
/// `paradigm` invariant reads its four assignments rather than restating
/// them, and the lint refuses a v2 station word `StationSpec` does not
/// carry, so the words a builder is told cannot drift from the rows.
pub(crate) const PARADIGM_LINT: &str = "infra/lint/rows-still-in-v1-words.sh";

/// Where the station rows are declared, one `<name>.toml` per row.
const STATION_ROWS: &str = "infra/platform/stations";

/// The value of a shell assignment `VAR="w1 w2"` written at the start of
/// a line, never a mention of it in a comment. `None` when absent or
/// empty: an empty vocabulary printed as a rule is a sentence about
/// nothing.
pub(crate) fn shell_word_list(src: &str, var: &str) -> Option<String> {
    let prefix = format!("{var}=\"");
    src.lines()
        .find_map(|l| l.strip_prefix(prefix.as_str()))
        .and_then(|rest| rest.split('"').next())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The departments as the tree has them TODAY: the station rows whose
/// `parent` is the root's `id` AND that name a `line` of their own, by
/// name, sorted. "Departments are just
/// the name now for the tier of stations under the Company station"
/// (David, 2026-11-08), so the list is read off `parent`, never kept.
/// Only active rows are read. The root is the one with an `id` and no
/// `parent`; any other count
/// is refused, as the platform seed refuses it.
///
/// A department names a `line` of its own (design c4854fd4). A row at
/// the root that names none is a queue the company hosts itself — the
/// person's queues since the executive desk dissolved into the root
/// (design 2910ec3d car 1, backlog 878fd1e7) — and no department.
pub(crate) fn tier_one_stations(repo: &Path) -> Result<Vec<String>> {
    let mut rows: Vec<(String, Option<String>, Option<String>, bool)> = Vec::new();
    let dir = repo.join(STATION_ROWS);
    for entry in std::fs::read_dir(&dir).with_context(|| format!("read {STATION_ROWS}"))? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let doc: toml::Value = toml::from_str(&std::fs::read_to_string(&path)?)
            .with_context(|| format!("{} does not parse", path.display()))?;
        let stations = doc
            .get("station")
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default();
        // The tree is the ACTIVE rows, as `station_tree::tree_rows` selects
        // them: a retired row kept in the declared files is history, not a
        // department today (review 4a4e8146 R1 on car 97ace7fb).
        rows.extend(stations.iter().filter_map(|s| {
            let field = |k: &str| s.get(k).and_then(|v| v.as_str()).map(str::to_string);
            if field("status").as_deref() != Some("active") {
                return None;
            }
            Some((
                field("name")?,
                field("id"),
                field("parent"),
                field("line").is_some(),
            ))
        }));
    }
    let roots: Vec<&String> = rows
        .iter()
        .filter(|(_, id, parent, _)| id.is_some() && parent.is_none())
        .filter_map(|(_, id, _, _)| id.as_ref())
        .collect();
    let [root] = roots.as_slice() else {
        bail!(
            "{STATION_ROWS} holds {} tree root(s); the tree has exactly one",
            roots.len()
        );
    };
    let mut tier: Vec<String> = rows
        .iter()
        .filter(|(_, _, parent, line)| *line && parent.as_ref() == Some(*root))
        .map(|(name, _, _, _)| name.clone())
        .collect();
    tier.sort();
    Ok(tier)
}

/// The `paradigm` invariant: the words a row this car touches moves to,
/// read out of [`PARADIGM_LINT`], and the departments read off the tree.
fn paradigm_invariant(repo: &Path) -> Result<Invariant> {
    let lint = read(repo, PARADIGM_LINT)?;
    let word = |var: &str| {
        shell_word_list(&lint, var)
            .with_context(|| format!("{PARADIGM_LINT} does not assign {var}"))
    };
    let (v2_station, v1_station) = (word("V2_STATION_KEYS")?, word("V1_STATION_KEYS")?);
    let (v2_workflow, v1_workflow) = (word("V2_WORKFLOW_KEY")?, word("V1_WORKFLOW_KEY")?);
    let tier = tier_one_stations(repo)?;
    if tier.is_empty() {
        bail!("no station row in {STATION_ROWS} stands under the root: no department to name");
    }
    let mut readings: Vec<Reading> = [&v2_station, &v1_station, &v2_workflow, &v1_workflow]
        .into_iter()
        .map(|v| Reading::read(PARADIGM_LINT, v.clone()))
        .collect();
    readings.extend(
        tier.iter()
            .map(|n| Reading::read(&format!("{STATION_ROWS}/{n}.toml"), n.clone())),
    );
    Ok(Invariant {
        name: "paradigm",
        authority: PARADIGM_LINT.to_string(),
        lines: vec![
            format!("{PARADIGM_LINT}     # counts the rows still in v1 words, by file"),
            "A registry row this car touches moves to the station tree's words IN THIS CAR".into(),
            "(backlog 53abeb8d; docs/design/factory-taxonomy-v2.md):".into(),
            format!("  a station row: {v2_station} — not {v1_station};"),
            format!(
                "  a workflow row: metadata.{v2_workflow} names its station — not metadata.{v1_workflow}."
            ),
            format!(
                "A department is a tier-1 station, a direct child of the root with a line of its own: {}.",
                tier.join(", ")
            ),
            "A department read is a read of that station's row (parent, allocation, line).".into(),
            "The old key stays only where a live reader still reads it, and the car names".into(),
            "that reader in its excludes.".into(),
        ],
        lanes: vec![LANE_CAR],
        grounding: Grounding::Derived(readings),
    })
}

/// The published controller path follows the same store the child door uses.
fn published_worker_door(door_env: &str) -> Option<String> {
    door_env
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("const DEV_CONTROL_STORE: &str = "))
        .and_then(|line| line.split('"').nth(1))
        .filter(|store| store.starts_with('/') && !store.contains(char::is_whitespace))
        .map(|store| format!("{store}/dev-build"))
}

/// Whether a candidate door's own CODE reads the isolation store `store`
/// and refuses (exit 75) both on a selector and on a store its caller
/// cannot read — the shape b5255c16 gave wt-cargo, wt-web,
/// run-while-held.sh and the `boss` shim (backlog 1fddbe13), and the one
/// aeac17f0 gives `as-gate-uid.sh`. Comments are skipped: every one of
/// those files EXPLAINS the store in prose, and an explanation refuses
/// nothing (the chown pin below learned that the other way round).
pub(crate) fn refuses_on_the_isolation_store(script: &str, store: &str) -> bool {
    let code: Vec<&str> = script
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .collect();
    let has = |needle: &str| code.iter().any(|l| l.contains(needle));
    code.contains(&format!("dev_control={store}").as_str())
        && has("$dev_control/enabled")
        && has("cannot read the dev isolation store")
        && has("exit 75")
}

/// The doors that refuse a caller the isolation store is closed to, by
/// file and by the spelling a builder types (backlog 1fddbe13): uid
/// 65534 is such a caller on the dev pod, so each refuses when run
/// through `as-gate-uid.sh`, held or not.
const STORE_CLOSED_DOORS: [(&str, &str); 4] = [
    ("infra/dev/wt-cargo", "wt-cargo"),
    ("infra/dev/wt-web", "wt-web"),
    (HELD_DOOR, HELD_DOOR),
    ("infra/dev/boss", "boss --built"),
];

/// The phases a full gate runs, in the order their `check` calls appear
/// in `infra/gate.sh`, deduplicated.
///
/// The call sites ARE the authority — `check "<name>"` is how a phase
/// comes to exist — so a phase added tomorrow turns up here with no edit.
/// One name is skipped: the gate's own stdin self-test installs a
/// fixture through the real `check` and then removes it from the receipt
/// ledgers, so it is not a phase a car pays for. A fixture that names
/// itself a self-test is the only thing filtered, and the test below
/// pins both halves — the real phases present, the fixture absent.
pub(crate) fn gate_phases(gate_sh: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in gate_sh.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("check \"") else {
            continue;
        };
        let Some(name) = rest.split('"').next() else {
            continue;
        };
        if name.contains("self-test") || name.is_empty() {
            continue;
        }
        if !out.iter().any(|p| p == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Read roster DATA without running the tree's code. The old shell child
/// reached exec-auto and kept a 100Gi checkout worker for every dispatch
/// (7a3f6acb). The directory and lint headers remain the definition; the
/// equality test below pins this reader to the gate's actual listing.
fn preflight_lint_count(repo: &Path) -> Result<usize> {
    Ok(preflight_roster_data(repo)?.len())
}

fn roster_open(repo: &Path, relative: &Path, directory: bool) -> Result<rustix::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags, open, openat};
    // Pin every parent by descriptor: checking symlinks before a normal
    // pathname open would leave a rename race back into host credentials.
    let dirs = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut fd = open(repo, dirs, Mode::empty())?;
    let parts: Vec<_> = relative.components().collect();
    if parts.is_empty() {
        bail!("empty roster data path");
    }
    for (index, part) in parts.iter().enumerate() {
        let std::path::Component::Normal(name) = part else {
            bail!("nonliteral roster data path");
        };
        let flags = if directory || index + 1 < parts.len() {
            dirs
        } else {
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC
        };
        fd = openat(&fd, *name, flags, Mode::empty())?;
    }
    Ok(fd)
}

fn roster_text(repo: &Path, relative: &Path) -> Result<String> {
    use std::io::Read;
    const MAX_DATA_BYTES: u64 = 4 * 1024 * 1024;
    let file = std::fs::File::from(roster_open(repo, relative, false)?);
    let info = file.metadata()?;
    if !info.is_file() || info.len() > MAX_DATA_BYTES {
        bail!("roster data is not a bounded regular file; roster UNKNOWN");
    }
    let mut text = String::new();
    file.take(MAX_DATA_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_DATA_BYTES {
        bail!("roster data grew beyond its bound; roster UNKNOWN");
    }
    Ok(text)
}

fn preflight_roster_data(repo: &Path) -> Result<Vec<String>> {
    // Only a literal assignment is data. No expansion, shell sourcing,
    // candidate interpreter, subprocess or worker admission is involved.
    let script = roster_text(repo, Path::new("infra/gate.sh"))?;
    let first: Vec<_> = script
        .split('\n')
        .filter_map(|line| line.strip_prefix("PREFLIGHT_FIRST=\"")?.strip_suffix('"'))
        .collect();
    let [first] = first.as_slice() else {
        bail!("gate roster needs exactly one literal PREFLIGHT_FIRST declaration");
    };
    if !first.starts_with("infra/lint/")
        || !first.ends_with(".sh")
        || !first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        || first.contains("..")
    {
        bail!("gate roster first-lint declaration is not a fixed lint path");
    }
    let mut paths = Vec::new();
    let directory = roster_open(repo, Path::new("infra/lint"), true)?;
    for entry in rustix::fs::Dir::read_from(&directory)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .to_str()
            .context("non-UTF8 lint name")?
            .to_string();
        if !name.ends_with(".sh") || name.starts_with('.') {
            continue;
        }
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            bail!("gate roster contains a nonliteral lint filename");
        }
        paths.push(format!("infra/lint/{name}"));
        if paths.len() > 4096 {
            bail!("roster directory exceeds its data bound; roster UNKNOWN");
        }
    }
    paths.sort();
    if !paths.iter().any(|p| p == first) {
        bail!("gate roster first lint is missing");
    }
    let first_name = first.rsplit('/').next().unwrap_or(first);
    let mut roster = vec![format!(
        "{} {first}",
        first_name.strip_suffix(".sh").unwrap_or(first_name)
    )];
    for path in paths {
        let text = roster_text(repo, Path::new(&path))
            .with_context(|| format!("gate roster could not read {path}; roster UNKNOWN"))?;
        let mut skip = false;
        for (index, line) in text.split('\n').enumerate() {
            if index == 0 && line.starts_with("#!") {
                continue;
            }
            if line.trim_matches([' ', '\t']).is_empty() {
                continue;
            }
            if !line.starts_with('#') {
                break;
            }
            for marker in ["# consist: skip", "# preflight: serial"] {
                if let Some(value) = line.strip_prefix(marker) {
                    let reason = value
                        .trim_matches([' ', '\t'])
                        .strip_prefix('—')
                        .map(|v| v.trim_matches([' ', '\t']));
                    if reason.is_none_or(str::is_empty) {
                        bail!("gate roster {path} declares {marker} without a reason");
                    }
                    skip |= marker == "# consist: skip";
                }
            }
        }
        if path != *first && !skip {
            let name = path.rsplit('/').next().unwrap_or(&path);
            roster.push(format!(
                "{} {path}",
                name.strip_suffix(".sh").unwrap_or(name)
            ));
        }
    }
    Ok(roster)
}

/// The system of record's address, read from the ONE tree file that
/// spells it (`infra/estate/estate.toml`, backlog 5222163e).
///
/// Parsed rather than retyped for the same reason as every other
/// authority here, and for one more: the lint
/// `the-estate-address-lives-once` refuses that literal anywhere but
/// the source, so a brief that stated the address could not exist.
pub(crate) fn sor_url(estate_toml: &str) -> Option<String> {
    estate_toml
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("sor_url"))
        .and_then(|l| l.split('"').nth(1))
        .map(str::to_string)
        .filter(|v| !v.is_empty())
}

/// The pre-flight door, read out of CLAUDE.md §Doors (backlog
/// 5d919334, 2026-09-22).
///
/// §Doors is where a session looks for the command to run before a
/// push, and its `Before pushing` entry is the one place in this tree
/// that DECIDES which mode that is. The builder document restated it
/// instead, as `--quick`, and CLAUDE.md had already moved to `--lint`
/// — the same pre-flight plus a scoped clippy — after `--quick` alone
/// cost two gates to clippy errors (410e21e2). So every brief rendered
/// on 2026-09-22 handed a builder the weaker door; two builders noticed
/// the disagreement within one hour, judged the tree correct, and ran
/// the stronger one anyway. A builder who did not notice would pay for
/// it at the gate.
///
/// Patching the literal would leave the same copy one word later, so
/// the door is parsed here and QUOTED by the document — CLAUDE.md 9a's
/// collapse rather than its holding action.
pub(crate) fn preflight_door(claude_md: &str) -> Option<String> {
    claude_md
        .split("- **Before pushing")
        .nth(1)?
        .split("\n\n- **")
        .next()?
        .split('`')
        .nth(1)
        .map(str::to_string)
        .filter(|v| !v.is_empty())
}

/// What the pre-flight costs, as the `Before pushing` entry measured it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreflightCost {
    pub(crate) secs: u32,
    /// The date of the measurement, `YYYY-MM-DD`: the last parenthesised
    /// date ahead of the figure in the entry.
    pub(crate) measured_on: String,
}

/// The pre-flight's measured cost, read out of CLAUDE.md §Doors'
/// `Before pushing` entry (backlog 07ad55b3, 2026-10-19).
///
/// The brief used to type "seconds against the ~11 minutes a gate
/// costs" under a heading claiming it was read out of this entry; the
/// entry moved to minutes when 1c03eeb0 measured `--lint` at 509-695 s,
/// and every builder brief went on saying seconds. The figure lives in
/// the entry — `` `--lint` took <n> s ``, after its date — and only
/// there; the prose wraps, so the entry is read with its whitespace
/// collapsed. `None` when the entry records no measurement: the brief
/// then refuses rather than print one of its own.
pub(crate) fn preflight_cost(claude_md: &str) -> Option<PreflightCost> {
    let entry = claude_md
        .split("- **Before pushing")
        .nth(1)?
        .split("\n\n- **")
        .next()?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let (before, after) = entry.split_once("`--lint` took ")?;
    let secs = after.split_once(" s")?.0.parse().ok()?;
    let is_date = |d: &str| {
        d.len() == 10
            && d.char_indices().all(|(i, c)| match i {
                4 | 7 => c == '-',
                _ => c.is_ascii_digit(),
            })
    };
    let measured_on = before
        .rsplit('(')
        .filter_map(|chunk| chunk.get(..10))
        .find(|d| is_date(d))?
        .to_string();
    Some(PreflightCost { secs, measured_on })
}

fn read(repo: &Path, rel: &str) -> Result<String> {
    std::fs::read_to_string(repo.join(rel)).with_context(|| format!("reading {rel}"))
}

/// Every invariant, derived. The authorities are read here and nowhere
/// else, so there is exactly one place in this repo that turns them into
/// sentences.
pub(crate) fn invariants(repo: &Path) -> Result<Vec<Invariant>> {
    invariants_with(repo, crate::door_env::dev_child_route)
}

/// The invariants with dev isolation read by `isolation` at the store the
/// tree declares. Live, that is the child door's own selector reading;
/// a test hands each state in, so no assertion depends on this host.
pub(crate) fn invariants_with(
    repo: &Path,
    isolation: impl Fn(&Path) -> crate::door_env::DevChild,
) -> Result<Vec<Invariant>> {
    let manifest = "infra/gate-runner/gate-runner.yaml";
    let env_file = "infra/dev/pod-build.env";
    let method = "infra/dev/as-gate-uid.sh";
    let main = crate::shared_checkout::read(repo)
        .context("cannot identify the main checkout for candidate execution doors")?
        .main_toplevel();
    let method_command = main.join(method).display().to_string();
    let test_db = "crates/core/boss-testing/src/test_db.rs";
    let fixture_lint = "infra/lint/a-fixture-path-cannot-be-a-literal.sh";
    let scratch = "crates/core/boss-testing/src/scratch.rs";
    let gate = "infra/gate.sh";
    let freshness = "crates/orchestrators/boss-cli/src/freshness.rs";
    let probe_rules = "crates/core/boss-jobs/src/probe.rs";

    let (uid, gid) = gate_ids(&read(repo, manifest)?)
        .with_context(|| format!("{manifest} does not name the gate container's uid and gid"))?;
    let jobs = cargo_jobs(&read(repo, env_file)?)
        .with_context(|| format!("{env_file} does not set CARGO_BUILD_JOBS"))?;
    // THE BOUND'S OWN REASON, read from the declaration (28fc3a39).
    // What a bare `cargo` would drive to its ceiling was typed here,
    // and in the builder rules, and both had stayed at the pod's old
    // size — half the memory in both, half the CPU in one.
    let cgroup = pod_cgroup_limits(&read(repo, DEV_MANIFEST)?)
        .with_context(|| format!("{DEV_MANIFEST} does not declare the dev container's limits"))?;
    let admin_url = test_db_admin_url(&read(repo, test_db)?)
        .with_context(|| format!("{test_db} does not declare DEFAULT_ADMIN_URL"))?;
    let phases = gate_phases(&read(repo, gate)?);
    if phases.is_empty() {
        bail!("{gate} has no `check \"…\"` call sites — the phase list cannot be derived");
    }
    let lints = preflight_lint_count(repo)?;

    // WHAT THE UID DOOR MEETS UNDER ISOLATION (backlog aeac17f0,
    // 2026-10-21), read out of each door's own code rather than said.
    // The command it runs is candidate code as gid 1500, which reads the
    // machine token, so the door's own refusal is printed only once its
    // code carries one; and the doors that refuse a caller the store is
    // closed to refuse uid 65534 HELD or not, which the method's own
    // example spelling (`wt-cargo`) walks straight into.
    let child_door = "crates/orchestrators/boss-cli/src/door_env.rs";
    let worker = published_worker_door(&read(repo, child_door)?)
        .with_context(|| format!("{child_door} does not declare the dev control store"))?;
    let controller = "infra/dev/control-tools.py";
    let controller_source = read(repo, controller)?;
    if !controller_source.contains("if tool == \"dev-build\":")
        || !controller_source.contains("\"exec-auto\"")
    {
        bail!("{controller} does not carry the published worker execution door");
    }
    let store = worker.trim_end_matches("/dev-build");
    let selector = format!("{store}/enabled");
    // One reading decides the UID, worker and pre-flight sections together.
    let route = isolation(Path::new(store));
    let mut verify_lines = match &route {
        crate::door_env::DevChild::Forward(_) => vec![
            format!("{worker} exec-auto -- <worker argv>"),
            format!("ACTIVATED here: {selector} names a generation. Use this published"),
            "controller with your own worker binding for candidate verification.".into(),
            "Record the worker's actual uid/gid and command result before claiming".into(),
            "verification as the gate; the printed route is not that evidence.".into(),
        ],
        crate::door_env::DevChild::Local => vec![
            format!("{method_command} <your command>"),
            format!("HELD here: {selector} is absent. Run this main checkout's door"),
            "from inside your worktree: a candidate's own copy may edit or predate".into(),
            "the isolation guard, so it never judges execution.".into(),
            "The script has the target uid CREATE the workspace (bundle -> fetch)".into(),
            "and prints what it did. Quote its last line in the verified receipt.".into(),
        ],
        crate::door_env::DevChild::Refuse(why) => vec![
            format!("STOP: the UID check has no route here: {why}."),
            format!("Repair or report {selector} before running candidate code."),
        ],
    };
    verify_lines.push(format!(
        "The gate runs as uid {uid} / gid {gid}; ownership checks require evidence at those ids."
    ));
    // The METHOD is this script; the two NUMBERS are the manifest's,
    // which is where the script's own awk pass reads them from.
    // Attributing them to the script would pin them to its prose —
    // `65534` appears there four times, all in comments, and `1500` not
    // at all (d334116c).
    let mut verify_readings = vec![
        Reading::read(manifest, uid.to_string()),
        Reading::read(manifest, gid.to_string()),
        Reading::read(child_door, store),
    ];
    if matches!(route, crate::door_env::DevChild::Forward(_)) {
        verify_readings.push(Reading::read(controller, "exec-auto"));
    }
    let method_src = read(repo, method)?;
    if refuses_on_the_isolation_store(&method_src, store) {
        verify_lines.extend([
            "The inspected UID method source declares a refusal (exit 75)".into(),
            "while dev isolation is on or its caller cannot read the store:".into(),
            format!("selector {selector}, store {store}."),
            "A refusal ends that invocation; render the brief again for its current route.".into(),
            "The declaration is source evidence; the refusal behavior fixture is in".into(),
            "infra/dev/control-tools_test.py.".into(),
        ]);
        verify_readings.push(Reading::read(method, store));
    }
    let mut closed: Vec<&str> = Vec::new();
    for (file, spelling) in STORE_CLOSED_DOORS {
        if refuses_on_the_isolation_store(&read(repo, file)?, store) {
            closed.push(spelling);
            verify_readings.push(Reading::read(file, store));
        }
    }
    // Bare cargo is bounded there only because the script sources the
    // bound itself; without that the advice would be the unbounded
    // cargo the `cargo jobs` invariant forbids.
    if let Some((first, rest)) = closed.split_first()
        && method_src.contains(env_file)
    {
        let named = match rest.split_last() {
            Some((last, middle)) => format!(
                "{first}{} and {last}",
                middle.iter().map(|d| format!(", {d}")).collect::<String>()
            ),
            None => first.to_string(),
        };
        if matches!(route, crate::door_env::DevChild::Local) {
            verify_readings.push(Reading::read(method, env_file));
            verify_lines.push(format!(
                "Give it the command bare — it sources {env_file} itself:"
            ));
        }
        verify_lines.extend([
            format!("If this caller cannot read {store}, {named} refuse (exit 75)"),
            format!(
                "as uid {uid}, held or not; source text alone does not establish store permissions,"
            ),
            format!("so `{method_command} {first} …` refuses too."),
        ]);
    }

    let mut out = vec![
        Invariant {
            name: "cargo jobs",
            authority: env_file.to_string(),
            lines: vec![
                // ONE PLAIN COMMAND (65cea113): the `set -a; . file`
                // spelling this line carried is refused by a
                // worktree-isolated builder's harness, and wt-cargo
                // already sources the file itself.
                format!(
                    "wt-cargo <cargo args>     # reads CARGO_BUILD_JOBS={jobs} from {env_file}"
                ),
                "Nothing else bounds cargo here (there is no .cargo/config.toml), so a bare".into(),
                "cargo's default is one job per CPU — 32 on this pod, because nproc reads the NODE"
                    .into(),
                format!("and not the cgroup, which the dev pod declares as {cgroup}."),
            ],
            lanes: vec![LANE_CAR],
            grounding: Grounding::Derived(vec![
                Reading::read(env_file, format!("CARGO_BUILD_JOBS={jobs}")),
                Reading::read(DEV_MANIFEST, cgroup.clone()),
            ]),
        },
        Invariant {
            name: "verify as the gate",
            authority: method.to_string(),
            lines: verify_lines,
            lanes: vec![LANE_CAR],
            grounding: Grounding::Derived(verify_readings),
        },
        Invariant {
            name: "gate uid / gid",
            authority: manifest.to_string(),
            lines: vec![format!(
                "uid {uid}, gid {gid} — read from the `gate` container, not from prose"
            )],
            lanes: vec![LANE_CAR],
            grounding: Grounding::Derived(vec![
                Reading::read(manifest, uid.to_string()),
                Reading::read(manifest, gid.to_string()),
            ]),
        },
        Invariant {
            name: "fixture paths",
            authority: fixture_lint.to_string(),
            lines: vec![
                format!("boss_testing::scratch (see {scratch}) — pid AND uid in the path"),
                "A fixed /tmp path is shared with every account on this long-lived pod;".into(),
                "the lint named above is in the pre-flight roster and refuses one.".into(),
            ],
            lanes: vec![LANE_CAR],
            grounding: Grounding::Derived(vec![Reading::read(
                fixture_lint,
                "boss_testing::scratch",
            )]),
        },
        Invariant {
            name: "the database",
            authority: test_db.to_string(),
            lines: vec![
                format!("TestDb's default admin URL is {admin_url}"),
                "Never point a test at that host through a port-forward: the forward".into(),
                "makes it the PRODUCTION cluster database, and it answers instead of".into(),
                "erroring.".into(),
            ],
            lanes: vec![LANE_CAR],
            grounding: Grounding::Derived(vec![Reading::read(test_db, admin_url.clone())]),
        },
        // NO `order` INVARIANT (backlog e30ac196, 2026-09-28). One was
        // typed here on 2026-09-11 — "cargo fmt -> COMMIT AND PUSH ->
        // then any optional local check" — citing infra/gate.sh, which
        // spells no order. Builder rule 4 (fmt, add, commit, clippy,
        // the whole suites, the pre-flight, THEN push) arrived a week
        // later and said the opposite, so one brief carried both and a
        // builder could follow one and breach the other (run 78f58d9c
        // did). The written line held nothing its source did not, so it
        // is gone rather than pinned: the order lives once, in rule 4.
        // Three dots on the diff, and not as a matter of taste: two-dot
        // diffs the two TIPS, so it is right only while the line above
        // it has already exited 0 — origin/main an ancestor of HEAD is
        // exactly where the two forms agree. That made the pair
        // ORDER-dependent with nothing holding the order, and the
        // failing guard is the case a builder actually reads: one
        // commit behind, car 6e738252 saw 47 files / 5235 deletions
        // from the tips and 7 files / 16 from the merge-base. Three-dot
        // is correct whether or not the guard ran (9843aeb9,
        // 2026-09-19; 8d054cb2 made the same correction in the rules).
        Invariant {
            name: "base check",
            authority: freshness.to_string(),
            lines: vec![
                "git merge-base --is-ancestor origin/main HEAD     # must exit 0".into(),
                "git diff --numstat origin/main...HEAD             # only your files".into(),
                "A branch on an old base merges clean and reverts landed work.".into(),
            ],
            lanes: vec![LANE_CAR],
            // WRITTEN, and this is the invariant that bought the
            // distinction: `freshness.rs` REFUSES a branch whose base
            // is behind main — which is why it is the right file to
            // name — but it runs neither of these two commands, and
            // the derived-looking label sent two readers to it for a
            // defect that was here (c94ddc6f).
            grounding: Grounding::Written,
        },
        Invariant {
            name: "gate phases",
            authority: gate.to_string(),
            lines: vec![
                format!("{} pre-flight lints, then: {}", lints, phases.join(", ")),
                "Derived from the gate's own `check` call sites and `--roster`, so this".into(),
                "list cannot fall behind the gate that judges the car.".into(),
            ],
            lanes: vec![LANE_CAR],
            grounding: Grounding::Derived(phases.iter().map(|p| Reading::read(gate, p)).collect()),
        },
        // The tokens come from the constant the refusal reads, not from
        // prose: a brief that named a token the gate does not refuse is
        // the drift §9a is about (c0ac92b8).
        Invariant {
            name: "probe time",
            authority: probe_rules.to_string(),
            lines: vec![
                format!(
                    "boss_jobs::probe::reads_git_time_with_an_offset refuses {} in a --park-probe",
                    boss_jobs::probe::GIT_TIME_WITH_AN_OFFSET.join(" / ")
                ),
                "A -07:00 committer date compared as a STRING against the SoR's UTC".into(),
                "timestamps answered FAILED for a not-yet (car 746a1fac). Compare epochs:".into(),
                format!(
                    "${} on one side (this car's own merge, handed to the probe — NOT",
                    boss_jobs::probe::CAR_CONVERGED_AT_VAR
                ),
                "a HEAD that moves with every train, a92571a6; git log -1 --format=%ct only".into(),
                "for a NAMED ref), date -u -d \"$ts\" +%s on the other, -gt between them —".into(),
                "and guard the empty case FIRST, because date -d ''".into(),
                "answers midnight rather than an error.".into(),
            ],
            lanes: vec![LANE_CAR],
            grounding: Grounding::Derived(
                boss_jobs::probe::GIT_TIME_WITH_AN_OFFSET
                    .iter()
                    .map(|t| t.to_string())
                    .chain([
                        boss_jobs::probe::CAR_CONVERGED_AT_VAR.to_string(),
                        "reads_git_time_with_an_offset".to_string(),
                    ])
                    .map(|v| Reading::read(probe_rules, v))
                    .collect(),
            ),
        },
    ];
    // THE STEP LANE'S OWN INVARIANT (c8faa7f3). A profile that ships no
    // car still has one fact it must not get from memory: WHICH
    // INSTANCE it is reading. A wrong or dark target answers `total: 0`
    // rather than erroring (CLAUDE.md §Doors), which is the analyst
    // failure mode the rules document calls a confident empty answer —
    // so the address is derived here from the file that spells it, and
    // the control read is named beside it.
    let estate = "infra/estate/estate.toml";
    let sor = sor_url(&read(repo, estate)?)
        .with_context(|| format!("{estate} does not spell sor_url"))?;
    out.push(Invariant {
        name: "the system of record",
        authority: estate.to_string(),
        lines: vec![
            format!("BOSS_JOBS_URL={sor} — the one spelling, read from this file"),
            "`boss-api METHOD /api/path` pins it and signs as the actor running it.".into(),
            "A wrong or dark instance answers total: 0 instead of erroring, and so does".into(),
            "a denied policy scope: before reporting that something does not exist, run".into(),
            "a control read on the same connection whose answer you already know, and".into(),
            "say beside the finding what the control returned.".into(),
        ],
        // A tenant builder reads and writes the system of record too —
        // it completes its own run's `building` and files nothing blind
        // — so the address is filed under its lane as well (6a34e9bc).
        lanes: vec![LANE_STEP, LANE_TENANT],
        grounding: Grounding::Derived(vec![Reading::read(estate, sor.clone())]),
    });

    // THE TENANT LANE'S OWN INVARIANT (design fd8b5143, backlog
    // 6a34e9bc). Which repo a tenant car is built in is the instance's
    // declaration, never a parameter and never a builder's memory: it is
    // the same `tenant_repo` / `tenant_ref` the converge delivers and
    // `merge-tenant-main.sh` lands on, read out of the one file that
    // spells it. An estate with no tenant repo files nothing here, and
    // `boss dispatch` then refuses every tenant car for want of one.
    let sources = tenant_sources(&read(repo, INSTANCES)?);
    if !sources.is_empty() {
        let mut lines = Vec::new();
        let mut readings = Vec::new();
        for s in &sources {
            lines.push(format!(
                "{} @ {} — instance `{}`'s tenant_repo / tenant_ref, checkout {}",
                s.repo,
                s.reference,
                s.instance,
                tenant_source_checkout(s, &sources)
            ));
            readings.push(Reading::read(INSTANCES, s.repo.clone()));
            readings.push(Reading::read(INSTANCES, s.reference.clone()));
        }
        lines.extend([
            "The repo is the instance's, never a parameter: a packet naming any other is".into(),
            "refused at dispatch. Your branch starts at that ref on origin, and the ref".into(),
            "itself moves only through merge-tenant-main on David's approval of the plan".into(),
            "hash (plan-a-tenant-merge renders it) — never through a push of yours.".into(),
        ]);
        out.push(Invariant {
            name: "the tenant repo",
            authority: INSTANCES.to_string(),
            lines,
            lanes: vec![LANE_TENANT],
            grounding: Grounding::Derived(readings),
        });
    }

    // THE PRE-FLIGHT DOOR (backlog 5d919334, 2026-09-22). CLAUDE.md
    // §Doors is where a session looks for the command to run before a
    // push, and it is the one file that decides which mode that is.
    // The builder rules restated it as `--quick` and §Doors had moved
    // to `--lint`; the copy is read here instead, so the rules can
    // quote it.
    let doors = "CLAUDE.md";
    let doors_text = read(repo, doors)?;
    let door = preflight_door(&doors_text)
        .with_context(|| format!("{doors} §Doors does not carry a `Before pushing` door"))?;
    let cost = preflight_cost(&doors_text).with_context(|| {
        format!(
            "{doors} §Doors' `Before pushing` entry records no `--lint` took <n> s \
             measurement after a dated parenthesis, and the brief prints no figure of its \
             own (backlog 07ad55b3)"
        )
    })?;
    // WHICH ROUTE IS LIVE (backlog 5008a6c9, 2026-10-15). The controller
    // path is a link into `<store>/enabled`; while activation is held
    // that selector is absent and the link exits 127, so naming it as
    // THE pre-flight sent two builders to a dead door and left them to
    // improvise the local run the brief never named. The selector is
    // read the way the child door reads it, and the brief names only a
    // route that runs — or, for a selector that is there and wrong, a
    // stop, because every child of this CLI refuses then.
    // MAIN'S DOOR, BY ABSOLUTE PATH (backlog 6d2e2653, review run
    // 012c8dcf of car 03ce794b, 2026-10-19). Spelled relative, the held
    // line ran the builder's worktree's own copy: a branch that edits or
    // breaks the door ran its edit, and a worktree cut before the door
    // landed had none, so the line exited 127 and nothing here said why —
    // inviting the bare run the door exists to refuse (5008a6c9). wt-cargo
    // and wt-web are main's copies through /work/tools/bin links; this is
    // the same door, named through the main checkout git says this tree
    // hangs off, so no host path is typed here.
    let main = main.display();
    let held_door = format!("{main}/{HELD_DOOR}");
    let (worker_head, preflight_head): (Vec<String>, Vec<String>) = match &route {
        crate::door_env::DevChild::Forward(_) => (
            vec![
                format!("{worker} exec-auto -- <worker argv>"),
                format!("ACTIVATED here: {selector} names a generation, so this is the route."),
                "Use only with a controller-owned worker binding.".into(),
            ],
            vec![
                // ONE PLAIN COMMAND (65cea113): a trailing `; echo $?`
                // made the line a list, which a worktree-isolated
                // builder's harness refuses to run; the exit code it
                // echoed is the command's own, and the harness reports
                // that.
                format!(
                    "{worker} exec-auto -- /bin/bash {door} > <your scratch dir>/preflight.log 2>&1"
                ),
                format!("ACTIVATED here ({selector} names a generation): this routes every"),
                "candidate lint and clippy into the worker.".into(),
            ],
        ),
        // HELD IS A READING AS OLD AS THIS BRIEF (backlog 9a37d9d8,
        // 2026-10-18). The builder runs these lines minutes to an hour
        // after the render, and a bare `/bin/bash {door}` re-reads
        // nothing: an activation in between ran candidate lints beside
        // credentials, green and silent. So the local line goes through
        // HELD_DOOR, which reads the selector again when it runs — and the
        // hold is what its owner lifts, BY activating (9a37d9d8 (a)).
        crate::door_env::DevChild::Local => (
            vec![
                format!("HELD here: {selector} does not exist, so {worker} is a link"),
                "to nothing and exits 127. Do not run it; it is not a door while held.".into(),
                "Run candidate checks locally, each from a script that cds into your worktree,"
                    .into(),
                "and call the result source preparation in your report, never isolation proof."
                    .into(),
                "The hold is lifted only by its owner, by activating isolation; a brief rendered"
                    .into(),
                "after that names the controller. wt-cargo, wt-web and".into(),
                format!("{held_door} read {selector} again when they run and refuse"),
                "(exit 75) once it exists: then render this brief again, never retry locally."
                    .into(),
            ],
            vec![
                format!("/bin/bash {held_door} {door} > <your scratch dir>/preflight.log 2>&1"),
                format!("HELD when rendered ({selector} did not exist): run it LOCALLY, from a"),
                "script that cds into your worktree. The door is the main checkout's copy, by"
                    .into(),
                format!("absolute path into {main}, so an edit on your branch is not the door"),
                "that runs; the command it runs is still your worktree's. The door re-reads".into(),
                "the selector when it runs and refuses with exit 75 if isolation was activated"
                    .into(),
                format!("since; exit 127 means {main} carries no door. Either is a stop to"),
                "report, never a reason to run the pre-flight bare. A local pre-flight is".into(),
                "source preparation only, never isolation proof; say so in your report.".into(),
            ],
        ),
        crate::door_env::DevChild::Refuse(why) => (
            vec![
                format!("STOP: dev isolation is on and {why}."),
                "Every candidate child refuses (design a68fc42a D1), and a local run is what the"
                    .into(),
                format!("selector exists to forbid. Run nothing candidate; report {selector}."),
            ],
            vec![
                "STOP: the pre-flight has no route here (see the worker execution invariant):"
                    .into(),
                format!("dev isolation is on and {why}."),
                format!("Neither the controller nor a local {door} may run until it is repaired."),
            ],
        ),
    };
    let mut worker_lines = worker_head;
    // How to use the controller is said only where there is one to use.
    if matches!(route, crate::door_env::DevChild::Forward(_)) {
        // Backlog e5ac0174 (2026-11-21): this said rehearsals went through
        // put, which refuses target/ and dirties the tree at a source path,
        // and sent SoR probes to the forge account while builder rule 7
        // rehearses them on the pod. Scripts ride stdin; rule 7 decides.
        worker_lines.extend::<[String; 7]>([
            "Run candidate pre-flight and direct interpreters through this published controller;".into(),
            "the controller maps the worktree cwd to the worker and refuses a missing or changed binding.".into(),
            "Changed source files go through the put/get doors (on stdin: put <session> <path> < <file>;".into(),
            "zero bytes are refused); host scratch paths are not worker paths. A probe never enters the".into(),
            "tree: exec --stdin <session> -- bash -s < <scratch>/probe.sh; one reading the system of record".into(),
            "rehearses on the pod via infra/dev/probe-rehearsal (builder rule 7), never a worker credential".into(),
            "or proxy. Preserve output and exit status in the trusted run record.".into(),
        ]);
    }
    worker_lines.extend([
        "Never run the candidate infra/dev/dev-build.py in the credential-bearing container."
            .into(),
        "The first dispatched builder's actual worker receipt and the full runtime READ/USE matrix"
            .into(),
        "remain owed. Printed commands and source GREEN do not establish either.".into(),
        format!("(isolation state read live from {selector} when this brief was rendered)"),
    ]);
    // A reading is claimed only where it is printed: held or refused,
    // the controller's verb is deliberately not on the page.
    let mut worker_readings = vec![Reading::read(child_door, store)];
    if matches!(route, crate::door_env::DevChild::Forward(_)) {
        worker_readings.push(Reading::read(controller, "exec-auto"));
    }
    // Held, the door named must read the SAME store this render read, or
    // its run-time re-reading watches a different selector.
    let held = matches!(route, crate::door_env::DevChild::Local);
    if held {
        worker_readings.push(Reading::read(HELD_DOOR, store));
    }
    out.push(Invariant {
        name: "worker execution",
        authority: controller.to_string(),
        lines: worker_lines,
        lanes: vec![LANE_CAR],
        grounding: Grounding::Derived(worker_readings),
    });
    let mut preflight_lines = preflight_head;
    // Refused, no command was printed, so there is no exit status to
    // echo (9a37d9d8 (b)): the two lines spoke of a command withheld.
    if !matches!(route, crate::door_env::DevChild::Refuse(_)) {
        preflight_lines.extend::<[String; 2]>([
            "Its exit status is the verdict — the tool reports it; in a shell, run".into(),
            "echo $? as the NEXT command, never chained to this one on the same line.".into(),
        ]);
    }
    // THE COST IS THE ENTRY'S MEASUREMENT (backlog 07ad55b3): it was
    // typed here as "seconds against the ~11 minutes a gate costs" and
    // stayed seconds after the entry moved to minutes. The number is the
    // whole of what it says about cost: the first fix framed it as
    // "minutes, not seconds", a unit typed here that went on saying
    // minutes when review e207853d edited the entry to 45 s.
    preflight_lines.extend::<[String; 7]>([
        "The `Before pushing` door of CLAUDE.md §Doors, read out of that entry:".into(),
        "fmt and every build-free lint PLUS clippy on the crates the change implies".into(),
        "PLUS the pins that catch builders. That entry measured it".into(),
        format!(
            "taking {} s on {}. It is not a gate —",
            cost.secs, cost.measured_on
        ),
        "the build and the suites stay unproven — and it is judged by its EXIT CODE,".into(),
        "never by its last line: a pipe through tail succeeds while the run fails,".into(),
        "and an && chain behind one pushed a red car (2026-09-20).".into(),
    ]);
    out.push(Invariant {
        name: "pre-flight",
        authority: doors.to_string(),
        lines: preflight_lines,
        lanes: vec![LANE_CAR],
        grounding: Grounding::Derived(
            [
                Reading::read(doors, door.clone()),
                Reading::read(doors, format!("{} s", cost.secs)),
                Reading::read(doors, cost.measured_on.clone()),
            ]
            .into_iter()
            .chain(held.then(|| Reading::read(HELD_DOOR, store)))
            .collect(),
        ),
    });
    out.push(paradigm_invariant(repo)?);

    out.sort_by_key(|i| i.name);

    // EVERY authority must exist. An invariant whose file is gone is a
    // sentence, and a sentence is what this verb replaces.
    for inv in &out {
        let p = repo.join(&inv.authority);
        if !p.is_file() {
            bail!(
                "the {:?} invariant names {} as its authority and that file does not exist",
                inv.name,
                inv.authority
            );
        }
        // And every SOURCE a substituted value names, for the same
        // reason: a value attributed to a file that is gone is a
        // sentence wearing a citation (d334116c).
        if let Grounding::Derived(readings) = &inv.grounding {
            for r in readings {
                if !repo.join(&r.from).is_file() {
                    bail!(
                        "the {:?} invariant says it read {:?} out of {} and that file is not there",
                        inv.name,
                        r.value,
                        r.from
                    );
                }
            }
        }
    }
    Ok(out)
}

/// The readings of `inv` that came out of some file OTHER than its
/// authority, grouped by that file, first-appearance order kept so two
/// renders of one tree read the same.
pub(crate) fn foreign_sources(inv: &Invariant) -> Vec<(String, Vec<String>)> {
    let Grounding::Derived(readings) = &inv.grounding else {
        return Vec::new();
    };
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for r in readings.iter().filter(|r| r.from != inv.authority) {
        match out.iter_mut().find(|(f, _)| f == &r.from) {
            Some((_, values)) => {
                if !values.contains(&r.value) {
                    values.push(r.value.clone());
                }
            }
            None => out.push((r.from.clone(), vec![r.value.clone()])),
        }
    }
    out
}

/// The invariant half, rendered FOR ONE LANE: the invariants that lane
/// can act on, and no line from the other (c8faa7f3).
///
/// A lane with no invariant in this tree gets a line saying so rather
/// than an empty header — silence reads as "nothing to know here",
/// which is a claim this function is in no position to make.
pub(crate) fn invariant_section(invs: &[Invariant], lane: &str) -> String {
    invariant_section_with_references(invs, lane, &std::collections::BTreeSet::new())
}

pub(crate) fn invariant_section_with_references(
    invs: &[Invariant],
    lane: &str,
    quoted: &std::collections::BTreeSet<String>,
) -> String {
    let mine: Vec<&Invariant> = invs.iter().filter(|i| i.lanes.contains(&lane)).collect();
    let mut out = format!(
        "== THE INVARIANTS — for the `{lane}` lane, each read out of the file named \
         after it (a value read elsewhere names its own file), or marked as written ==\n"
    );
    if mine.is_empty() {
        out.push_str(&format!(
            "\nNo invariant in this tree is filed under the `{lane}` lane.\n"
        ));
        return out;
    }
    for inv in mine {
        // A written invariant says so beside its authority: the file
        // is still the one to go read, and the reader is told the
        // sentences did not come out of it (c94ddc6f).
        let mark = match inv.grounding {
            Grounding::Written => format!(" {WRITTEN_MARK}"),
            Grounding::Derived(_) => String::new(),
        };
        out.push_str(&format!("\n{}   [{}{mark}]\n", inv.name, inv.authority));
        if quoted.contains(inv.name) {
            out.push_str(&format!(
                "    See invariant:{} in THE RULES below; its body and sources are in this START.\n",
                inv.name
            ));
            continue;
        }
        for l in block(inv) {
            out.push_str(&format!("    {l}\n"));
        }
    }
    out
}

/// What a reader sees of `inv` under its header, wherever it is read:
/// its lines, then one attribution per file OTHER than its authority
/// that a substituted value came out of, grouped by that file and in
/// the order the values were read. One authority standing for every
/// value is what let the gate's gid ride under a file that does not
/// contain it (d334116c).
///
/// Both renderers read this — the invariants section and a rules
/// document's `{{invariant:<name>}}` quote — because until 2026-09-22
/// the quote printed only the lines, and builder rule 2 handed the dev
/// pod's cgroup to a reader with no file to check it against, on the
/// day the same figure was found stale in four places (a7469d74). One
/// function, so the value and its source cannot part by which of the
/// two a reader reads.
pub(crate) fn block(inv: &Invariant) -> Vec<String> {
    inv.lines
        .iter()
        .cloned()
        .chain(
            foreign_sources(inv)
                .into_iter()
                .map(|(from, values)| foreign_source_line(&values, &from)),
        )
        .collect()
}

/// The packet half: the envelope, the step it is at, EVERY metadata key
/// verbatim, and every key of every completed step's metadata likewise.
///
/// Untruncated on purpose. `boss job get` fits values to the terminal,
/// which is right for scanning a list; here a clipped claim is the
/// defect — it is what sent two briefs to memory for the rest of the
/// sentence and got the packet's own class wrong. Keys are sorted so two
/// reads of one packet print in the same order.
///
/// `at` is the step this brief is FOR — [`selected_step`]'s answer — and
/// never re-derived here (backlog 4661a4a6): a packet can be at two
/// steps, and the position line must name the one the reader holds.
///
/// The legacy whole-packet rendering, which every caller now reaches
/// through [`render_for`]; kept by name for the tests that pin it.
#[cfg(test)]
pub(crate) fn packet_section(job: &Value, at: Option<&Value>) -> String {
    packet_section_for(job, at, None)
}

/// [`packet_section`], with the values a bounded START lists in THE
/// ORIGINALS instead of printing (design e72dc7c9). `None` is the legacy
/// whole-packet rendering, byte for byte. With a set, every block still
/// names how many keys it holds and says how many are listed, so a reader
/// can see that a value exists and where to read it — nothing is dropped,
/// only moved to the manifest the contract binds.
pub(crate) fn packet_section_for(
    job: &Value,
    at: Option<&Value>,
    listed: Option<&BTreeSet<String>>,
) -> String {
    let g = |k: &str| job.get(k).and_then(Value::as_str).unwrap_or("-");
    // Read as served, word or number (design 67f17da0 D3, 2026-12-09).
    let priority = boss_core::priority::spelt(&job["priority"]).unwrap_or_else(|| "-".into());
    let heading = match listed {
        None => "== THE PACKET — verbatim from the system of record, not summarised ==",
        Some(_) => {
            "== THE PACKET — its REQUIRED inputs verbatim from the system of record \
             (execution-inputs/v1); the values it lists instead are in THE ORIGINALS, after \
             THE RUN =="
        }
    };
    let keep = |pointer: String| listed.is_none_or(|l| !l.contains(&pointer));
    let mut out = format!(
        "{heading}\n\n\
         {}\n{}   kind {}   status {}   priority {}   opened {}\n",
        crate::envelope::job_title(job).unwrap_or("-"),
        crate::envelope::job_id(job).unwrap_or("-"),
        g("kind"),
        g("status"),
        priority,
        g("opened_on"),
    );
    match at {
        // THE STEP IS NAMED THE WAY THE SURFACE NAMES IT (c8faa7f3).
        // This line used to print the `spec_slug` alone — "now at:
        // measure (ready)" — and there is no step TITLED measure: the
        // title is "Inventory the page and the department's needs",
        // and the slug is a key no page shows. A reader who cannot
        // find the thing the brief named learns to mistrust the brief,
        // so both are printed, the title first, with the handle beside
        // it.
        Some(step) => {
            let l = crate::envelope::step_line(step);
            out.push_str(&format!("now at: {}\n", l.title));
            out.push_str(&format!(
                "        step `{}`, kind {}, status {}, {}{}\n",
                l.slug,
                l.kind,
                l.status,
                match &l.assignee {
                    Some(a) => format!("held by {a}"),
                    None => "unassigned".to_string(),
                },
                match &l.authority_role {
                    Some(r) => format!(", authority role {r}"),
                    None => String::new(),
                },
            ));
        }
        None => out.push_str("now at: no ready or active step\n"),
    }

    let all = sorted_metadata(job);
    // In a bounded START the classifications are rendered where they act,
    // in THE ORIGINALS (`execution_inputs::leaves` says why).
    let md: BTreeMap<String, Value> = all
        .iter()
        .filter(|(k, _)| {
            keep(boss_jobs::execution_inputs::Source::Job { key: (*k).clone() }.pointer())
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    out.push_str(&format!(
        "\nmetadata ({} key(s)), {}:\n",
        all.len(),
        listed_phrase(all.len(), md.len(), listed.is_some())
    ));
    out.push_str(&key_blocks(&md));

    // EVERY COMPLETED STEP'S METADATA, IN FULL (backlog 3cdad35a,
    // measured by builder run df220512 on 3bc896be, 2026-09-23). The
    // record of what a packet has already decided lives on its steps,
    // not in its own metadata: triage's `evidence` and `disposition`,
    // the `design_id` of the approved design that answers it. That
    // brief showed an item as an open question while its steps carried
    // the design approved two days earlier, and every dispatch since
    // has carried an operator note telling the builder to GET the
    // steps by hand. Completed steps only — a skipped step recorded no
    // work, and the step the packet is AT is THE STEP section's — and
    // every key, uncurated, for the reason the job's own are.
    for step in crate::envelope::steps(job)
        .into_iter()
        .filter(|s| s.get("status").and_then(Value::as_str) == Some("completed"))
    {
        let l = crate::envelope::step_line(step);
        let s = |k: &str| step.get(k).and_then(Value::as_str);
        let all = sorted_metadata(step);
        // The slug a pointer names this step by — the same reader the
        // contract's own addressing uses (spec_slug, else the id).
        let slug = s("spec_slug").or_else(|| s("id")).unwrap_or_default();
        let md: BTreeMap<String, Value> = all
            .iter()
            .filter(|(k, _)| {
                keep(
                    boss_jobs::execution_inputs::Source::Step {
                        slug: slug.to_string(),
                        key: (*k).clone(),
                    }
                    .pointer(),
                )
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        out.push_str(&format!(
            "\ncompleted step `{}` — {}, kind {}{}{}, metadata ({} key(s)), {}:\n",
            l.slug,
            l.title,
            l.kind,
            s("completed_by")
                .map(|b| format!(", by {b}"))
                .unwrap_or_default(),
            s("completed_at")
                .map(|t| format!(" at {t}"))
                .unwrap_or_default(),
            all.len(),
            listed_phrase(all.len(), md.len(), listed.is_some()),
        ));
        // Each correction the server handed this step, printed under
        // the field it corrects (design 4105b020): the original stays
        // in full, and the correction arrives beside it rather than in
        // a job-metadata key the reader would have to think to open.
        let corrections: Vec<&Value> = step
            .get("corrections")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        out.push_str(&key_blocks_corrected(&md, &corrections));
    }
    out
}

/// How a metadata block's header says what it prints: `in full` for the
/// legacy rendering, and for a bounded one how many keys are printed and
/// how many are listed in THE ORIGINALS.
fn listed_phrase(all: usize, printed: usize, bounded: bool) -> String {
    if !bounded {
        return "in full".to_string();
    }
    match all - printed {
        0 => "every one printed in full".to_string(),
        n => format!("{printed} printed in full, {n} listed in THE ORIGINALS"),
    }
}

/// [`key_blocks`], with each key followed by the corrections that name
/// it as their `field`.
fn key_blocks_corrected(md: &BTreeMap<String, Value>, corrections: &[&Value]) -> String {
    md.iter()
        .map(|(k, v)| key_blocks([(k, v)]) + &correction_lines(k, corrections))
        .collect()
}

/// The lines a reader of `field` owes the corrections of it, in the
/// list's order. A correction later withdrawn says by which entry; a
/// withdrawal names the entry it withdraws. `reads` / `should read` /
/// `why` keep their own lines, because the prose here is exactly the
/// kind that was damaged once already.
fn correction_lines(field: &str, corrections: &[&Value]) -> String {
    let s = |c: &Value, k: &str| c.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let index = |c: &Value| c.get("index").and_then(Value::as_u64);
    let mut out = String::new();
    for c in corrections
        .iter()
        .filter(|c| c.get("field").and_then(Value::as_str) == Some(field))
    {
        let i = index(c)
            .map(|i| i.to_string())
            .unwrap_or_else(|| "?".into());
        let signed = format!("by {} at {}", s(c, "by"), s(c, "at"));
        if let Some(target) = c.get("withdraws").and_then(Value::as_u64) {
            out.push_str(&format!(
                "    ↳ correction [{i}] withdraws [{target}], {signed}: {}\n",
                s(c, "why")
            ));
            continue;
        }
        let withdrawn_by = corrections
            .iter()
            .find(|w| {
                index(c).is_some_and(|i| w.get("withdraws").and_then(Value::as_u64) == Some(i))
            })
            .and_then(|w| index(w))
            .map(|w| format!(" (withdrawn by [{w}])"))
            .unwrap_or_default();
        out.push_str(&format!(
            "    ↳ correction [{i}]{withdrawn_by}, {signed}:\n"
        ));
        for (label, key) in [
            ("reads:       ", "reads"),
            ("should read: ", "should_read"),
            ("why:         ", "why"),
        ] {
            let text = s(c, key);
            if key == "why" && text.is_empty() {
                continue;
            }
            let mut lines = text.lines();
            out.push_str(&format!("        {label} {}\n", lines.next().unwrap_or("")));
            for more in lines {
                out.push_str(&format!(
                    "        {:width$} {more}\n",
                    "",
                    width = label.len()
                ));
            }
        }
    }
    out
}

/// A row's `metadata`, keys sorted so two reads print in one order.
fn sorted_metadata(row: &Value) -> BTreeMap<String, Value> {
    row.get("metadata")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// Each key and its value verbatim — a string as its own lines, any
/// other value as JSON — indented under the key. The one "in full"
/// shape every metadata block in the brief prints.
fn key_blocks<'a>(md: impl IntoIterator<Item = (&'a String, &'a Value)>) -> String {
    let mut out = String::new();
    for (k, v) in md {
        // A design's EXHIBITS are the one key not printed verbatim
        // (design 26a89f11): each is an HTML document up to 256 KB that
        // no terminal renders, so it is LISTED — anchor, title, size,
        // hash — never dumped and never dropped.
        if k == "exhibits"
            && let Some(items) = v.as_array()
        {
            out.push_str(&format!(
                "\n  {k}: ({} — HTML, rendered on the design review page, /engineering/architecture; listed, not printed)\n",
                items.len()
            ));
            for e in items {
                out.push_str(&format!("    {}\n", exhibit_line(e)));
            }
            continue;
        }
        let rendered = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        out.push_str(&format!("\n  {k}:\n"));
        for line in rendered.lines() {
            out.push_str(&format!("    {line}\n"));
        }
        if rendered.is_empty() {
            out.push_str("    (empty)\n");
        }
    }
    out
}

/// One exhibit as a line a terminal can hold: anchor, title, the html's
/// size in UTF-8 bytes, and its sha256 — enough to know exactly which
/// rendering a reviewer saw and to check a copy against it. An exhibit
/// over the inline bound rides as a `file_ref` into the file store
/// (design 26a89f11's second arm): its size and hash are the ones the
/// attaching verb confirmed by read-back and recorded beside the ref,
/// listed with the file id a reader fetches it by. An element carrying
/// neither says so rather than inventing a size.
pub(crate) fn exhibit_line(e: &Value) -> String {
    use sha2::{Digest, Sha256};
    let s = |k: &str| e.get(k).and_then(Value::as_str);
    let anchor = s("anchor").unwrap_or("?");
    let title = s("title").unwrap_or("(untitled)");
    match (s("html"), s("file_ref")) {
        (Some(html), _) => format!(
            "{anchor} — {title} — {} bytes — sha256 {}",
            html.len(),
            hex::encode(Sha256::digest(html.as_bytes()))
        ),
        (None, Some(file)) => {
            let size = e
                .get("size_bytes")
                .and_then(Value::as_u64)
                .map_or("size not recorded".to_string(), |n| format!("{n} bytes"));
            let sha =
                s("sha256").map_or("sha256 not recorded".to_string(), |h| format!("sha256 {h}"));
            format!("{anchor} — {title} — {size} — {sha} — file {file}")
        }
        (None, None) => format!("{anchor} — {title} — no inline html and no file_ref"),
    }
}

/// The step the packet is AT — ready or active — if it has one.
pub(crate) fn now_step(job: &Value) -> Option<&Value> {
    crate::envelope::steps(job)
        .into_iter()
        .find(|s| crate::envelope::step_line(s).now)
}

/// THE STEP A BRIEF IS FOR — the one every section that names a step
/// reads (backlog 4661a4a6, measured by landed review 06b3f635 on cost
/// car b58e8c36, 2026-10-11). `selector` is the step the caller already
/// chose: `boss dispatch --step <slug>` claims THAT step and files the
/// run under it. Every section used to re-derive the step as
/// [`now_step`] — the FIRST open one — so a car at `proven` and
/// `landed-review` claimed `landed-review` for the reviewer and printed
/// THE STEP "Proven in prod", with `proof` and `verified` required, in
/// the same START. With no selector (`boss brief <packet>`) it is
/// [`now_step`], exactly as before. A selector the packet does not
/// carry is refused rather than answered with another step: the brief
/// is the contract the reader works to, and one naming the wrong step
/// is worse than none.
pub(crate) fn selected_step<'a>(
    job: &'a Value,
    selector: Option<&str>,
) -> Result<Option<&'a Value>> {
    let Some(slug) = selector else {
        return Ok(now_step(job));
    };
    crate::envelope::step_named(job, slug, |s| crate::envelope::step_line(s).now)
        .map_err(anyhow::Error::msg)?
        .map(Some)
        .with_context(|| {
            format!(
                "packet {} has no step `{slug}` to brief — refusing to print another step's \
                 specification in its place",
                crate::envelope::job_id(job).unwrap_or("?")
            )
        })
}

/// ONE BRIEF OF SEVERAL (backlog 05b9a54d). With no selector a brief is
/// for [`now_step`], the FIRST open step, and on a packet at two — a car
/// with `proven` ready before `landed-review`, an item with triage and
/// measure both open — it said nothing about the other, so its reader
/// took one step's contract for the packet's whole. This names the step
/// chosen and every other ready or active one, and the line that briefs
/// another. `None` when there is nothing else open to choose.
pub(crate) fn several_open_steps(job: &Value, at: Option<&Value>) -> Option<String> {
    let chosen = at?;
    let others: Vec<String> = crate::envelope::steps(job)
        .into_iter()
        .filter(|s| !std::ptr::eq(*s, chosen))
        .map(crate::envelope::step_line)
        .filter(|l| l.now)
        .map(|l| format!("`{}`", l.slug))
        .collect();
    if others.is_empty() {
        return None;
    }
    Some(format!(
        "== ONE BRIEF OF SEVERAL — this packet has {} open steps ==\n\n\
         No --step was given, so this brief is for `{}`, the first open step.\n\
         Also open: {}.\n\
         Brief another with: boss brief {} --step <slug>\n",
        others.len() + 1,
        crate::envelope::step_line(chosen).slug,
        others.join(", "),
        crate::envelope::job_id(job).unwrap_or("<packet>"),
    ))
}

/// The keys of a step's metadata that are NOT its specification: the
/// agent block (the run section already states model, budget and
/// effort) and the two the `now at` line already printed.
fn not_the_spec(key: &str) -> bool {
    key.starts_with("agent_") || key == "authority_role" || key == "audience"
}

/// THE STEP'S OWN SPECIFICATION, VERBATIM — the half a brief withheld
/// (backlog c8faa7f3, measured on analyst run d5e0f287, 2026-09-19).
///
/// The packet half prints JOB metadata. The thing an executor works
/// FROM lives on the STEP: its `procedure` (1915 characters on the
/// page-audit `measure` step) and its `fields`, which are what
/// required-at-done will refuse a completion for. Neither was printed,
/// so the brief's own premise — that it saves the reader a fetch of
/// the packet — was false for every profile whose deliverable is the
/// step.
///
/// Rendered whenever the step HAS a specification, not when a profile
/// is guessed to want one: a `build` step that carries only its agent
/// block has nothing to show and prints nothing, which is why a
/// builder's brief is unchanged by this.
///
/// `step` is [`selected_step`]'s answer, handed in rather than found
/// here (4661a4a6).
pub(crate) fn step_section(step: &Value) -> Option<String> {
    let l = crate::envelope::step_line(step);
    let fields: Vec<&Value> = step
        .get("fields")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let spec: BTreeMap<String, Value> = step
        .get("metadata")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter(|(k, _)| !not_the_spec(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    if fields.is_empty() && spec.is_empty() {
        return None;
    }

    let mut out = format!(
        "== THE STEP — its own specification, verbatim from the step ==\n\n{} — step `{}`, \
         kind {}, status {}\n",
        l.title, l.slug, l.kind, l.status
    );
    if !fields.is_empty() {
        out.push_str("\nrequired at done — the step's own `fields`:\n");
        for f in fields {
            let g = |k: &str| f.get(k).and_then(Value::as_str).unwrap_or("?");
            // A declared sibling-enum exception (design 5415496a Q1) is
            // part of the contract: a brief that printed a bare REQUIRED
            // would hide the exit the row grants (backlog 7c0fd1e3).
            let unless = f
                .get("optional_when")
                .and_then(|w| {
                    let values: Vec<&str> = w
                        .get("values")?
                        .as_array()?
                        .iter()
                        .filter_map(Value::as_str)
                        .collect();
                    Some(format!(
                        " (not when {} is {})",
                        w.get("field")?.as_str()?,
                        values.join("|")
                    ))
                })
                .unwrap_or_default();
            let required = match f.get("required").and_then(Value::as_bool) {
                Some(true) => format!("REQUIRED{unless}"),
                _ => "optional".to_string(),
            };
            out.push_str(&format!(
                "  {}   {}   {}   filled by {}\n",
                g("name"),
                g("field_type"),
                required,
                g("filled_by"),
            ));
        }
    }
    out.push_str(&key_blocks(&spec));
    Some(out)
}

/// The stored `procedure` on the step the brief is FOR, with the slug
/// it belongs to — the text [`step_section`] renders as the executor's
/// specification.
fn stored_procedure(step: &Value) -> Option<(String, String)> {
    let text = step
        .get("metadata")?
        .get(PROCEDURE_KEY)?
        .as_str()?
        .to_string();
    Some((crate::envelope::step_line(step).slug, text))
}

/// The `procedure` the CURRENT Workflow row authors for that step —
/// `steps[].metadata_defaults`, which is the place a step's procedure
/// is copied FROM at materialisation.
fn authored_procedure(row: &Value, slug: &str) -> Option<String> {
    row.get("steps")?
        .as_array()?
        .iter()
        .find(|s| s.get("title").and_then(Value::as_str) == Some(slug))?
        .get("metadata_defaults")?
        .get(PROCEDURE_KEY)?
        .as_str()
        .map(str::to_string)
}

/// The one key this section dates. Spelled once here rather than at
/// each of the three reads.
const PROCEDURE_KEY: &str = "procedure";

/// WHICH VERSION OF THE SPECIFICATION BELOW THIS PACKET IS RUNNING
/// (backlog 794e8d61).
///
/// A step's `procedure` is copied out of the Workflow row's
/// `metadata_defaults` at MATERIALISATION, so a packet carries the
/// prose that was current when it was OPENED, permanently: publishing
/// v3 changes what future packets materialise and nothing else. The
/// brief renders that stored text as the executor's specification and
/// said nothing about its age, so the lag could not be seen, measured,
/// or decided about — 47 page-audit packets were open on v2 when this
/// was filed, and roughly 94 completions were due to run against
/// superseded instructions.
///
/// THE VERSION PAIR ALONE OVER-REPORTS, so the verdict is the
/// comparison: a packet two versions behind whose own step was never
/// edited is running current prose. `active` is the registry's active
/// row (`GET /api/workflows/{kind}`), read best-effort by the caller —
/// what is NOT known is said rather than assumed, because a brief that
/// silently claims currency is this defect wearing a different face.
///
/// It reports a TEXT difference, not an edit: a `{token}` in the
/// authored default expands at materialisation, so the two strings can
/// differ without the protocol having moved. Naming the two versions
/// is what makes the difference checkable by hand.
/// `at` is the step the brief is FOR ([`selected_step`]), so the
/// procedure it dates is the one THE STEP section prints (4661a4a6).
pub(crate) fn protocol_section(
    job: &Value,
    at: Option<&Value>,
    active: Option<&Value>,
) -> Option<String> {
    let pinned = job.get("workflow_version").and_then(Value::as_i64)?;
    let kind = job.get("kind").and_then(Value::as_str).unwrap_or("-");
    let mut out = String::from(
        "== THE PROTOCOL — which version of the specification below this packet is running \
         ==\n\n",
    );
    let current = active
        .and_then(|r| r.get("version"))
        .and_then(Value::as_i64);
    let Some(current) = current else {
        out.push_str(&format!(
            "{kind} v{pinned}, pinned at admission. The registry's current version was not \
             read, so whether the specification below is still the published one is \
             unknown.\n"
        ));
        return Some(out);
    };
    if current <= pinned {
        out.push_str(&format!(
            "{kind} v{pinned}, pinned at admission, and v{current} is the registry's active \
             version — the specification below is current.\n"
        ));
        return Some(out);
    }
    let behind = current - pinned;
    out.push_str(&format!(
        "{kind} v{pinned}, pinned at admission. The registry's active version is v{current}, \
         so this packet is {behind} {} behind it — in-flight packets stay on the version \
         they were admitted under.\n",
        if behind == 1 { "version" } else { "versions" }
    ));
    if let Some((slug, stored)) = at.and_then(stored_procedure) {
        match active.and_then(|r| authored_procedure(r, &slug)) {
            Some(authored) if authored == stored => out.push_str(&format!(
                "The `{slug}` procedure below is the v{pinned} text and v{current}'s text for \
                 that step is identical — the published versions did not touch it.\n"
            )),
            Some(_) => out.push_str(&format!(
                "The `{slug}` procedure below is the v{pinned} text and v{current}'s text for \
                 that step is DIFFERENT, so an edit published since this packet opened did \
                 NOT reach it: a procedure is copied out of the Workflow row at \
                 materialisation and never re-read. Read v{current}'s at \
                 /api/workflows/{kind} before completing this step.\n"
            )),
            None => out.push_str(&format!(
                "v{current} authors no `{PROCEDURE_KEY}` for step `{slug}`, so the text below \
                 has no current counterpart to be compared against.\n"
            )),
        }
    }
    Some(out)
}

/// The line that tells the brief-writer what to do with this output: a
/// brief REFERENCES the invariants and lets the builder read the packet,
/// rather than carrying a retyped copy of either.
pub(crate) const HOW_TO_USE: &str = "\
A brief built on this output is three paragraphs of packet-specific reasoning
plus one reference: `boss brief <packet>` — and nothing retyped. Restating
an invariant here in a brief is how the uid fact came to be wrong ten times
(backlog cc9ddc5d).";

/// The repo whose files the invariants are derived from: the worktree
/// the caller is standing in. Asked of git rather than guessed, so a
/// call from a subdirectory or a worktree lands on the right root.
pub(crate) fn repo_root() -> Result<PathBuf> {
    repo_root_at(&std::env::current_dir().context("reading the current directory")?)
}

pub(crate) fn repo_root_at(cwd: &std::path::Path) -> Result<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("could not run git rev-parse --show-toplevel")?;
    if !out.status.success() {
        bail!(
            "not inside a git worktree, so the invariants have no tree to be derived from: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if root.is_empty() {
        bail!("git rev-parse --show-toplevel answered nothing");
    }
    Ok(PathBuf::from(root))
}

/// The profile a packet's current step is briefed under, read through
/// the ONE reader `boss dispatch` uses ([`crate::dispatch::settings_for`]):
/// the step's own projection, else the block the active Workflow row
/// declares for it, else [`crate::documents::DEFAULT_PROFILE`]. A
/// packet with no open step — or no packet at all, or no row read —
/// is briefed as the default, because the rules document is what the
/// reader came for and a blank brief helps nobody.
///
/// Measured 2026-09-19 on page-audit c0d2caf0: the live `measure` step
/// carries `procedure`, `audience` and `authority_role` but NO agent
/// block — the projection is not on these packets — so reading only the
/// step answered `builder` for a step the Workflow row declares
/// `analyst`, and the brief a human read before dispatching was the
/// other lane's. The row is best effort at the call site: an extra
/// call that cannot be made still leaves a brief worth printing.
pub(crate) fn profile_for(job: Option<&Value>, row: Option<&Value>) -> String {
    profile_at(job.and_then(now_step), row)
}

/// The profile declared for ONE step, by either half of the one reader,
/// else the default lane. `boss brief --step` resolves the lane from the
/// step it was asked for, not the first open one (05b9a54d), so the
/// brief's profile and THE STEP it prints name the same step.
pub(crate) fn profile_at(step: Option<&Value>, row: Option<&Value>) -> String {
    step.and_then(|s| crate::dispatch::settings_for(s, row))
        .map_or_else(
            || crate::documents::DEFAULT_PROFILE.to_string(),
            |s| s.profile,
        )
}

/// The registry's ACTIVE Workflow row for this packet's kind, read
/// best-effort. Two readers now — the lane fallback above and
/// [`protocol_section`] — so it is ONE call, not two (794e8d61).
pub(crate) async fn active_row(
    http: &crate::machine_http::MachineClient,
    job: &Value,
) -> Option<Value> {
    let kind = job.get("kind").and_then(Value::as_str)?;
    crate::sor_client::api(
        http,
        reqwest::Method::GET,
        &format!("/api/workflows/{kind}"),
        None,
    )
    .await
    .ok()?
}

/// The whole brief, rendered FOR A PROFILE: the packet (when there is
/// one), the step's own specification (when it has one), the
/// invariants OF THAT PROFILE'S LANE, the line that says how to use
/// them, and the rules document. One function so `boss brief` and the
/// prompt `boss dispatch` prints cannot drift apart (CLAUDE.md 9a).
///
/// The profile decides ONE thing here — the lane — and it decides it
/// through the document bundle, so what a profile is briefed with and
/// what it is told are edited in one place (c8faa7f3). There is no
/// second renderer: a lane that files no invariant of its own simply
/// prints none.
///
/// What origin/main and the landed cars already say about the packet
/// (`prior_work`, backlog 7562d7a0) is placed directly under the
/// packet: the reader meets the evidence that the fix may already
/// exist before the procedure that asks them to build it. Both `boss
/// brief` and `boss dispatch` read it the same way and pass it here, so
/// the two cannot disagree about it. The `trailer` is the dispatching
/// session's own commit trailer, when it supplied one
/// (`documents::TRAILER_ENV`, backlog 89d1572c) — read at the verb's
/// edge, so this renderer stays a function of its arguments.
///
/// `step` is the step the caller SELECTED — `boss dispatch` passes the
/// slug it claimed, `boss brief` passes none — and it is resolved ONCE
/// here, by [`selected_step`], so the position line, THE PROTOCOL's
/// procedure, THE STEP and the profile the caller resolved from that
/// same step cannot name two different steps (backlog 4661a4a6).
#[cfg(test)]
pub(crate) fn render_with(
    repo: &Path,
    job: Option<&Value>,
    step: Option<&str>,
    profile: &str,
    active: Option<&Value>,
    trailer: Option<&str>,
    prior: Option<&crate::prior_work::PriorWork>,
    repair: Option<&crate::dispatch::Repair>,
) -> Result<String> {
    render_for(
        repo, job, step, profile, active, trailer, prior, repair, None, None,
    )
}

/// [`render_with`], with the values a bounded START lists rather than
/// prints (`crate::start_inputs`, design e72dc7c9). The ONE renderer
/// still: every other section is the legacy brief's, so the two contracts
/// cannot drift apart in anything but which packet values they print.
pub(crate) fn render_for(
    repo: &Path,
    job: Option<&Value>,
    step: Option<&str>,
    profile: &str,
    active: Option<&Value>,
    trailer: Option<&str>,
    prior: Option<&crate::prior_work::PriorWork>,
    repair: Option<&crate::dispatch::Repair>,
    listed: Option<&BTreeSet<String>>,
    prior_review: Option<&str>,
) -> Result<String> {
    Ok(render_start(
        repo,
        job,
        step,
        profile,
        active,
        trailer,
        prior,
        repair,
        listed,
        prior_review,
    )?
    .into_text())
}

/// Render the brief and account for each section where it is appended.
pub(crate) fn render_start(
    repo: &Path,
    job: Option<&Value>,
    step: Option<&str>,
    profile: &str,
    active: Option<&Value>,
    trailer: Option<&str>,
    prior: Option<&crate::prior_work::PriorWork>,
    repair: Option<&crate::dispatch::Repair>,
    listed: Option<&BTreeSet<String>>,
    prior_review: Option<&str>,
) -> Result<crate::start_inputs::RenderedStart> {
    let invs = invariants(repo)?;
    let lane = crate::documents::lane(repo, profile)?;
    let mut out = crate::start_inputs::RenderedStart::default();
    // Which sections this brief prints that a rules document may leave a
    // span of itself to (`documents::STATING`), recorded where each is
    // pushed so the rules cannot point at a section that is not here.
    let mut stated: BTreeSet<&str> = BTreeSet::new();
    if let Some(job) = job {
        use boss_jobs::rescope::{FINISH_LINE, REQUEST, finish_line_stated};

        let at = selected_step(job, step)?;
        if job.get("kind").and_then(Value::as_str) == Some("backlog-item")
            && !finish_line_stated(job["metadata"].get(FINISH_LINE))
            && let Some(ask) = job["metadata"]
                .get(REQUEST)
                .and_then(|request| request.get("ask"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|ask| !ask.is_empty())
        {
            use boss_jobs::execution_inputs::Source;
            let source = Source::Job {
                key: REQUEST.to_owned(),
            };
            let shown = if listed.is_some_and(|entries| entries.contains(&source.pointer())) {
                "Read the rescope request in THE ORIGINALS."
            } else if ask.len() > 512 {
                "Read the rescope request in THE PACKET."
            } else {
                ask
            };
            out.push("Rescope request", "== RESCOPE REQUEST ==\n\n");
            out.push("Rescope request", shown);
            out.push("Framing", "\n\n");
        }
        out.push("Packet", &packet_section_for(job, at, listed));
        out.push("Framing", "\n");
        if step.is_none()
            && let Some(several) = several_open_steps(job, at)
        {
            out.push("Open steps", &several);
            out.push("Framing", "\n");
        }
        // DIRECTLY UNDER THE PACKET (backlog 486dde37): whether its car
        // is gated held is a fact of the packet, and the builder meets it
        // before anything that tells it how to gate. The list is read
        // only for a marked packet, and an unreadable one is said.
        if crate::trust_boundary::declared(job).is_some() {
            let areas = crate::trust_boundary::read_areas(repo).ok();
            if let Some(trust) = crate::trust_boundary::brief_section(job, areas.as_deref()) {
                out.push("Trust boundary", &trust);
                out.push("Framing", "\n");
                if crate::trust_boundary::states_the_hold(job) {
                    stated.insert(crate::documents::TRUST_BOUNDARY);
                }
            }
        }
        // A repair run meets the car it repairs, and the findings it
        // answers, before anything telling it how to build (99b7ae76).
        if let Some(r) = repair {
            out.push("Repair", &crate::dispatch::repair_section(r));
            out.push("Framing", "\n");
            stated.insert(crate::documents::REPAIR);
        }
        if let Some(named) = prior.and_then(crate::prior_work::section) {
            out.push("Prior work", &named);
            out.push("Framing", "\n");
        }
        // ABOVE the specification it dates (794e8d61): a reader meets
        // the age of the prose before the prose.
        if let Some(protocol) = protocol_section(job, at, active) {
            out.push("Protocol and step", &protocol);
            out.push("Framing", "\n");
        }
        if let Some(review) = prior_review {
            out.push("Prior review", review.trim_end());
            out.push("Framing", "\n\n");
        }
        if let Some(step) = at.and_then(step_section) {
            out.push("Protocol and step", &step);
            out.push("Framing", "\n");
        }
    }
    let (invariant_text, rules_text) =
        crate::documents::sections(repo, profile, &invs, &lane, trailer, &stated)?;
    out.push("Invariants", &invariant_text);
    out.push("Framing", &format!("\n{HOW_TO_USE}\n\n"));
    out.push("Rules", &rules_text);
    Ok(out)
}

pub async fn run(
    packet_ref: Option<String>,
    profile_override: Option<String>,
    step: Option<String>,
) -> Result<()> {
    let repo = repo_root()?;
    let http = crate::sor_client::machine_client()?;
    let job = match packet_ref {
        Some(r) => {
            let id = crate::job::fetch_and_resolve(&http, &r).await?;
            Some(
                crate::sor_client::api(
                    &http,
                    reqwest::Method::GET,
                    &format!("/api/jobs/{id}"),
                    None,
                )
                .await?
                .context("the packet read returned no body")?,
            )
        }
        None => None,
    };
    // WHAT A HAND-RUN BRIEF RENDERS AS (c8faa7f3). `boss brief
    // <packet>` is also read by a human before dispatching, with no
    // profile implied. It renders as THE DISPATCH WOULD: the step's own
    // projection when it carries one, else the Workflow row's block for
    // that step — through `dispatch::settings_for`, which is the SAME
    // FUNCTION the dispatch resolves with rather than a second copy of
    // its order (dacee8cc) — so the human reads what the agent will
    // read. With no packet, or nothing declaring a profile anywhere,
    // it is `builder`, exactly as before profiles existed.
    // `--profile` names a lane without dispatching anything.
    // `--step` names the step (05b9a54d): the lane is read off THAT
    // step, and a slug the packet does not carry is refused here, before
    // anything else is read, by the renderer's own selector.
    if step.is_some() && job.is_none() {
        anyhow::bail!("--step names a step of a packet, and no packet was given");
    }
    let active = match job.as_ref() {
        Some(j) => active_row(&http, j).await,
        None => None,
    };
    // And through the SAME venue door (6a34e9bc): a packet whose
    // deliverable is a tenant repo is briefed as the tenant builder the
    // dispatch would hand it to — or refused, as the dispatch would.
    let profile = match (profile_override, job.as_ref()) {
        (Some(p), _) => p,
        (None, Some(j)) => {
            let at = selected_step(j, step.as_deref())?;
            let declared = profile_at(at, active.as_ref());
            let slug = at
                .and_then(|s| s.get("spec_slug"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            crate::dispatch::venue_in(&repo, j, slug, &declared)?.profile
        }
        (None, None) => profile_for(None, active.as_ref()),
    };
    let fetch = |path: String| {
        let http = &http;
        async move { crate::sor_client::api(http, reqwest::Method::GET, &path, None).await }
    };
    print!(
        "{}",
        render_reading(
            &repo,
            job.as_ref(),
            step.as_deref(),
            &profile,
            active.as_ref(),
            fetch,
            crate::review_verdict::forge_sha,
        )
        .await?
    );
    Ok(())
}

/// EVERYTHING `boss brief` READS BEYOND THE PACKET, AND THE RENDER (review
/// 097cb662 N1): what is already named, the repair, then [`render_with`].
/// One seam, so a test renders through the very call `run` makes — mutant
/// M4, passing `None` for the repair here, survived every test while the
/// reads and the render were inline in `run`.
pub(crate) async fn render_reading<F, Fut, G>(
    repo: &Path,
    job: Option<&Value>,
    step: Option<&str>,
    profile: &str,
    active: Option<&Value>,
    fetch: F,
    forge: G,
) -> Result<String>
where
    F: Fn(String) -> Fut + Sync,
    Fut: std::future::Future<Output = Result<Option<Value>>> + Send,
    G: Fn(&str) -> Result<String>,
{
    // What is already named (7562d7a0): read as the dispatch reads it,
    // so a human reading the brief before dispatching sees what the
    // agent will.
    let prior = match job.and_then(crate::prior_work::item_of) {
        Some(item) => {
            let cars = crate::prior_work::read_cars(item, &fetch).await;
            Some(crate::prior_work::assemble(repo, item, cars))
        }
        None => None,
    };
    // The repair (f2b4385a): read as the dispatch reads it, so a car a
    // review sent back with changes is named in a hand-run brief too —
    // and a read that failed is SAID, never taken for "no repair owed"
    // (review 097cb662 B1). A delivery read-back takes none, as its
    // dispatch takes none (c84fffc5).
    let read_back = job.is_some_and(|j| {
        crate::dispatch::choose_step(j, step)
            .is_ok_and(|s| crate::dispatch::is_delivery_read_back(j, s))
    });
    let repair = match job {
        Some(_) if read_back => None,
        Some(j) => repair_for(j, &fetch, &forge).await.unwrap_or_else(|line| {
            eprintln!("boss brief: {line}");
            None
        }),
        None => None,
    };
    let prior_review = prior_review_for(job, step, profile, true, &fetch).await;
    let mut rendered = render_for(
        repo,
        job,
        // `boss brief --step` (05b9a54d): the step the profile was
        // resolved from, or none, which is the first open step and is
        // SAID when it is one of several.
        step,
        profile,
        active,
        crate::documents::supplied_trailer().as_deref(),
        prior.as_ref(),
        repair.as_ref(),
        None,
        prior_review.as_deref(),
    )?;
    rendered.push_str(&packet_evidence_sections(job, profile, true, &fetch).await);
    Ok(rendered)
}

/// Both brief entry points read the same history for the ordinary review
/// step. A delegated run's history must be read under its own identity.
pub(crate) async fn prior_review_for<F, Fut>(
    job: Option<&Value>,
    step: Option<&str>,
    profile: &str,
    read_history: bool,
    fetch: &F,
) -> Option<String>
where
    F: Fn(String) -> Fut + Sync,
    Fut: std::future::Future<Output = Result<Option<Value>>> + Send,
{
    if profile != "reviewer" || !read_history {
        return None;
    }
    let car = job.filter(|job| job["kind"] == "ship-a-change")?;
    let at = selected_step(car, step).ok().flatten()?;
    if at["spec_slug"] != boss_jobs::car::REVIEW_SLUG
        || boss_jobs::car_release::reviewer_of_record(car).is_none()
    {
        return None;
    }
    let said = |read: Result<Option<String>>, heading: &str| {
        read.unwrap_or_else(|why| {
            Some(format!(
                "== {heading} — unavailable ==\n\n{}",
                crate::dispatch::indent_prior_review_text(&format!("{why:#}")),
            ))
        })
    };
    let sections: Vec<String> = [
        said(
            crate::dispatch::read_prior_review(car, fetch).await,
            "PRIOR REVIEW",
        ),
        said(
            crate::dispatch::read_applicable_findings(car, fetch).await,
            "FINDINGS A RELEASE ANSWERS",
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!sections.is_empty()).then(|| sections.join("\n"))
}

/// Both verbs print the same read-only context for builders and reviewers (c6e4d75e).
pub(crate) async fn packet_evidence_sections<F, Fut>(
    job: Option<&Value>,
    profile: &str,
    read_member_packets: bool,
    fetch: F,
) -> String
where
    F: Fn(String) -> Fut + Sync,
    Fut: std::future::Future<Output = Result<Option<Value>>> + Send,
{
    let mut evidence = review_identity_section(job, profile, &fetch).await;
    evidence
        .push_str(&bundle_review_members_section(job, profile, read_member_packets, &fetch).await);
    evidence
        .push_str(&bundle_build_members_section(job, profile, read_member_packets, fetch).await);
    evidence
}

/// A review of a bundle must consider every item the recorded car names.
/// Read the item packets by full ID and show excerpts for navigation.
/// The brief grants no authority and records no member verdict.
async fn bundle_review_members_section<F, Fut>(
    job: Option<&Value>,
    profile: &str,
    read_member_packets: bool,
    fetch: F,
) -> String
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let Some(car) = job.filter(|j| j["kind"] == "ship-a-change" && profile == "reviewer") else {
        return String::new();
    };
    let heading = "\n== BUNDLE REVIEW MEMBERS ==\n";
    let members = match crate::review_verdict::bundle_review_members(car) {
        Ok(members) if members.is_empty() => return String::new(),
        Ok(members) => members,
        Err(why) => return format!("{heading}Member list unread: {why}.\n"),
    };
    let members = members
        .into_iter()
        .map(|(id, role)| (id.to_string(), role))
        .collect();
    let mut out =
        format!("{heading}Read each full packet before judging its scope against the car head.\n");
    out.push_str(
        "Record each judgment with repeated `--member-verdict ITEM=release|changes` flags. \
         The overall verdict is changes if any declared member needs changes.\n",
    );
    append_bundle_member_lines(&mut out, members, None, read_member_packets, fetch).await;
    out
}

/// The approved parent owns the declaration. An interrupted approval can
/// leave only that first write, so verify each member's links before quoting it.
async fn bundle_build_members_section<F, Fut>(
    job: Option<&Value>,
    profile: &str,
    read_member_packets: bool,
    fetch: F,
) -> String
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    use boss_jobs::item_bundle::{self, BUNDLE};
    use uuid::Uuid;

    let Some(job) = job.filter(|job| job["kind"] == "backlog-item" && profile == "builder") else {
        return String::new();
    };
    let Some(bundle) = job["metadata"].get(BUNDLE) else {
        return String::new();
    };
    let heading = "\n== BUNDLE BUILD MEMBERS ==\n";
    let invalid = |why: &str| format!("{heading}Member list unread: {why}.\n");
    let Some(parent) = job["id"].as_str().and_then(|id| Uuid::parse_str(id).ok()) else {
        return invalid("parent ID must be a full UUID");
    };
    let parent = parent.to_string();
    if ["approved_by", "at"].iter().any(|field| {
        bundle[*field]
            .as_str()
            .is_none_or(|value| value.trim().is_empty())
    }) {
        return invalid("bundle approval record is incomplete");
    }
    let Some(rows) = bundle["members"].as_array() else {
        return invalid("bundle members are not a list");
    };
    if let Some(why) = item_bundle::size_refusal(rows.len()) {
        return invalid(&why);
    }
    let Some(ids) = rows
        .iter()
        .map(|id| Some(Uuid::parse_str(id.as_str()?).ok()?.to_string()))
        .collect::<Option<Vec<_>>>()
    else {
        return invalid("member IDs must be full UUIDs");
    };
    if let Err(why) = item_bundle::checked_members(&parent, &ids) {
        return invalid(&why);
    }
    let members = ids.into_iter().map(|id| (id, "bundle member")).collect();
    let mut out = format!(
        "{heading}Read each full member packet and its finish line before building the parent.\n"
    );
    append_bundle_member_lines(&mut out, members, Some(&parent), read_member_packets, fetch).await;
    out
}

async fn append_bundle_member_lines<F, Fut>(
    out: &mut String,
    members: Vec<(String, &str)>,
    parent: Option<&str>,
    read_member_packets: bool,
    fetch: F,
) where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    let mut unread = false;
    for (id, role) in members {
        let path = format!("/api/jobs/{id}");
        if !read_member_packets {
            out.push_str(&format!("{id} — {role} ({path})\n"));
            continue;
        }
        if let Ok(Some(packet)) = fetch(path.clone()).await
            && packet["id"].as_str() == Some(id.as_str())
        {
            if let Some(parent) = parent {
                let metadata = &packet["metadata"];
                if packet["kind"] != "backlog-item"
                    || packet["status"] != "open"
                    || metadata.get(boss_jobs::item_bundle::BUNDLE).is_some()
                    || boss_jobs::item_bundle::bundled_into(metadata) != Some(parent)
                    || boss_jobs::block::waits_on(metadata) != Some(parent)
                    || boss_jobs::block::waits_on_step(metadata).is_some()
                {
                    unread = true;
                    out.push_str(&format!("{id} — bundle link unverified ({path})\n"));
                    continue;
                }
            }
            let title = crate::envelope::job_title(&packet).unwrap_or("(title absent)");
            let finish = match &packet["metadata"]["finish_line"] {
                Value::String(text) => text,
                Value::Null => "(finish line absent)",
                _ => "(finish line is not inline text; read the full packet)",
            };
            out.push_str(&format!(
                "{id} — {role} ({path})\n  title: {:?}\n  finish line: {:?}\n",
                crate::job::fit(title, 180),
                crate::job::fit(finish, 700),
            ));
        } else {
            unread = true;
            out.push_str(&format!("{id} — packet unread ({role}, {path})\n"));
        }
    }
    if !read_member_packets {
        let profile = if parent.is_some() {
            "builder"
        } else {
            "reviewer"
        };
        out.push_str(&format!(
            "Read member packets under your own {profile} access.\n"
        ));
    } else if unread {
        out.push_str("Member evidence is incomplete.\n");
    }
}

struct ReviewIdentityReader<'a, F>(&'a F);

#[async_trait::async_trait]
impl<F, Fut> boss_jobs::car_release::ExecutorRecordReader for ReviewIdentityReader<'_, F>
where
    F: Fn(String) -> Fut + Sync,
    Fut: std::future::Future<Output = Result<Option<Value>>> + Send,
{
    async fn release_actor_rows(&self) -> Result<Vec<Value>> {
        boss_jobs::car_release::agents_snapshot((self.0)("/api/agents".into()).await?)
    }

    async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
        (self.0)(format!("/api/jobs/{id}")).await
    }

    async fn protocol_version(&self, _: &str, _: i64) -> Result<Option<Value>> {
        bail!("the identity diagnostic does not read executor eligibility")
    }

    async fn executor_original(
        &self,
        _: uuid::Uuid,
        _: uuid::Uuid,
        _: &str,
    ) -> Result<Option<boss_jobs::first_record::FirstRecord>> {
        bail!("the identity diagnostic does not read native bindings")
    }
}

/// The brief precedes run admission, so it names NO reviewer run or native
/// invocation. Unknown reads remain visible; none can change dispatch's
/// claim or the review/release doors' later judgement (d0c1d10f).
async fn review_identity_section<F, Fut>(job: Option<&Value>, profile: &str, fetch: F) -> String
where
    F: Fn(String) -> Fut + Sync,
    Fut: std::future::Future<Output = Result<Option<Value>>> + Send,
{
    let Some(car) = job.filter(|j| j["kind"] == "ship-a-change" && profile == "reviewer") else {
        return String::new();
    };
    let builder =
        boss_jobs::car_release::read_builder_actor(&ReviewIdentityReader(&fetch), car).await;
    let why = builder.as_ref().err().map(|error| format!("{error:#}"));
    let evidence = boss_jobs::car_release::review_identity_diagnostic(
        car,
        None,
        builder
            .as_ref()
            .map_err(|_| why.as_deref().unwrap_or("identity read unavailable")),
    );
    format!(
        "\n== REVIEW IDENTITY EVIDENCE — explanatory, no eligibility granted ==\n\n{evidence}\n"
    )
}

/// THE REPAIR A HAND-RUN BRIEF NAMES (backlog f2b4385a). `boss brief`
/// passed no repair to [`render_with`], so only `boss dispatch` ever read
/// a held car's review and a builder briefed by hand onto a car sent back
/// with changes built the repair blind. It reads through the dispatch's
/// own [`crate::dispatch::read_item_cars`], so the two verbs cannot judge
/// the same car two ways. A brief refuses nothing. `Ok(Some)` is the
/// repair owed. `Ok(None)` is no open car, or one read in full with
/// nothing to say of it: no changes stand against it, or it is a partial
/// car whose repair is in. It is quiet, since the dispatch is where a car
/// is refused. `Err` is the line the caller SAYS, for one of three
/// reasons:
/// - A read failed: the cars list, the car, its reviewer, or the item's
///   open partial cars (reviews 097cb662 B1, 2170bf0a B1). Nothing was
///   judged, so the brief names no repair it could not rule out.
/// - The repair is already in (item 3221560c). The line names the review
///   run already open on the car, or the review it owes when none is
///   (item 7ce824e2).
/// - A repair is owed, and a newer review with no verdict is still open.
pub(crate) async fn repair_for<F, Fut, G>(
    job: &Value,
    fetch: F,
    forge: G,
) -> std::result::Result<Option<crate::dispatch::Repair>, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
    G: Fn(&str) -> Result<String>,
{
    use crate::dispatch::RepairRead;
    let Some(id) = job.get("id").and_then(Value::as_str) else {
        return Ok(None);
    };
    match crate::dispatch::read_item_cars(id, fetch, forge).await {
        Ok(read) => match (read.in_flight, read.unread_partials) {
            (Some((_, RepairRead::Owed(r))), _) => Ok(Some(r)),
            (Some((car, RepairRead::Unread(why))), _) => {
                Err(crate::dispatch::unread_repair_line(&car, &why))
            }
            (Some((_, RepairRead::RepairIn(why))), _) => {
                Err(format!("{why}\nThis brief carries no REPAIR section."))
            }
            (Some((_, RepairRead::ReviewPending { repair, review })), _) => Err(format!(
                "{} This brief carries no REPAIR section.",
                crate::dispatch::pending_repair_line(&repair.car, &review),
            )),
            // The open partial cars could not be read in full (review
            // 2170bf0a B1): said, as the dispatch refuses it unforced.
            (_, Some(why)) => Err(crate::dispatch::unread_partials_line(id, &why)),
            (Some((_, RepairRead::NotOwed(_))) | None, None) => Ok(None),
        },
        Err(e) => Err(format!(
            "could not read the cars that name {} ({e:#}) — no repair is judged for this \
             brief, so it carries no REPAIR section",
            &id[..id.len().min(8)]
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bundle_builder_brief_names_members_and_marks_unbound_packets_unread() {
        use boss_jobs::item_bundle::{BUNDLE, BUNDLED_INTO, record};
        let parent = uuid::Uuid::from_u128(1);
        let member = uuid::Uuid::from_u128(2);
        let unbound = uuid::Uuid::from_u128(3);
        let job = json!({
            "id": parent, "kind": "backlog-item",
            "metadata": { BUNDLE: record(
                &[member.to_string(), unbound.to_string()], "one change", "agent-coordinator", "2026-12-02T23:00:00Z"
            ) }
        });
        let rendered = packet_evidence_sections(Some(&job), "builder", true, |path| async move {
            if path == format!("/api/jobs/{member}") {
                return Ok(Some(json!({
                    "id": member, "kind": "backlog-item", "status": "open", "title": "Build this member",
                    "metadata": {
                        BUNDLED_INTO: parent, "waiting_on": parent, "finish_line": "Member check passes"
                    }
                })));
            }
            assert_eq!(path, format!("/api/jobs/{unbound}"));
            Ok(Some(json!({
                "id": unbound, "kind": "backlog-item", "status": "open", "title": "Unbound evidence",
                "metadata": {"finish_line": "Unbound finish line"}
            })))
        })
        .await;
        assert!(rendered.contains("== BUNDLE BUILD MEMBERS =="));
        assert!(rendered.contains(&format!("{member} — bundle member (/api/jobs/{member})")));
        assert!(rendered.contains("Build this member"));
        assert!(rendered.contains("Member check passes"));
        assert!(rendered.contains(&format!("{unbound} — bundle link unverified")));
        assert!(!rendered.contains("Unbound evidence"));
    }

    #[tokio::test]
    async fn bundle_builder_brief_delegated_actor_gets_only_valid_member_links() {
        use boss_jobs::item_bundle::{BUNDLE, record};
        let parent = uuid::Uuid::from_u128(1);
        let member = uuid::Uuid::from_u128(2);
        let mut job = json!({
            "id": parent, "kind": "backlog-item",
            "metadata": { BUNDLE: record(
                &[member.to_string()], "one change", "agent-coordinator", "2026-12-02T23:00:00Z"
            ) }
        });
        let no_reads = |_| async {
            panic!("a delegated builder must read members under its own access");
            #[allow(unreachable_code)]
            Ok(None)
        };
        let rendered = packet_evidence_sections(Some(&job), "builder", false, no_reads).await;
        assert!(rendered.contains(&format!("{member} — bundle member (/api/jobs/{member})")));
        assert!(rendered.contains("Read member packets under your own builder access"));
        job["metadata"][BUNDLE]["members"] = json!([member, false]);
        let invalid = packet_evidence_sections(Some(&job), "builder", false, no_reads).await;
        assert!(invalid.contains("Member list unread"));
        assert!(!invalid.contains("/api/jobs/"));
    }

    #[tokio::test]
    async fn bundle_review_brief_names_all_members_and_exposes_an_unread_member() {
        let primary = uuid::Uuid::from_u128(1);
        let extra = uuid::Uuid::from_u128(2);
        let unread = uuid::Uuid::from_u128(3);
        let car = json!({"kind":"ship-a-change", "metadata": {
            "built_by":"agent-builder",
            "backlog_item": primary,
            "also_answers": [extra, unread]
        }});
        let rendered = render_reading(
            &repo(),
            Some(&car),
            None,
            "reviewer",
            None,
            |path| async move {
                match path.rsplit('/').next().unwrap() {
                    id if id == primary.to_string() => Ok(Some(json!({
                        "id": primary, "kind": "backlog-item", "title": "First delivery",
                        "metadata": {"finish_line": "First check passes"}
                    }))),
                    id if id == extra.to_string() => Ok(Some(json!({
                        "id": extra, "kind": "backlog-item", "title": "Second delivery",
                        "metadata": {"finish_line": "Second check passes"}
                    }))),
                    id if id == unread.to_string() => Ok(None),
                    _ => Ok(Some(json!({"data": [], "total": 0}))),
                }
            },
            |_| anyhow::bail!("no repair car"),
        )
        .await
        .unwrap();
        let (_, member_section) = rendered
            .split_once("== BUNDLE REVIEW MEMBERS ==")
            .expect("the reviewer brief must bring the member packets into view");
        assert!(member_section.contains("First delivery"));
        assert!(member_section.contains("First check passes"));
        assert!(member_section.contains("Second delivery"));
        assert!(member_section.contains("Second check passes"));
        assert!(member_section.contains(&format!("{unread} — packet unread")));
    }

    #[tokio::test]
    async fn bundle_review_brief_refuses_invalid_members_before_reading_them() {
        let primary = uuid::Uuid::from_u128(1);
        let mut car = json!({"kind":"ship-a-change", "metadata": {
            "backlog_item": primary,
            "also_answers": ["../../jobs"]
        }});
        let no_reads = |_| async {
            panic!("an invalid bundle must not make a request");
            #[allow(unreachable_code)]
            Ok(None)
        };
        let invalid = bundle_review_members_section(Some(&car), "reviewer", true, no_reads).await;
        assert!(invalid.contains("member IDs must be full UUIDs"));
        car["metadata"]["also_answers"] = json!([primary]);
        let duplicate = bundle_review_members_section(Some(&car), "reviewer", true, no_reads).await;
        assert!(duplicate.contains("member IDs repeat"));
        car["metadata"]["also_answers"] =
            json!((2..=7).map(uuid::Uuid::from_u128).collect::<Vec<_>>());
        let oversized = bundle_review_members_section(Some(&car), "reviewer", true, no_reads).await;
        assert!(oversized.contains("exceeds the 6-item bound"));
        let builder = bundle_review_members_section(Some(&car), "builder", true, no_reads).await;
        assert!(builder.is_empty());
        car["metadata"]["also_answers"] = json!([]);
        let solo = bundle_review_members_section(Some(&car), "reviewer", true, no_reads).await;
        assert!(solo.is_empty());
    }

    #[tokio::test]
    async fn bundle_review_brief_delegated_actor_receives_links_without_packet_reads() {
        let primary = uuid::Uuid::from_u128(1);
        let extra = uuid::Uuid::from_u128(2);
        let car = json!({"kind":"ship-a-change", "metadata": {
            "built_by": "agent-builder",
            "partial_item": primary,
            "also_answers": [extra]
        }});
        let rendered = packet_evidence_sections(Some(&car), "reviewer", false, |path| async move {
            assert_eq!(path, "/api/agents", "members must be read by the reviewer");
            Ok(Some(json!({"data": [], "total": 0})))
        })
        .await;
        assert!(rendered.contains(&format!("{primary} — partial scope (/api/jobs/{primary})")));
        assert!(rendered.contains(&format!("{extra} — additional answer (/api/jobs/{extra})")));
        assert!(rendered.contains("Read member packets under your own reviewer access"));
    }

    #[tokio::test]
    async fn bundle_review_brief_binds_reads_and_bounds_quoted_evidence() {
        let primary = uuid::Uuid::from_u128(1);
        let extra = uuid::Uuid::from_u128(2);
        let car = json!({"kind":"ship-a-change", "metadata": {
            "partial_item": primary,
            "also_answers": [extra]
        }});
        let rendered =
            bundle_review_members_section(Some(&car), "reviewer", true, |path| async move {
                if path.ends_with(&primary.to_string()) {
                    return Ok(Some(json!({
                        "id": primary, "kind": "backlog-item", "title": "Partial parent",
                        "metadata": {"finish_line": format!("first\n{}", "漢".repeat(2000))}
                    })));
                }
                Ok(Some(
                    json!({"id": primary, "kind": "backlog-item", "title": "Wrong packet"}),
                ))
            })
            .await;
        assert!(rendered.contains(&format!("{primary} — partial scope")));
        assert!(rendered.contains("\"first\\n漢"));
        assert!(rendered.contains("...\""));
        assert!(rendered.len() < 3000);
        assert!(rendered.contains(&format!("{extra} — packet unread")));
        assert!(!rendered.contains("Wrong packet"));
    }

    #[tokio::test]
    async fn a_review_brief_names_recorded_identity_without_claiming_authentication() {
        let car = json!({"kind":"ship-a-change", "metadata":{"built_by":"builder@example"}});
        let section = render_reading(&repo(), Some(&car), None, "reviewer", None, |path| async move {
            assert_eq!(path, "/api/agents");
            Ok(Some(json!({"data":[{"id":"agent-builder","aliases":["builder@example"]}],"total":1})))
        }, |_| anyhow::bail!("this identity fixture has no repair car")).await.unwrap();
        assert!(section.contains("REVIEW IDENTITY EVIDENCE"));
        assert!(section.contains("agent-builder"));
        assert!(section.contains("builder@example"));
        assert!(section.contains("\"authenticated_principal\":\"unknown\""));
        assert!(section.contains("not-judged: no reviewer run supplied"));
        let unread = review_identity_section(Some(&car), "reviewer", |_| async {
            Err(anyhow::anyhow!("registry unavailable"))
        })
        .await;
        assert!(unread.contains("\"actor_check\":\"unknown\""));
        let absent = review_identity_section(None, "builder", |_| async {
            panic!("a non-review brief reads no review identities");
            #[allow(unreachable_code)]
            Ok(None)
        })
        .await;
        assert!(absent.is_empty());
    }

    /// `render_with` without prior work — the tests' shorthand. It was a
    /// top-level `pub(crate)` read only by these tests, dead in the bin's
    /// normal cfg, which `--all-targets` found and `--tests` never
    /// compiled that way (backlog 7e535a67).
    fn render(
        repo: &Path,
        job: Option<&Value>,
        profile: &str,
        active: Option<&Value>,
        trailer: Option<&str>,
    ) -> Result<String> {
        render_with(repo, job, None, profile, active, trailer, None, None)
    }
    use serde_json::json;

    /// The repo this test's own crate lives in — three levels up from
    /// `crates/orchestrators/boss-cli`.
    fn repo() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .expect("the workspace root is above this crate")
    }

    /// Roster execution formerly needed an empty-token child control
    /// (2e1f609e). The data reader removes that execution entirely. The
    /// remaining NoTokenInReach executable callers retain their own
    /// door_env controls; this reader must agree with the gate's data.
    #[test]
    fn roster_data_equals_the_actual_gate_listing() {
        let out = std::process::Command::new("bash")
            .arg("infra/gate.sh")
            .arg("--roster")
            .current_dir(repo())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let expected: Vec<_> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert!(!expected.is_empty());
        assert_eq!(preflight_roster_data(&repo()).unwrap(), expected);
    }

    #[test]
    fn a_roster_read_never_executes_the_tree_or_allocates_a_worker() {
        let tree = boss_testing::scratch::scratch_dir("brief-roster-data-only");
        boss_testing::scratch::create_dir(&tree.join("infra/lint"));
        for name in ["workspace-declares-what-it-runs", "a", "b"] {
            boss_testing::scratch::write_file(
                &tree.join(format!("infra/lint/{name}.sh")),
                "#!/bin/bash\n# a data-only header\nexit 97\n",
            );
        }
        boss_testing::scratch::write_file(
            &tree.join("infra/gate.sh"),
            "#!/bin/bash\nPREFLIGHT_FIRST=\"infra/lint/workspace-declares-what-it-runs.sh\"\ntouch roster-child-executed\nprintf 'first\\na\\nb\\n'\n",
        );
        assert_eq!(preflight_lint_count(&tree).unwrap(), 3);
        assert!(
            !tree.join("roster-child-executed").exists(),
            "a roster is data: running its shell also reaches exec-auto and worker admission"
        );
    }

    #[cfg(unix)]
    #[test]
    fn roster_data_refuses_links_outside_its_tree() {
        let tree = boss_testing::scratch::scratch_dir("brief-roster-links");
        let outside = boss_testing::scratch::scratch_dir("brief-roster-outside");
        boss_testing::scratch::create_dir(&tree.join("infra/lint"));
        boss_testing::scratch::write_file(
            &tree.join("infra/gate.sh"),
            "PREFLIGHT_FIRST=\"infra/lint/workspace-declares-what-it-runs.sh\"\n",
        );
        boss_testing::scratch::write_file(
            &tree.join("infra/lint/workspace-declares-what-it-runs.sh"),
            "# first\n",
        );
        boss_testing::scratch::write_file(&outside.join("harmless-header"), "# ordinary\nexit 0\n");
        std::os::unix::fs::symlink(
            outside.join("harmless-header"),
            tree.join("infra/lint/a.sh"),
        )
        .unwrap();
        assert!(
            preflight_roster_data(&tree).is_err(),
            "DATA is not permission to follow candidate links outside the tree"
        );
        std::fs::remove_file(tree.join("infra/lint/a.sh")).unwrap();
        boss_testing::scratch::write_file(&tree.join("infra/lint/a.sh"), "# ordinary\nexit 0\n");
        assert_eq!(preflight_lint_count(&tree).unwrap(), 2);
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            tree.join("infra/lint/pipe.sh"),
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .unwrap();
        assert!(
            preflight_roster_data(&tree).is_err(),
            "a FIFO must refuse without waiting for a writer"
        );
        std::fs::remove_file(tree.join("infra/lint/pipe.sh")).unwrap();
        // mode-bits-ok: non-executable roster DATA; this fixture is never run as a program
        std::fs::write(
            tree.join("infra/lint/large.sh"),
            vec![b'#'; 4 * 1024 * 1024 + 1],
        )
        .unwrap();
        assert!(
            preflight_roster_data(&tree).is_err(),
            "oversized data is UNKNOWN, never an empty roster"
        );
        std::fs::remove_file(tree.join("infra/lint/large.sh")).unwrap();
        assert_eq!(preflight_lint_count(&tree).unwrap(), 2);
        std::fs::rename(tree.join("infra/lint"), outside.join("lint")).unwrap();
        std::os::unix::fs::symlink(outside.join("lint"), tree.join("infra/lint")).unwrap();
        assert!(
            preflight_roster_data(&tree).is_err(),
            "parent directories must not redirect the read either"
        );
    }

    #[test]
    fn roster_data_tracks_directory_changes_and_header_boundaries() {
        let tree = boss_testing::scratch::scratch_dir("brief-roster-equality");
        for path in [
            "infra/gate.sh",
            "infra/lint/lib/git-answer.sh",
            "infra/lint/lib/no-estate.sh",
            "infra/lint/lib/public-mirror.sh",
            "infra/lint/lib/trunk-ref.sh",
            "infra/dev/wt-target-dir.sh",
        ] {
            let target = tree.join(path);
            boss_testing::scratch::create_dir(target.parent().unwrap());
            std::fs::copy(repo().join(path), target).unwrap();
        }
        for (name, header) in [
            ("workspace-declares-what-it-runs", "# first\n"),
            ("z", "#!/bin/bash\n# preflight: serial — shared fixture\n"),
            ("a", "# consist: skip — needs fixture server\n"),
            (
                "b",
                "\n# ordinary header\nexit 0\n# consist: skip — body text is not a declaration\n",
            ),
            ("double.sh", "# only one suffix is removed\n"),
            (".hidden", "# shell *.sh does not name dotfiles\n"),
        ] {
            boss_testing::scratch::write_file(&tree.join(format!("infra/lint/{name}.sh")), header);
        }
        let ask = || {
            std::process::Command::new("bash")
                .arg("infra/gate.sh")
                .arg("--roster")
                .current_dir(&tree)
                .output()
                .unwrap()
        };
        let out = ask();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let expected: Vec<_> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(preflight_roster_data(&tree).unwrap(), expected);
        assert_eq!(expected.len(), 4);
        boss_testing::scratch::write_file(&tree.join("infra/lint/z.sh"), "# preflight: serial\n");
        assert!(!ask().status.success());
        assert!(preflight_roster_data(&tree).is_err());
        boss_testing::scratch::write_file(
            &tree.join("infra/lint/z.sh"),
            "# preflight: serial — shared fixture\n",
        );
        boss_testing::scratch::write_file(&tree.join("infra/lint/a.sh"), "# consist: skip — \n");
        assert!(!ask().status.success());
        assert!(preflight_roster_data(&tree).is_err());
        std::fs::remove_file(tree.join("infra/lint/workspace-declares-what-it-runs.sh")).unwrap();
        assert!(!ask().status.success());
        assert!(preflight_roster_data(&tree).is_err());
    }

    #[test]
    fn the_gate_uid_comes_from_the_runner_manifest_not_from_a_literal() {
        let live = std::fs::read_to_string(repo().join("infra/gate-runner/gate-runner.yaml"))
            .expect("the gate-runner manifest");
        let (uid, gid) = gate_ids(&live).expect("the gate container names its uid and gid");
        assert_eq!(
            (uid, gid),
            (65534, 1500),
            "the manifest moved the gate's uid/gid; that is fine — this assertion \
             exists so the MOVE is visible, and the brief will already be printing \
             the new numbers because it reads them here"
        );
        // The anti-hardcode half: a different manifest must produce
        // different numbers. A derivation that ignores its input is a
        // literal wearing a function's clothes.
        let moved = live
            .replace("runAsUser: 65534", "runAsUser: 4242")
            .replace("runAsGroup: 1500", "runAsGroup: 4343");
        assert_eq!(gate_ids(&moved), Some((4242, 4343)));
    }

    #[test]
    fn the_postgres_sidecars_uid_is_not_mistaken_for_the_gates() {
        // The sidecar is declared FIRST in the real manifest, so a scan
        // that took the first runAsUser would answer 999 — a confident
        // wrong number, which is the failure class this car is about.
        let manifest = "\
      containers:
        - name: postgres
          securityContext:
            runAsUser: 999
            runAsGroup: 999
        - name: gate
          securityContext:
            runAsUser: 65534
            runAsGroup: 1500
";
        assert_eq!(gate_ids(manifest), Some((65534, 1500)));
    }

    #[test]
    fn a_manifest_with_no_gate_container_yields_nothing_rather_than_a_guess() {
        let manifest = "        - name: postgres\n            runAsUser: 999\n";
        assert_eq!(gate_ids(manifest), None);
    }

    #[test]
    fn the_cargo_bound_is_read_from_the_one_file_that_holds_it() {
        let live = std::fs::read_to_string(repo().join("infra/dev/pod-build.env"))
            .expect("the pod build env file");
        assert_eq!(cargo_jobs(&live).as_deref(), Some("6"));
        assert_eq!(cargo_jobs("CARGO_BUILD_JOBS=11\n").as_deref(), Some("11"));
        assert_eq!(cargo_jobs("# nothing set here\n"), None);
    }

    /// THE CGROUP A BUILDER ACTS ON IS READ OUT OF THE MANIFEST THAT
    /// DECLARES IT (backlog 28fc3a39, 2026-09-22).
    ///
    /// The cargo bound's own reason — what a bare `cargo` would drive
    /// to its ceiling — was a typed figure in both places it appeared:
    /// this invariant said "a 16 GiB cgroup" and the builder rules said
    /// "16 GiB / 8-CPU", while `infra/cluster/manifests/boss-dev.yaml`
    /// had declared `{cpu: "16", memory: 32Gi}` since the pod was
    /// resized for two builders and an operator (5ee0ff2a). Half the
    /// memory in both copies, half the CPU in one. A rule whose stated
    /// reason is false teaches the reader to discount the rule, so the
    /// figure is read from the declaration rather than corrected into
    /// a third drift.
    #[test]
    fn the_cargo_bound_cites_the_cgroup_the_dev_pod_declares() {
        let live = std::fs::read_to_string(repo().join(DEV_MANIFEST)).expect("the dev manifest");
        let limits = pod_cgroup_limits(&live).expect("the dev container declares its limits");
        assert_eq!(
            limits, "limits: {cpu: \"16\", memory: 32Gi}",
            "the dev pod was resized; that is fine — this assertion exists so the \
             MOVE is visible, and the brief will already be printing the new figure \
             because it reads it here"
        );
        // The anti-hardcode half: a different manifest must produce a
        // different figure, or the derivation is a literal wearing a
        // function's clothes.
        let moved = live.replace(&limits, "limits: {cpu: \"64\", memory: 128Gi}");
        assert_eq!(
            pod_cgroup_limits(&moved).as_deref(),
            Some("limits: {cpu: \"64\", memory: 128Gi}")
        );

        let invs = invariants(&repo()).expect("the invariants derive from this tree");
        let inv = invs
            .iter()
            .find(|i| i.name == "cargo jobs")
            .expect("the cargo bound is an invariant of this tree");
        assert!(
            inv.lines.join("\n").contains(&limits),
            "the cargo bound states a cgroup the manifest does not declare: {:?}",
            inv.lines
        );
        let Grounding::Derived(readings) = &inv.grounding else {
            panic!("the cargo bound is derived, not written");
        };
        assert!(
            readings
                .iter()
                .any(|r| r.from == DEV_MANIFEST && r.value == limits),
            "the cgroup figure rides under the bound's own authority instead of \
             naming the manifest it was read from"
        );
    }

    #[test]
    fn a_sidecars_limits_are_not_mistaken_for_the_dev_containers() {
        // Declared AFTER the sidecar here, because in the real manifest
        // it comes first — a scan that took the first `limits:` would
        // pass against the tree and answer with postgres's 4Gi the day
        // someone reorders it.
        let manifest = "\
      containers:
        - name: postgres
          resources:
            limits: {cpu: \"2\", memory: 4Gi}
        - name: dev
          resources:
            requests: {cpu: \"4\", memory: 8Gi}
            limits: {cpu: \"16\", memory: 32Gi}
        - name: reclaim
          resources:
            limits: {cpu: 500m, memory: 256Mi}
";
        assert_eq!(
            pod_cgroup_limits(manifest).as_deref(),
            Some("limits: {cpu: \"16\", memory: 32Gi}")
        );
        // No dev container is nothing, never the next container's
        // numbers: a confident wrong figure is the failure class here.
        assert_eq!(
            pod_cgroup_limits("        - name: postgres\n            limits: {cpu: \"2\"}\n"),
            None
        );
        // A dev container that declares no limits is unbounded, and
        // saying so is not this function's business either.
        assert_eq!(
            pod_cgroup_limits(
                "        - name: dev\n          image: x\n        - name: pg\n            limits: {cpu: \"2\"}\n"
            ),
            None
        );
    }

    #[test]
    fn the_database_prohibition_names_what_test_db_actually_binds() {
        let live = std::fs::read_to_string(repo().join("crates/core/boss-testing/src/test_db.rs"))
            .expect("test_db.rs");
        let url = test_db_admin_url(&live).expect("TestDb declares a default admin URL");
        assert!(
            url.contains("127.0.0.1"),
            "TestDb's default admin URL is {url:?}; the brief prints whatever this is, \
             and the prohibition is about the host a port-forward hijacks"
        );
        let invs = invariants(&repo()).expect("the invariants derive");
        let db = invs
            .iter()
            .find(|i| i.name == "the database")
            .expect("a database invariant");
        assert!(
            db.lines.iter().any(|l| l.contains(&url)),
            "the rendered invariant must carry the URL read from test_db.rs, not a \
             retyped one: {:?}",
            db.lines
        );
    }

    #[test]
    fn the_phase_list_is_the_gates_own_check_calls_and_excludes_its_self_test() {
        let live = std::fs::read_to_string(repo().join("infra/gate.sh")).expect("infra/gate.sh");
        let phases = gate_phases(&live);
        for want in ["fmt", "clippy", "test", "fixture", "svelte-check"] {
            assert!(
                phases.iter().any(|p| p == want),
                "the gate runs {want:?} but the derived phase list is {phases:?}"
            );
        }
        assert!(
            !phases.iter().any(|p| p.contains("self-test")),
            "the gate's stdin self-test installs a fixture through the real `check` and \
             removes it from the receipt; it is not a phase a car pays for: {phases:?}"
        );
        // Dedupe: `clippy` has three call sites (lint scope, full,
        // scoped) and must be named once.
        assert_eq!(phases.iter().filter(|p| *p == "clippy").count(), 1);
    }

    #[test]
    fn every_invariant_names_an_authority_that_exists() {
        let invs = invariants(&repo()).expect("the invariants derive from this tree");
        assert!(invs.len() >= 8, "expected the full set, got {}", invs.len());
        for inv in &invs {
            assert!(
                repo().join(&inv.authority).is_file(),
                "{:?} names {} and that file does not exist",
                inv.name,
                inv.authority
            );
            assert!(!inv.lines.is_empty(), "{:?} says nothing", inv.name);
        }
    }

    /// THE AUTHORITY FIELD IS CHECKED TO DECIDE THE LINES (backlog
    /// c94ddc6f, 2026-09-19). Until this, the only check on `authority`
    /// was that the named path EXISTS — nothing asked whether the file
    /// had anything to do with the text beside it. The measured cost:
    /// the base-check invariant carried a hand-typed `git diff` command
    /// under a label naming `freshness.rs`, a file that runs no such
    /// command, and the derived-looking label misled TWO readers in ONE
    /// day into reporting the defect's location as that file — the
    /// builder of 8d054cb2, and the operator afterwards in this
    /// packet's own triage evidence, marked `verified`.
    ///
    /// So an invariant now declares which of the two it is, and this
    /// test proves the claim: every string a `Derived` invariant says
    /// it read is still present BOTH in the authority file and in the
    /// lines a reader sees. Prose wearing derived clothes is the hole
    /// cc9ddc5d closed one level up (ten briefs retyped from memory,
    /// the uid wrong in all ten); an unchecked label re-opens it.
    #[test]
    fn every_derived_invariant_can_show_its_reading_in_the_file_it_names() {
        // In every isolation state, not only this host's (5008a6c9): the
        // worker invariant prints a different page for each.
        use crate::door_env::DevChild;
        for route in [
            DevChild::Local,
            DevChild::Forward(PathBuf::from("/work/tools/dev-control/dev-build")),
            DevChild::Refuse("a refused selector".into()),
        ] {
            let invs = invariants_with(&repo(), |_| route.clone()).expect("derive");
            derived_readings_are_printed_and_sourced(&invs);
        }
    }

    fn derived_readings_are_printed_and_sourced(invs: &[Invariant]) {
        let mut derived = 0;
        for inv in invs {
            let Grounding::Derived(readings) = &inv.grounding else {
                continue;
            };
            derived += 1;
            assert!(
                !readings.is_empty(),
                "{:?} claims a reading of nothing",
                inv.name
            );
            let lines = inv.lines.join("\n");
            for r in readings {
                assert!(
                    !r.value.trim().is_empty(),
                    "{:?} claims an empty reading",
                    inv.name
                );
                // ITS OWN source, not the invariant's authority
                // (d334116c): one authority standing for every value
                // is how the gid came to ride under a file that does
                // not contain it.
                let source = std::fs::read_to_string(repo().join(&r.from))
                    .unwrap_or_else(|_| panic!("{} reads", r.from));
                assert!(
                    source.contains(r.value.as_str()),
                    "{:?} says it read `{}` out of {}, and that file does not contain it",
                    inv.name,
                    r.value,
                    r.from
                );
                assert!(
                    lines.contains(r.value.as_str()),
                    "{:?} read `{}` and then does not print it",
                    inv.name,
                    r.value
                );
            }
        }
        assert!(
            derived >= 5,
            "most invariants are read, not written: {derived}"
        );
    }

    /// The branch may edit its own UID door or predate its guard. The
    /// command printed by the brief must still select main's door.
    #[test]
    fn a_candidate_uid_door_is_never_the_guard_the_brief_names() {
        let source = repo();
        let root = boss_testing::scratch_dir("brief-uid-door-main");
        let candidate = root.join("candidate");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&source)
                .args(args)
                .output()
                .expect("fixture git runs");
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&[
            "worktree",
            "add",
            "--detach",
            candidate.to_str().unwrap(),
            "HEAD",
        ]);
        boss_testing::write_file(
            &candidate.join("infra/dev/as-gate-uid.sh"),
            "#!/bin/bash\n# A candidate copy without an isolation guard.\nexit 0\n",
        );
        let invs = invariants_with(&candidate, |_| crate::door_env::DevChild::Local)
            .expect("the linked candidate has the invariant sources");
        let main = crate::shared_checkout::read(&candidate)
            .expect("git reads the linked candidate")
            .main_toplevel();
        assert_ne!(main, candidate);
        let method = block_of(&invs, "verify as the gate");
        git(&["worktree", "remove", "--force", candidate.to_str().unwrap()]);
        let door = main.join("infra/dev/as-gate-uid.sh");
        assert!(door.is_absolute());
        assert!(
            method.starts_with(&format!("{} <your command>", door.display())),
            "the candidate's edited door must not judge its own execution: {method}"
        );
    }

    /// EVERY SUBSTITUTED VALUE NAMES THE FILE IT CAME FROM, and a value
    /// that came from somewhere other than the invariant's authority
    /// says so where a builder reads it (backlog d334116c, 2026-09-20).
    ///
    /// Measured before the fix: `verify as the gate` printed `uid 65534
    /// / gid 1500` under `infra/dev/as-gate-uid.sh`, a file containing
    /// `65534` four times (all of them prose) and `1500` zero times.
    /// Both numbers are in fact the gate-runner manifest's — the script
    /// awks them out of it at runtime — so the invariant's one
    /// authority was right about the METHOD and wrong about where
    /// either number was read. The pin covered the uid alone, so the
    /// gid rode unchecked under a derived label.
    ///
    /// This is cc9ddc5d one layer in: the whole point of `boss brief`
    /// is that nobody retypes these numbers, and a reader who trusts
    /// the label instead of their memory has to be able to trust all of
    /// it.
    #[test]
    fn the_two_gate_ids_are_attributed_to_the_manifest_that_decides_them() {
        let invs = invariants(&repo()).expect("the invariants derive");
        let manifest = "infra/gate-runner/gate-runner.yaml";
        let (uid, gid) =
            gate_ids(&std::fs::read_to_string(repo().join(manifest)).expect("the manifest"))
                .expect("the gate container's ids");
        let inv = invs
            .iter()
            .find(|i| i.name == "verify as the gate")
            .expect("a verify-as-the-gate invariant");
        let Grounding::Derived(readings) = &inv.grounding else {
            panic!("verify as the gate prints two read values");
        };
        for n in [uid.to_string(), gid.to_string()] {
            let r = readings
                .iter()
                .find(|r| r.value == n)
                .unwrap_or_else(|| panic!("the invariant prints {n} and pins {readings:?}"));
            assert_eq!(
                r.from, manifest,
                "{n} is read from the manifest, not from {}",
                r.from
            );
        }
        // The METHOD is still the authority — it is the file to go read
        // — and the rendered block now names the manifest beside the
        // two numbers it actually holds.
        assert_eq!(inv.authority, "infra/dev/as-gate-uid.sh");
        let rendered = invariant_section(&invs, LANE_CAR);
        let expected = foreign_source_line(&[uid.to_string(), gid.to_string()], manifest);
        assert!(
            rendered.contains(&expected),
            "the rendered invariant does not say where the ids came from: {rendered}"
        );
        // And an invariant whose values all come from its authority
        // stays plain: the extra line has to DISCRIMINATE, or it is
        // decoration.
        let db = invs
            .iter()
            .find(|i| i.name == "the database")
            .expect("a database invariant");
        assert!(
            foreign_sources(db).is_empty(),
            "the database invariant reads only its own authority"
        );
    }

    /// The other half of the same rule: an invariant whose lines are
    /// WRITTEN says so where the authority is printed, so a reader can
    /// tell which claims carry a file behind them. `base check` is the
    /// measured one — `freshness.rs` REFUSES a stale base, which is why
    /// it is the right file to name, but it does not spell the two
    /// commands a builder runs.
    #[test]
    fn an_invariant_whose_lines_are_written_is_not_dressed_as_a_reading() {
        let invs = invariants(&repo()).expect("the invariants derive");
        let rendered = invariant_section(&invs, LANE_CAR);
        let base = invs
            .iter()
            .find(|i| i.name == "base check")
            .expect("a base-check invariant");
        assert_eq!(base.grounding, Grounding::Written);
        assert!(
            rendered.contains(&format!("[{} {WRITTEN_MARK}]", base.authority)),
            "the written invariant is printed as if it were read: {rendered}"
        );
        // And a read one carries no such mark: the label has to
        // DISCRIMINATE, or it is the unchecked label again.
        let uid = invs
            .iter()
            .find(|i| i.name == "gate uid / gid")
            .expect("a uid invariant");
        assert!(matches!(uid.grounding, Grounding::Derived(_)));
        assert!(
            rendered.contains(&format!("[{}]", uid.authority)),
            "a derived invariant must print its authority plainly: {rendered}"
        );
    }

    #[test]
    fn the_method_is_an_executable_and_agrees_with_the_manifest_about_the_uid() {
        let script = repo().join("infra/dev/as-gate-uid.sh");
        assert!(script.is_file(), "the method script must exist");
        let text = std::fs::read_to_string(&script).expect("the method script");
        // CODE only. The script's prose says the word `chown` repeatedly,
        // because explaining why it cannot chown is half the point; what
        // must not exist is a CALL. (The first version of this assertion
        // scanned the whole file and failed on its own documentation —
        // a check that reds on the explanation of the fact it checks.)
        let calls_chown = text
            .lines()
            .map(|l| l.split('#').next().unwrap_or(""))
            .any(|code| code.contains("chown"));
        assert!(
            !calls_chown,
            "the method must not chown: there is no CAP_CHOWN on this pod, which is \
             precisely the fact ten briefs got wrong"
        );
        // THE PIN THAT CANNOT BE COLLAPSED: the script reads the ids in
        // awk and this module reads them in Rust. One file decides them,
        // but two readers parse it, so the readers are made to agree by
        // RUNNING the script rather than by a comment asking them to.
        let out = std::process::Command::new("bash")
            .arg("infra/dev/as-gate-uid.sh")
            .arg("--print-ids")
            .current_dir(repo())
            .output()
            .expect("the method script runs");
        assert!(
            out.status.success(),
            "as-gate-uid.sh --print-ids exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let printed = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let live = std::fs::read_to_string(repo().join("infra/gate-runner/gate-runner.yaml"))
            .expect("the manifest");
        let (uid, gid) = gate_ids(&live).expect("the ids");
        assert_eq!(
            printed,
            format!("{uid} {gid}"),
            "the script and this module read one manifest and must answer the same ids"
        );
    }

    /// THE UID DOOR'S TWO REFUSALS ARE ON THE PAGE (backlog aeac17f0,
    /// 2026-10-21). Measured on origin/main 2dc1b5bc: `verify as the
    /// gate` told a builder to run `as-gate-uid.sh <your command>` and
    /// said nothing of dev isolation, while b5255c16 had already made
    /// wt-cargo, wt-web, run-while-held.sh and `boss --built` refuse 75
    /// to any caller the store is closed to — uid 65534 among them, so
    /// the natural `as-gate-uid.sh wt-cargo test …` refuses even while
    /// isolation is HELD, and the brief sent the builder there.
    #[test]
    fn verify_as_the_gate_says_the_selector_doors_refuse_its_uid() {
        let invs = invariants(&repo()).expect("the invariants derive");
        let inv = invs
            .iter()
            .find(|i| i.name == "verify as the gate")
            .expect("a verify-as-the-gate invariant");
        let lines = inv.lines.join("\n");
        let manifest = std::fs::read_to_string(repo().join("infra/gate-runner/gate-runner.yaml"))
            .expect("the manifest");
        let (uid, _) = gate_ids(&manifest).expect("the ids");
        for door in ["wt-cargo", "wt-web", HELD_DOOR, "boss --built"] {
            assert!(
                lines.contains(door),
                "the uid door does not name {door}, which refuses its uid: {lines}"
            );
        }
        assert!(
            lines.contains(&format!("as uid {uid}")) && lines.contains("exit 75"),
            "the uid door does not say what uid {uid} meets there: {lines}"
        );
        assert!(
            lines.contains("as-gate-uid.sh wt-cargo"),
            "the uid door does not name the spelling that refuses: {lines}"
        );
        // Each door it names is one whose own code refuses so, and the
        // store is attributed to that door rather than typed.
        let Grounding::Derived(readings) = &inv.grounding else {
            panic!("verify as the gate is derived");
        };
        for file in [
            "infra/dev/wt-cargo",
            "infra/dev/wt-web",
            HELD_DOOR,
            "infra/dev/boss",
        ] {
            assert!(
                readings.iter().any(|r| r.from == file),
                "{file} is named as refusing and nothing was read out of it: {readings:?}"
            );
        }
    }

    /// The uid door's OWN refusal is printed only when its own code
    /// carries it (aeac17f0): the brief reads the script rather than
    /// promising what a car not yet landed will make true, so the line
    /// cannot run ahead of the file in either landing order.
    #[test]
    fn the_uid_door_says_it_refuses_under_isolation_only_when_its_code_does() {
        let store = "/work/tools/dev-control";
        let refusing = "dev_control=/work/tools/dev-control\n\
             if [[ -e $dev_control/enabled ]]; then\n    exit 75\n\
             elif [[ ! -x $seen ]]; then\n    \
             printf 'uid %s cannot read the dev isolation store %s'\n    exit 75\nfi\n";
        assert!(refuses_on_the_isolation_store(refusing, store));
        // The door as origin/main carried it: no selector read at all.
        assert!(!refuses_on_the_isolation_store(
            "set -uo pipefail\nas env HOME=x \"$@\"\n",
            store
        ));
        // Prose is not code: a comment naming the store refuses nothing.
        let commented = refusing
            .lines()
            .map(|l| format!("# {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!refuses_on_the_isolation_store(&commented, store));
        // Another store is not this one.
        assert!(!refuses_on_the_isolation_store(refusing, "/elsewhere"));

        // And on this tree the line follows the file.
        let script = std::fs::read_to_string(repo().join("infra/dev/as-gate-uid.sh"))
            .expect("the method script");
        let invs = invariants(&repo()).expect("the invariants derive");
        let inv = invs
            .iter()
            .find(|i| i.name == "verify as the gate")
            .expect("a verify-as-the-gate invariant");
        let says = inv
            .lines
            .iter()
            .any(|l| l.contains("while dev isolation is on"));
        assert_eq!(
            says,
            refuses_on_the_isolation_store(&script, store),
            "the brief's claim about the uid door must follow the door's code: {:?}",
            inv.lines
        );
    }

    /// Readers first (design 67f17da0 D3; repair of review c60157e0,
    /// 2026-12-09): THE PACKET's header line prints the priority served
    /// as a word or as a number the same way, through the one reader.
    /// Read as a string, a number printed `priority -` in every brief.
    #[test]
    fn the_packet_header_prints_a_served_priority_number_as_its_word() {
        for (served, printed) in [
            (json!("urgent"), "priority urgent"),
            (json!(800), "priority urgent"),
            (json!(650), "priority 650"),
            (json!(null), "priority -"),
        ] {
            let job = json!({
                "id": "cc9ddc5d-7e43-4a74-91f9-273b9ca2ba6a",
                "title": "A packet", "kind": "backlog-item", "status": "open",
                "priority": served.clone(), "opened_on": "2026-09-11", "metadata": {}, "steps": [],
            });
            let out = packet_section(&job, None);
            assert!(
                out.contains(&format!("{printed}   opened")),
                "{served}: {out}"
            );
        }
    }

    #[test]
    fn the_packet_half_prints_metadata_in_full_and_does_not_curate_keys() {
        // Longer than any terminal. A fitted value is the defect: it is
        // what sent a brief-writer back to memory for the rest of the
        // sentence and got the packet's class wrong.
        let long = "m".repeat(400);
        let job = json!({
            "id": "cc9ddc5d-7e43-4a74-91f9-273b9ca2ba6a",
            "title": "Ten briefs restated the invariants",
            "kind": "backlog-item",
            "status": "open",
            "priority": "urgent",
            "opened_on": "2026-09-11",
            "metadata": {
                // Not `claim`/`evidence`/`proposed`: a curated key list
                // would silently drop a packet's real content, which is
                // the summarising failure with extra steps.
                "measured_2026_09_11": long.clone(),
                "do_not": "Do not solve this by making CLAUDE.md longer.",
            },
            "steps": [{
                "spec_slug": "triage",
                "kind": "task",
                "status": "ready",
                "title": "Measure the claim, choose a route",
            }],
        });
        let out = packet_section(&job, now_step(&job));
        assert!(
            out.contains(&long),
            "a metadata value must not be truncated"
        );
        assert!(out.contains("measured_2026_09_11"));
        assert!(out.contains("Do not solve this by making CLAUDE.md longer."));
        assert!(out.contains("2 key(s)"));
        assert!(out.contains("triage"), "the step the packet is at: {out}");
        assert!(out.contains("cc9ddc5d-7e43-4a74-91f9-273b9ca2ba6a"));
    }

    /// AN EXHIBIT IS LISTED, NEVER DROPPED AND NEVER DUMPED (design
    /// 26a89f11). A terminal cannot render a design's HTML exhibit, and
    /// printing 256 KB of markup "in full" would bury the brief; the
    /// decided form is one line per exhibit — anchor, title, size, hash —
    /// so a builder knows exactly what the reviewer saw and can fetch it.
    #[test]
    fn a_brief_lists_each_exhibit_by_anchor_title_size_and_hash() {
        let html = "<!doctype html><style>b{color:red}</style><b>palette</b>".repeat(50);
        use sha2::Digest;
        let digest = hex::encode(sha2::Sha256::digest(html.as_bytes()));
        let job = json!({
            "id": "26a89f11-0000-0000-0000-000000000000",
            "title": "A design with a board",
            "kind": "design-doc",
            "status": "open",
            "metadata": {"title": "A design with a board"},
            "steps": [{
                "spec_slug": "review",
                "kind": "review-design",
                "status": "completed",
                "title": "Answer the open questions",
                "metadata": {
                    "exhibits": [
                        {"anchor": "E1", "title": "Warm palette", "html": html},
                        {"anchor": "E2", "title": "Cool palette", "html": "<p>x</p>"},
                        {"anchor": "E3", "title": "Motion prototype", "file_ref": "f-3",
                         "sha256": "ab12", "size_bytes": 912_345},
                    ],
                },
            }],
        });
        let out = packet_section(&job, now_step(&job));
        assert!(
            out.contains(&format!(
                "E1 — Warm palette — {} bytes — sha256 {digest}",
                html.len()
            )),
            "{out}"
        );
        assert!(
            out.contains("E2 — Cool palette — 8 bytes — sha256 "),
            "{out}"
        );
        // Over the inline bound, a file_ref (design 26a89f11's second
        // arm): listed the same way, by the size and hash recorded at
        // attach, with the file id a reader fetches it by.
        assert!(
            out.contains("E3 — Motion prototype — 912345 bytes — sha256 ab12 — file f-3"),
            "{out}"
        );
        assert!(out.contains("exhibits: (3 "), "{out}");
        assert!(
            !out.contains("<b>palette</b>"),
            "the markup itself is not printed: a terminal cannot render it"
        );
    }

    /// THE DECISION LIVES ON THE STEPS, SO THE BRIEF PRINTS THEM
    /// (backlog 3cdad35a, measured by builder run df220512 on 3bc896be,
    /// 2026-09-23). That item's brief showed an open question; its
    /// steps carried the approved design that answered it, and the
    /// triage step's evidence and disposition — exactly what a builder
    /// needs — were on a step too. The shape below is the live
    /// backlog-item's: a completed trigger, a completed triage, a
    /// completed design step, a skipped one, and the active build.
    #[test]
    fn the_packet_half_prints_every_completed_steps_metadata_in_full() {
        let long = "e".repeat(400);
        let job = json!({
            "id": "3bc896be-0000-4000-8000-000000000000",
            "kind": "backlog-item",
            "metadata": { "area": "platform" },
            "steps": [
                { "spec_slug": "entered", "kind": "trigger", "status": "completed",
                  "title": "Item enters the backlog",
                  "metadata": { "trigger_name": "item-enters-the-backlog" } },
                { "spec_slug": "triage", "kind": "task", "status": "completed",
                  "title": "Measure the claim, choose a route",
                  "completed_by": "agent-claude",
                  "completed_at": "2026-09-23T14:53:42.043974Z",
                  "metadata": {
                      "disposition": "design",
                      "evidence": format!("{long}\nsecond line of evidence"),
                  } },
                { "spec_slug": "design", "kind": "task", "status": "completed",
                  "title": "File the design",
                  "metadata": { "design_id": "5877860d-aaaa-4bbb-8ccc-000000000000" } },
                { "spec_slug": "answer", "kind": "answer-question", "status": "skipped",
                  "title": "Answer the question",
                  "metadata": { "skipped_key": "not a record of work done" } },
                { "spec_slug": "build", "kind": "task", "status": "active",
                  "title": "Build the change",
                  "metadata": { "agent_run": "run-of-the-reader" } },
            ],
        });
        let out = packet_section(&job, now_step(&job));
        // Every key of every completed step, untruncated, lines kept.
        assert!(out.contains(&long), "{out}");
        assert!(out.contains("    second line of evidence\n"), "{out}");
        assert!(out.contains("disposition:\n    design\n"), "{out}");
        assert!(
            out.contains("5877860d-aaaa-4bbb-8ccc-000000000000"),
            "{out}"
        );
        assert!(out.contains("item-enters-the-backlog"), "{out}");
        // Each block names its step the way a surface does, and who
        // completed it when the record says.
        assert!(out.contains("Measure the claim, choose a route"), "{out}");
        assert!(out.contains("step `triage`"), "{out}");
        assert!(out.contains("agent-claude"), "{out}");
        assert!(out.contains("2026-09-23T14:53:42.043974Z"), "{out}");
        // Only COMPLETED steps: a skipped step recorded no work, and the
        // step the packet is at has its own section.
        assert!(!out.contains("skipped_key"), "{out}");
        assert!(!out.contains("run-of-the-reader"), "{out}");
        // In the packet's own step order.
        let triage = out.find("step `triage`").expect("triage");
        let design = out.find("step `design`").expect("design");
        assert!(triage < design, "{out}");
    }

    /// A CORRECTION IS PRINTED UNDER THE FIELD IT CORRECTS (design
    /// 4105b020). The job GET hands each step its own `corrections`;
    /// the brief is a reader of step metadata like any other, so the
    /// damaged sentence and its correction arrive together — the
    /// original first, never replaced — and a withdrawn correction says
    /// so.
    #[test]
    fn a_completed_steps_corrections_print_under_the_field_they_correct() {
        let damaged = "Ordering trap confirmed:  is required of every rule";
        let job = json!({
            "id": "f3e091f0-0000-4000-8000-000000000000",
            "metadata": {},
            "steps": [
                { "spec_slug": "triage", "kind": "task", "status": "completed",
                  "title": "Measure the claim, choose a route",
                  "metadata": { "disposition": "build", "evidence": damaged, "zeta": "z" },
                  "corrections": [
                      { "index": 0, "step": "s", "field": "evidence",
                        "reads": "confirmed:  is", "should_read": "confirmed: `why` is",
                        "why": "the shell ate the word", "by": "agent-claude",
                        "at": "2026-09-19T19:10:00Z" },
                      { "index": 2, "step": "s", "field": "evidence",
                        "reads": "every rule", "should_read": "every rule file",
                        "why": "", "by": "agent-claude", "at": "2026-09-20T00:00:00Z" },
                      { "index": 3, "step": "s", "field": "evidence", "withdraws": 2,
                        "why": "the original was right", "by": "emp-david",
                        "at": "2026-09-21T00:00:00Z" },
                  ] },
            ],
        });
        let out = packet_section(&job, now_step(&job));
        let original = out.find(damaged).expect("the original is printed");
        let first = out
            .find("correction [0]")
            .expect("the correction is printed");
        let next_key = out.find("  zeta:").expect("the next key");
        assert!(
            original < first && first < next_key,
            "under its field, before the next key: {out}"
        );
        assert!(out.contains("reads:        confirmed:  is\n"), "{out}");
        assert!(out.contains("should read:  confirmed: `why` is\n"), "{out}");
        assert!(
            out.contains("why:          the shell ate the word\n"),
            "{out}"
        );
        assert!(
            out.contains("by agent-claude at 2026-09-19T19:10:00Z"),
            "{out}"
        );
        assert!(out.contains("correction [2] (withdrawn by [3])"), "{out}");
        assert!(
            out.contains("correction [3] withdraws [2], by emp-david"),
            "{out}"
        );
        // Nothing is printed under a field nobody corrected.
        let disposition = out.find("  disposition:").expect("disposition");
        let evidence = out.find("  evidence:").expect("evidence");
        assert!(
            !out[disposition..evidence].contains("correction ["),
            "{out}"
        );
    }

    #[test]
    fn a_multiline_metadata_value_keeps_its_lines() {
        let job = json!({"metadata": {"claim": "first line\nsecond line"}});
        let out = packet_section(&job, now_step(&job));
        assert!(out.contains("    first line\n    second line\n"), "{out}");
    }

    /// THE PROBE-TIME RULE IS SAID WHERE BUILDERS READ (c0ac92b8): the
    /// line names the refusing function and the tokens it refuses,
    /// taken from the constant itself rather than retyped, so the brief
    /// cannot say a token the gate does not refuse.
    #[test]
    fn the_probe_time_invariant_names_the_refusal_and_its_tokens_from_the_constant() {
        let invs = invariants(&repo()).expect("the invariants derive");
        let inv = invs
            .iter()
            .find(|i| i.name == "probe time")
            .expect("a probe-time invariant");
        assert_eq!(inv.authority, "crates/core/boss-jobs/src/probe.rs");
        let text = inv.lines.join("\n");
        assert!(text.contains("reads_git_time_with_an_offset"), "{text}");
        for token in boss_jobs::probe::GIT_TIME_WITH_AN_OFFSET {
            assert!(text.contains(token), "{token} missing from: {text}");
        }
        assert!(text.contains("--format=%ct"), "{text}");
        assert!(text.contains("date -u -d"), "{text}");
        assert!(text.contains("midnight"), "{text}");
        // And the cutoff the brief names is the FIXED one (a92571a6):
        // a builder who dates it from HEAD writes a car that starves.
        assert!(
            text.contains(boss_jobs::probe::CAR_CONVERGED_AT_VAR),
            "{text}"
        );
    }

    /// 9843aeb9 (2026-09-19): the base-check invariant prescribed the
    /// TWO-dot `git diff --numstat origin/main HEAD`, which diffs the
    /// two TIPS. That was correct only by ADJACENCY to the
    /// `--is-ancestor` line above it — the forms agree exactly when
    /// origin/main IS an ancestor of HEAD, and the builder is told to
    /// run the guard first. But the guard is the line that FAILS when
    /// main has moved, and a builder reading that failure runs the diff
    /// next: the one case where tip-to-tip reports every commit that
    /// landed on main while it worked as the branch's own deletions
    /// (car 6e738252, one commit behind: 47 files / 5235 deletions
    /// against the three-dot form's 7 files / 16). Three dots diff from
    /// the MERGE-BASE, so the line is correct whether or not the guard
    /// ran, and the ordering stops being load-bearing. Same argument
    /// 8d054cb2 made for the rules document; that car's pin walks the
    /// document's `--stat` occurrences, so this literal — Rust source,
    /// a different flag — needs its own.
    #[test]
    fn the_base_check_invariant_diffs_from_the_merge_base_not_the_tips() {
        let invs = invariants(&repo()).expect("the invariants derive");
        let inv = invs
            .iter()
            .find(|i| i.name == "base check")
            .expect("a base-check invariant");
        assert_eq!(
            inv.authority,
            "crates/orchestrators/boss-cli/src/freshness.rs"
        );
        let text = inv.lines.join("\n");
        assert!(
            text.contains("merge-base --is-ancestor origin/main HEAD"),
            "{text}"
        );
        let check = "git diff --numstat origin/main";
        assert!(text.contains(check), "{text}");
        for (at, _) in text.match_indices(check) {
            assert!(
                text[at + check.len()..].starts_with("...HEAD"),
                "a tip-to-tip diff survives in the base-check invariant at byte {at}: {text}"
            );
        }
    }

    #[test]
    fn the_rendered_invariants_name_their_authority_beside_each_statement() {
        let invs = invariants(&repo()).expect("the invariants derive");
        let rendered = invariant_section(&invs, LANE_CAR);
        for inv in invs.iter().filter(|i| i.lanes.contains(&LANE_CAR)) {
            assert!(
                rendered.contains(&inv.authority),
                "{:?} is printed without the file that decides it",
                inv.name
            );
        }
        assert!(rendered.contains("infra/dev/as-gate-uid.sh"));
        assert!(rendered.contains("pre-flight lints"));
    }

    /// The rules half: the document for the step's own profile follows
    /// the invariants, so a builder is briefed with the rules of the
    /// tree it stands in — and a packet declaring no profile is briefed
    /// as a builder rather than with nothing.
    #[test]
    fn a_rescope_request_opens_the_dispatch_brief() {
        let mut item = json!({
            "kind": "backlog-item",
            "metadata": {"rescope_requested": {"ask": "Write the observable finish line."}},
            "steps": [{"spec_slug": "build", "status": "ready"}],
        });
        let brief = |item: &Value| render(&repo(), Some(item), "builder", None, None).unwrap();
        assert!(
            brief(&item).starts_with("== RESCOPE REQUEST ==\n\nWrite the observable finish line.")
        );
        let mut answered = item.clone();
        answered["metadata"]["finish_line"] = json!("The output includes the result.");
        assert!(brief(&answered).starts_with("== THE PACKET"));
        item["metadata"]["rescope_requested"]["ask"] = json!(" ");
        assert!(brief(&item).starts_with("== THE PACKET"));
    }

    #[test]
    fn the_brief_ends_with_the_rules_for_the_steps_profile() {
        let declared = json!({
            "id": "39d0b528-ff69-4cb8-ba82-408b641da66c",
            "kind": "backlog-item",
            "metadata": {},
            "steps": [
                { "spec_slug": "triage", "status": "completed", "metadata": {} },
                // The WHOLE projection, as car 1 writes it — four keys
                // together. It carried two until dacee8cc, which is
                // the shape dispatch has always read as no projection
                // at all.
                { "spec_slug": "build", "status": "ready",
                  "metadata": { "agent_profile": "analyst", "agent_model": "opus-5[1m]",
                                "agent_budget_usd": 4.0, "agent_effort": "high" } },
            ],
        });
        assert_eq!(profile_for(Some(&declared), None), "analyst");
        let undeclared = json!({
            "steps": [{ "spec_slug": "build", "status": "ready", "metadata": {} }],
        });
        assert_eq!(profile_for(Some(&undeclared), None), "builder");
        assert_eq!(profile_for(None, None), "builder");

        let out = render(&repo(), Some(&undeclared), "builder", None, None).expect("renders");
        let packet = out.find("== THE PACKET").expect("the packet half");
        let invariants = out.find("== THE INVARIANTS").expect("the invariant half");
        let rules = out.find("== THE RULES").expect("the rules half");
        assert!(
            packet < invariants && invariants < rules,
            "packet, invariants, rules"
        );
        assert!(out.contains("# Builder rules"));
        assert!(out.contains(HOW_TO_USE));
        // No packet: invariants and rules alone.
        let alone = render(&repo(), None, "builder", None, None).expect("renders");
        assert!(!alone.contains("== THE PACKET"));
        assert!(alone.contains("== THE RULES"));
    }

    /// ONE READER, ONE ANSWER (backlog dacee8cc). The step-then-row
    /// fallback was spelled twice — `boss dispatch` read all four
    /// projected keys or fell through to the row, `boss brief` read
    /// `agent_profile` alone — so half a projection made the two verbs
    /// disagree about which lane a step belongs to, and the brief a
    /// human read before dispatching was not the one the dispatch
    /// would render. Measured 2026-09-22: 195 live steps across
    /// page-audit, backlog-item and user-feedback carry no `agent_`
    /// key at all (the whole page march plus nine others), so this
    /// fallback decides the lane for most agent work on the instance.
    #[test]
    fn the_brief_and_the_dispatch_read_the_block_the_same_way() {
        let row = json!({
            "kind": "page-audit",
            "steps": [
                { "title": "measure", "kind": "task",
                  "agent": { "profile": "analyst", "model": "opus-5[1m]",
                             "budget_usd": 4, "effort": "high" } },
            ],
        });
        // HALF A PROJECTION IS NONE — dispatch's own rule since car 1,
        // because the four keys are written together. A step carrying
        // only `agent_profile` is therefore the row's lane, not that
        // key's.
        let half = json!({
            "kind": "page-audit",
            "steps": [{ "spec_slug": "measure", "status": "ready",
                        "metadata": { "agent_profile": "builder" } }],
        });
        let step = now_step(&half).expect("the open step");
        assert_eq!(
            crate::dispatch::settings_for(step, Some(&row)).map(|s| s.profile),
            Some("analyst".to_string()),
        );
        assert_eq!(profile_for(Some(&half), Some(&row)), "analyst");

        // A FULL projection wins over the row: the packet is pinned to
        // the version it was admitted under, and the projection is
        // that version's declaration.
        let projected = json!({
            "kind": "page-audit",
            "steps": [{ "spec_slug": "measure", "status": "ready",
                        "metadata": { "agent_profile": "builder",
                                      "agent_model": "opus-5[1m]",
                                      "agent_budget_usd": 5.0,
                                      "agent_effort": "high" } }],
        });
        assert_eq!(profile_for(Some(&projected), Some(&row)), "builder");

        // Neither half declares anything: the default lane, as before
        // profiles existed.
        let bare = json!({
            "kind": "page-audit",
            "steps": [{ "spec_slug": "measure", "status": "ready", "metadata": {} }],
        });
        assert_eq!(profile_for(Some(&bare), Some(&row)), "analyst");
        assert_eq!(profile_for(Some(&bare), None), "builder");
    }

    /// A page-audit `measure` step, in the shape the live one has
    /// (read from the system of record 2026-09-19, packet c0d2caf0).
    fn a_step_with_a_specification() -> Value {
        json!({
            "id": "c0d2caf0-bfc5-4163-b81e-97f9273a0404",
            "kind": "page-audit",
            "metadata": { "route": "/it/auth-admin", "department": "it" },
            "steps": [
                { "spec_slug": "opened", "status": "completed", "metadata": {} },
                {
                    "spec_slug": "measure",
                    "kind": "task",
                    "status": "active",
                    "title": "Inventory the page and the department's needs",
                    "assignee_id": "claude@algedonic.dev",
                    "fields": [
                        { "name": "controls_md", "field_type": "string",
                          "required": true, "filled_by": "executor" },
                        { "name": "needs_md", "field_type": "string",
                          "required": false, "filled_by": "executor" },
                    ],
                    "metadata": {
                        "agent_profile": "analyst",
                        "agent_budget_usd": 4.0,
                        "audience": { "role": "platform-admin" },
                        "authority_role": "platform-admin",
                        "human_only": false,
                        "procedure": "Read the PAGE and the DEPARTMENT, and write the \
                                      difference as a list.\nCount what you list.",
                    },
                },
            ],
        })
    }

    /// A REQUIRED field with a declared sibling-enum exception (design
    /// 5415496a Q1; backlog 7c0fd1e3) names the exception, so the
    /// analyst at draft-design reads the stale and decline exits in the
    /// contract instead of a bare REQUIRED that says there are none.
    #[test]
    fn a_required_field_names_its_declared_exception() {
        let job = json!({
            "steps": [{
                "spec_slug": "draft-design",
                "title": "Draft the design",
                "kind": "task",
                "status": "active",
                "fields": [
                    {"name": "design_id", "field_type": "string", "required": true,
                     "optional_when": {"field": "disposition", "values": ["stale", "decline"]}},
                    {"name": "disposition", "field_type": "filed|stale|decline", "required": false},
                ],
                "metadata": {"procedure": "Draft it."},
            }],
        });
        let out = now_step(&job)
            .and_then(step_section)
            .expect("a step with fields has a section");
        assert!(
            out.contains("REQUIRED (not when disposition is stale|decline)"),
            "{out}"
        );
    }

    /// THE BRIEF CARRIES THE THING IT SENDS THE READER TO FOLLOW
    /// (c8faa7f3, measured on analyst run d5e0f287). The brief rendered
    /// JOB metadata and a one-line `now at`; the 1915-character
    /// `procedure` that IS the step's specification lives in STEP
    /// metadata, and so did the `fields` a completion is refused for.
    /// The whole premise of the verb is that it saves the reader a
    /// fetch of the packet, and it did not.
    #[test]
    fn the_step_half_carries_the_procedure_and_the_fields_required_at_done() {
        let job = a_step_with_a_specification();
        let out = now_step(&job)
            .and_then(step_section)
            .expect("a step with a procedure has a section");
        assert!(out.contains("Read the PAGE and the DEPARTMENT"), "{out}");
        assert!(out.contains("Count what you list."), "{out}");
        assert!(out.contains("controls_md"), "{out}");
        assert!(out.contains("REQUIRED"), "{out}");
        assert!(
            out.contains("needs_md") && out.contains("optional"),
            "{out}"
        );
        assert!(out.contains("human_only"), "{out}");
        // The agent block is the run's, not the specification's: the
        // run section states model, budget and effort already.
        assert!(!out.contains("agent_budget_usd"), "{out}");

        // A `build` step carrying only its agent block has no
        // specification to print, so a builder's brief is unchanged.
        let build = json!({
            "steps": [{
                "spec_slug": "build", "kind": "task", "status": "active",
                "title": "Build the change", "fields": [],
                "metadata": { "agent_profile": "builder", "agent_effort": "high",
                              "authority_role": "platform-admin" },
            }],
        });
        assert_eq!(now_step(&build).and_then(step_section), None);
        let rendered = render(&repo(), Some(&build), "builder", None, None).expect("renders");
        assert!(!rendered.contains("== THE STEP"), "{rendered}");
    }

    /// THE SELECTOR IS THE STEP EVERY SECTION READS (backlog 4661a4a6).
    /// A packet at two open steps, briefed for the second: the position
    /// line, THE PROTOCOL's dated procedure and THE STEP all name it.
    /// With no selector the brief is the first open step, as `boss brief`
    /// always was, and a selector the packet does not carry is refused
    /// rather than answered with another step.
    #[test]
    fn a_selected_step_is_the_one_every_section_prints() {
        let step = |slug: &str, title: &str, procedure: &str| {
            json!({
                "spec_slug": slug, "kind": "task", "status": "ready", "title": title,
                "fields": [{ "name": format!("{slug}_field"), "field_type": "string",
                             "required": true, "filled_by": "executor" }],
                "metadata": { "procedure": procedure },
            })
        };
        let job = json!({
            "id": "4661a4a6-0000-0000-0000-000000000000",
            "kind": "ship-a-change",
            "workflow_version": 2,
            "steps": [
                step("proven", "Proven in prod", "FIRST-PROCEDURE"),
                step("landed-review", "Reviewed after landing", "SECOND-PROCEDURE"),
            ],
        });
        let row = json!({ "version": 3, "steps": [
            { "title": "landed-review", "metadata_defaults": { "procedure": "SECOND-PROCEDURE" } },
        ]});

        let chosen = render_with(
            &repo(),
            Some(&job),
            Some("landed-review"),
            "reviewer",
            Some(&row),
            None,
            None,
            None,
        )
        .expect("renders");
        assert!(
            chosen.contains("now at: Reviewed after landing\n        step `landed-review`"),
            "{chosen}"
        );
        assert!(
            chosen.contains("Reviewed after landing — step `landed-review`, kind task"),
            "{chosen}"
        );
        assert!(chosen.contains("landed-review_field"), "{chosen}");
        assert!(chosen.contains("SECOND-PROCEDURE"), "{chosen}");
        assert!(
            chosen.contains("The `landed-review` procedure below"),
            "THE PROTOCOL dates the selected step's procedure: {chosen}"
        );
        for other in ["Proven in prod", "proven_field", "FIRST-PROCEDURE"] {
            assert!(!chosen.contains(other), "{other} leaked: {chosen}");
        }

        // No selector: the first open step, unchanged.
        let default = render(&repo(), Some(&job), "builder", None, None).expect("renders");
        assert!(
            default.contains("Proven in prod — step `proven`, kind task"),
            "{default}"
        );
        assert!(!default.contains("SECOND-PROCEDURE"), "{default}");

        // A selector the packet does not carry: refused, naming it.
        let err = render_with(
            &repo(),
            Some(&job),
            Some("landed-reveiw"),
            "reviewer",
            None,
            None,
            None,
            None,
        )
        .expect_err("refused");
        assert!(
            format!("{err:#}").contains("has no step `landed-reveiw` to brief"),
            "{err:#}"
        );
    }

    #[test]
    fn a_brief_prints_the_dispatched_step_of_the_same_slug() {
        let mut job = json!({
            "id": "c20365e4-bff6-4b88-8f49-40bba4208f6e",
            "kind": "ship-a-change",
            "steps": [
                {
                    "id": "engineering", "spec_slug": "belongs-here", "kind": "task",
                    "title": "Engineering duty", "status": "completed",
                    "metadata": { "procedure": "ENGINEERING-PROCEDURE" },
                },
                {
                    "id": "testing", "spec_slug": "belongs-here", "kind": "task",
                    "title": "Testing duty", "status": "active",
                    "metadata": { "procedure": "TESTING-PROCEDURE" },
                },
            ],
        });
        let slug = Some("belongs-here");
        let dispatched = crate::dispatch::choose_step(&job, slug).expect("one open step");
        assert_eq!(dispatched["id"], "testing");
        let rendered = render_with(&repo(), Some(&job), slug, "builder", None, None, None, None)
            .expect("the dispatched step can be briefed");
        assert!(
            rendered.contains("Testing duty — step `belongs-here`, kind task, status active"),
            "{rendered}"
        );
        let selected = rendered
            .split("\n== ")
            .find(|section| section.starts_with("THE STEP"))
            .expect("the selected step has a specification");
        assert!(selected.contains("TESTING-PROCEDURE"), "{selected}");
        assert!(!selected.contains("ENGINEERING-PROCEDURE"), "{selected}");

        job["steps"][0]["status"] = json!("ready");
        let error = selected_step(&job, slug).expect_err("two open steps need disambiguation");
        assert!(
            error.to_string().contains("engineering, testing"),
            "{error}"
        );

        job["steps"][0]["status"] = json!("completed");
        job["steps"][1]["status"] = json!("completed");
        assert_eq!(
            selected_step(&job, slug).expect("historical step").unwrap()["id"],
            "engineering"
        );
    }

    /// ONE BRIEF OF SEVERAL (backlog 05b9a54d). `boss brief <packet>`
    /// with no `--step`, on a packet at two open steps, briefed the
    /// first and said nothing about the second, so a reader took one
    /// step's contract for the packet's whole. It now says which step it
    /// chose and names the others; a selector, or a packet at one open
    /// step, prints no such section.
    #[test]
    fn a_brief_without_a_selector_names_the_other_open_steps() {
        let step = |slug: &str, status: &str| json!({ "spec_slug": slug, "kind": "task", "status": status, "title": slug });
        let two = json!({
            "id": "05b9a54d-0000-0000-0000-000000000000",
            "kind": "ship-a-change",
            "steps": [
                step("filed", "completed"),
                step("proven", "ready"),
                step("landed-review", "active"),
                step("closed", "pending"),
            ],
        });
        let out = render(&repo(), Some(&two), "builder", None, None).expect("renders");
        let several = out
            .find("== ONE BRIEF OF SEVERAL — this packet has 2 open steps ==")
            .expect("the several section");
        assert!(
            out.find("== THE PACKET").expect("packet") < several,
            "{out}"
        );
        assert!(
            several < out.find("== THE INVARIANTS").expect("invariants"),
            "{out}"
        );
        for want in [
            "this brief is for `proven`, the first open step",
            "Also open: `landed-review`.",
            "boss brief 05b9a54d-0000-0000-0000-000000000000 --step <slug>",
        ] {
            assert!(out.contains(want), "{want:?} in:\n{out}");
        }
        for not_open in ["`filed`", "`closed`"] {
            assert!(!out[several..].lines().take(5).any(|l| l.contains(not_open)));
        }

        // Selected: the reader chose, so the brief does not say it chose.
        let chosen = render_with(
            &repo(),
            Some(&two),
            Some("landed-review"),
            "builder",
            None,
            None,
            None,
            None,
        )
        .expect("renders");
        assert!(!chosen.contains("ONE BRIEF OF SEVERAL"), "{chosen}");

        // One open step: nothing to choose between.
        let one = json!({
            "id": "05b9a54d-0000-0000-0000-000000000000",
            "steps": [step("filed", "completed"), step("build", "ready")],
        });
        let out = render(&repo(), Some(&one), "builder", None, None).expect("renders");
        assert!(!out.contains("ONE BRIEF OF SEVERAL"), "{out}");
    }

    /// `boss brief --step` (05b9a54d) reaches the renderer through the
    /// one seam `run` calls, and the lane it is rendered for is the
    /// SELECTED step's, not the first open one's.
    #[tokio::test]
    async fn re_review_brief_renders_the_latest_prior_changes_before_the_step() {
        const CAR: &str = "eaf3be6a-0000-4000-8000-000000000001";
        const PRIOR: &str = "eaf3be6a-0000-4000-8000-000000000002";
        const CURRENT: &str = "eaf3be6a-0000-4000-8000-000000000003";
        const REPAIR: &str = "eaf3be6a-0000-4000-8000-000000000004";
        let old = "a".repeat(40);
        let new = "b".repeat(40);
        let mut car = json!({
            "id": CAR,
            "kind": "ship-a-change",
            "status": "open",
            "metadata": {"branch": "fix/record-receipt"},
            "steps": [{
                "spec_slug": "review", "kind": "task", "status": "ready",
                "title": "Open for review",
                "metadata": {"agent_run": CURRENT, "hold_sha": new}
            }, {
                "spec_slug": "gate", "status": "completed",
                "metadata": {"build_run": REPAIR}
            }]
        });
        let prior = json!({
            "id": PRIOR, "kind": "agent-run", "opened_at": "2026-11-30T10:00:00Z",
            "metadata": {
                "packet": CAR, "step": "review",
                "review": {
                    "car": CAR, "verdict": "changes", "reviewed_sha": old,
                    "findings_items": [{
                        "id": "F1", "severity": "blocking", "file": "src/main.rs",
                        "line": 12, "claim": "Carry the original receipt\n== Finding continuation ==",
                        "reproduce": "Read the fixture"
                    }]
                }
            }
        });
        let current = json!({
            "id": CURRENT, "kind": "agent-run", "opened_at": "2026-11-30T11:00:00Z",
            "metadata": {"packet": CAR, "step": "review"}
        });
        let repair = json!({
            "id": REPAIR, "kind": "agent-run",
            "metadata": {
                "report": "The repaired tree carries the original receipt.\n== Report continuation ==",
                "handed_to_gate": {
                    "schema": 1, "run": REPAIR,
                    "gate_run": "eaf3be6a-0000-4000-8000-000000000005",
                    "command": "eaf3be6a-0000-4000-8000-000000000006",
                    "event_id": "eaf3be6a-0000-4000-8000-000000000007",
                    "receipt_event_id": "eaf3be6a-0000-4000-8000-000000000008",
                    "accepted_at": "2026-11-30T10:30:00Z", "accepted_by": "agent-builder",
                    "sha": new, "branch": "fix/record-receipt"
                }
            }
        });
        let query = crate::dispatch::review_runs_query(CAR);
        let fetch = |path: String| {
            let answer = if path == query {
                Some(json!({"total": 2, "data": [current, prior]}))
            } else if path == format!("/api/jobs/{PRIOR}") {
                Some(prior.clone())
            } else if path == format!("/api/jobs/{REPAIR}") {
                Some(repair.clone())
            } else {
                None
            };
            async move { Ok(answer) }
        };
        let root = repo();
        for (head, repaired) in [(&new, true), (&old, false)] {
            car["steps"][0]["metadata"]["hold_sha"] = json!(head);
            let out = render_reading(
                &root,
                Some(&car),
                Some("review"),
                "reviewer",
                None,
                &fetch,
                |_| anyhow::bail!("the recorded heads need no forge read"),
            )
            .await
            .unwrap();
            let review = out.find("== PRIOR REVIEW");
            if repaired {
                let review = review.expect("prior review appears");
                let step = out.find("== THE STEP").expect("step appears");
                assert!(review < step, "{out}");
                let section = &out[review..step];
                assert!(section.contains(PRIOR), "{section}");
                assert!(
                    section.contains(&format!("git diff {old}..{new}")),
                    "{section}"
                );
                assert!(
                    section.contains("F1 [blocking] src/main.rs:12"),
                    "{section}"
                );
                assert!(section.contains("The repaired tree carries the original receipt."));
                assert!(
                    section.contains("    == Finding continuation =="),
                    "{section}"
                );
                assert!(
                    section.contains("    == Report continuation =="),
                    "{section}"
                );
                assert!(section.contains("the builder's own account, unverified"));
            } else {
                assert!(review.is_none(), "{out}");
            }
        }
    }

    #[tokio::test]
    async fn re_review_brief_indents_unavailable_details() {
        let car = json!({
            "id": "eaf3be6a-0000-4000-8000-000000000001",
            "kind": "ship-a-change",
            "steps": [{
                "spec_slug": "review",
                "status": "ready",
                "metadata": {"agent_run": "eaf3be6a-0000-4000-8000-000000000002"}
            }]
        });
        let unavailable = |_: String| async {
            anyhow::bail!("Review history could not be read.\nThe recorded result is unavailable.")
        };
        let section = prior_review_for(Some(&car), Some("review"), "reviewer", true, &unavailable)
            .await
            .expect("render the unavailable history");
        let why = [
            "    Review history could not be read.",
            "    The recorded result is unavailable.",
        ];
        assert_eq!(
            section.lines().collect::<Vec<_>>(),
            [
                "== PRIOR REVIEW — unavailable ==",
                "",
                why[0],
                why[1],
                "",
                "== FINDINGS A RELEASE ANSWERS — unavailable ==",
                "",
                why[0],
                why[1],
            ]
        );
    }

    /// The finding set is served by the jobs API, which rolls after this
    /// CLI can: an answer without it is said, never read as "nothing open".
    #[tokio::test]
    async fn a_history_that_serves_no_finding_set_is_said() {
        const CAR: &str = "eaf3be6a-0000-4000-8000-000000000001";
        let car = json!({"id": CAR});
        for (body, want) in [
            (
                json!({"car": CAR, "data": [], "total": 0}),
                "serves no finding set yet",
            ),
            (
                json!({"car": CAR, "data": [], "total": 0, "findings_unread": "no registry"}),
                "no registry",
            ),
        ] {
            let fetch = |_: String| {
                let body = body.clone();
                async move { Ok(Some(body)) }
            };
            let why = crate::dispatch::read_applicable_findings(&car, &fetch)
                .await
                .unwrap_err();
            assert!(format!("{why:#}").contains(want), "{why:#}");
        }
        let nothing =
            |_: String| async { Ok(Some(json!({"findings": {"blockers": [], "left_out": []}}))) };
        let section = crate::dispatch::read_applicable_findings(&car, &nothing).await;
        assert!(section.unwrap().is_none());
    }

    /// A history can hold far more findings than a START has room for. The
    /// section keeps to its bound and counts what it left out.
    #[tokio::test]
    async fn a_long_finding_set_is_cut_to_its_bound_and_counted() {
        const RUN: &str = "eaf3be6a-0000-4000-8000-000000000002";
        let blockers: Vec<_> = (1..=100)
            .map(|n| {
                json!({"review_run": RUN, "id": format!("F{n}"), "status": "open",
                       "claim": "é".repeat(1024)})
            })
            .collect();
        let fetch = |_: String| {
            let body = json!({"findings": {"blockers": blockers, "left_out": []}});
            async move { Ok(Some(body)) }
        };
        let car = json!({"id": "eaf3be6a-0000-4000-8000-000000000001"});
        let section = crate::dispatch::read_applicable_findings(&car, &fetch)
            .await
            .unwrap()
            .unwrap();
        assert!(section.len() < 10 * 1024, "{}", section.len());
        let shown = section.matches("review_run = ").count();
        assert!(shown > 0 && shown < 100, "{shown}");
        assert!(
            section.contains(&format!("{} more are not shown", 100 - shown)),
            "{section}"
        );
    }

    #[tokio::test]
    async fn boss_brief_threads_its_step_to_the_renderer_and_the_lane() {
        let job = json!({
            "id": "05b9a54d-0000-0000-0000-000000000000",
            "kind": "ship-a-change",
            "steps": [
                { "spec_slug": "proven", "kind": "task", "status": "ready",
                  "title": "Proven in prod",
                  "metadata": { "agent_profile": "builder", "agent_model": "opus-5",
                                "agent_budget_usd": 1.0, "agent_effort": "low" } },
                { "spec_slug": "landed-review", "kind": "task", "status": "ready",
                  "title": "Reviewed after landing",
                  "metadata": { "agent_profile": "reviewer", "agent_model": "opus-5",
                                "agent_budget_usd": 1.0, "agent_effort": "low" } },
            ],
        });
        let none = |_: String| async { Ok(None) };
        let out = render_reading(
            &repo(),
            Some(&job),
            Some("landed-review"),
            "reviewer",
            None,
            none,
            |_| anyhow::bail!("this brief needs no forge read"),
        )
        .await
        .expect("renders");
        assert!(
            out.contains("now at: Reviewed after landing"),
            "the selected step: {out}"
        );
        assert!(!out.contains("ONE BRIEF OF SEVERAL"), "{out}");

        let err = render_reading(
            &repo(),
            Some(&job),
            Some("nope"),
            "builder",
            None,
            none,
            |_| anyhow::bail!("this brief needs no forge read"),
        )
        .await
        .expect_err("an unknown slug is refused");
        assert!(format!("{err:#}").contains("has no step `nope` to brief"));

        assert_eq!(
            profile_at(selected_step(&job, Some("landed-review")).unwrap(), None),
            "reviewer"
        );
        assert_eq!(
            profile_at(selected_step(&job, None).unwrap(), None),
            "builder"
        );
        assert_eq!(profile_at(None, None), "builder");
    }

    /// THE ONE LINE IT DID RENDER WAS WRONG TWICE (c8faa7f3). It read
    /// `now at: measure (ready)`: `measure` is the `spec_slug`, a key
    /// no surface shows — the title is "Inventory the page and the
    /// department's needs" — and the status was already `active`,
    /// because the claim door had moved it. The status half is fixed
    /// at the other end (dispatch renders after the claim, from a
    /// re-read); this is the naming half.
    #[test]
    fn the_now_at_line_names_the_step_the_way_a_surface_names_it() {
        let job = a_step_with_a_specification();
        let out = packet_section(&job, now_step(&job));
        assert!(
            out.contains("now at: Inventory the page and the department's needs"),
            "{out}"
        );
        assert!(out.contains("step `measure`"), "{out}");
        assert!(out.contains("status active"), "{out}");
        assert!(out.contains("held by claude@algedonic.dev"), "{out}");
        assert!(
            !out.contains("now at: measure"),
            "the slug alone is the line that taught a reader to mistrust the brief: {out}"
        );
    }

    /// AN INVARIANT IS PRINTED TO A LANE THAT CAN ACT ON IT, AND TO NO
    /// OTHER (c8faa7f3). The analyst dispatch got the gate's phase
    /// list, its uid and gid, fixture paths, the base check and the
    /// probe-time rule — about forty lines for a profile that ships no
    /// car, enters no gate and pushes nothing — crowding out the ones
    /// it could use.
    #[test]
    fn a_lane_is_briefed_with_its_own_invariants_and_none_of_the_others() {
        let job = a_step_with_a_specification();
        let analyst = render(&repo(), Some(&job), "analyst", None, None).expect("renders");
        let builder = render(&repo(), Some(&job), "builder", None, None).expect("renders");

        // The car lane's invariants are absent from the step lane...
        for car_only in [
            "gate uid / gid",
            "pre-flight lints",
            "infra/dev/as-gate-uid.sh",
            "--park-probe",
            "CARGO_BUILD_JOBS",
        ] {
            assert!(
                !analyst.contains(car_only),
                "the analyst brief carries the car lane's `{car_only}`"
            );
            assert!(
                builder.contains(car_only),
                "the builder brief lost `{car_only}` — it must still see what it saw"
            );
        }
        // ...and the step lane's is absent from the car lane.
        assert!(analyst.contains("the system of record"), "{analyst}");
        assert!(analyst.contains("control read"), "{analyst}");
        assert!(!builder.contains("== THE INVARIANTS — for the `step` lane"));
        assert!(analyst.contains("# Analyst rules"), "{analyst}");
        assert!(builder.contains("# Builder rules"));
        // Both lanes get the step's own specification: it is the
        // packet's content, not a profile's preference.
        assert!(analyst.contains("== THE STEP"), "{analyst}");
        assert!(builder.contains("== THE STEP"));

        // The section says which lane it is, so a reader knows what it
        // is NOT being told.
        assert!(
            analyst.contains("== THE INVARIANTS — for the `step` lane"),
            "{analyst}"
        );
        assert!(builder.contains("== THE INVARIANTS — for the `car` lane"));
    }

    /// Every invariant is filed under at least one lane a document can
    /// declare: one filed under a lane no profile reads is printed to
    /// nobody, which is the same defect as printing it to everybody.
    #[test]
    fn every_invariant_is_filed_under_a_lane_a_document_can_declare() {
        let invs = invariants(&repo()).expect("the invariants derive");
        for inv in &invs {
            assert!(!inv.lanes.is_empty(), "{:?} names no lane", inv.name);
            for lane in &inv.lanes {
                assert!(
                    LANES.contains(lane),
                    "{:?} is filed under `{lane}`, which is not a lane: {LANES:?}",
                    inv.name
                );
            }
        }
        for lane in LANES {
            assert!(
                invs.iter().any(|i| i.lanes.contains(&lane)),
                "no invariant is filed under the `{lane}` lane, so a profile briefed \
                 in it reads a section that says nothing"
            );
        }
    }

    /// The step lane's own invariant names the address from the ONE
    /// file that spells it — the lint `the-estate-address-lives-once`
    /// refuses that literal anywhere else, so a brief could not state
    /// it even if it wanted to.
    #[test]
    fn the_system_of_record_invariant_reads_the_address_from_the_estate_file() {
        let live = std::fs::read_to_string(repo().join("infra/estate/estate.toml"))
            .expect("the estate file");
        let url = sor_url(&live).expect("the estate file spells sor_url");
        assert!(url.starts_with("http"), "{url}");
        // The cluster spelling is a different key and must not be read
        // as this one.
        assert_eq!(sor_url("sor_cluster_url = \"http://x:7900\"\n"), None);
        assert_eq!(
            sor_url("sor_url = \"http://example:7900\"\n").as_deref(),
            Some("http://example:7900")
        );
        let invs = invariants(&repo()).expect("the invariants derive");
        let inv = invs
            .iter()
            .find(|i| i.name == "the system of record")
            .expect("a system-of-record invariant");
        assert_eq!(inv.authority, "infra/estate/estate.toml");
        assert!(
            inv.lines.iter().any(|l| l.contains(&url)),
            "{:?}",
            inv.lines
        );
        assert_eq!(inv.lanes, vec![LANE_STEP, LANE_TENANT]);
    }

    /// The Rust briefing and shell maintenance readers must agree about
    /// the checkout they name. Execute the real shell reader, not a
    /// second shell formula written in this test.
    #[test]
    fn the_brief_and_reclaimer_select_the_same_tenant_checkout() {
        let root = boss_testing::scratch_dir("brief-tenant-checkout-equality");
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        // The suffix keeps fixture checkouts absent, so this real reader
        // never reaches Git or a live tenant checkout.
        let repositories = [
            format!("acme/acme-{suffix}"),
            format!("another/nested/tenant-{suffix}"),
            format!("bare-{suffix}"),
        ];
        let instances = root.join("instances.toml");
        boss_testing::write_file(
            &instances,
            &repositories
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    format!("[tenant{i}]\ntenant_repo = \"{name}\"\ntenant_ref = \"main\"\n")
                })
                .collect::<String>(),
        );
        let text = reclaimer_fixture_text(&instances);
        for name in repositories {
            let expected = tenant_checkout(&name);
            assert!(
                text.contains(&format!("tenant checkout {expected} ({name}@main): absent")),
                "the brief selects {expected} for {name}, but the real reclaimer said:\n{text}"
            );
        }
    }

    fn reclaimer_fixture_text(instances: &std::path::Path) -> String {
        let source = std::fs::read_to_string(repo().join("infra/cluster/dev-scratch-reclaim.sh"))
            .expect("the production reclaimer reads");
        let mount_defaults = source
            .lines()
            .filter(|line| line.starts_with("WORK_MOUNT="))
            .collect::<Vec<_>>();
        assert_eq!(
            mount_defaults.len(),
            1,
            "the production mount has one default"
        );
        let mount_default = mount_defaults[0];
        let (_, body) = source
            .split_once("fast_forward_tenant_checkouts() {")
            .expect("the production tenant reader exists");
        let (body, _) = body.split_once("\n}\n").expect("the tenant reader closes");
        let script = format!(
            "set -eu\n{mount_default}\nlog() {{ printf '%s\\n' \"$*\"; }}\n\
             problem() {{ printf '%s\\n' \"unexpected problem: $*\" >&2; return 1; }}\n\
             TENANT_FF=''\nfast_forward_tenant_checkouts() {{{body}\n}}\n\
             fast_forward_tenant_checkouts\n"
        );
        let mut command = std::process::Command::new("bash");
        command
            .args(["-c", &script])
            .env_remove("WORK_MOUNT")
            .env("TENANT_INSTANCES", instances);
        let empty = crate::door_env::NoTokenInReach::new().expect("empty fixture token directory");
        empty.apply(&mut command);
        let out = command.output().expect("the fixture shell runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("the reader logs UTF-8")
    }

    #[test]
    fn the_tenant_sources_parse_is_pinned_between_readers() {
        let root = boss_testing::scratch_dir("brief-tenant-source-equality");
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let instances = root.join("instances.toml");
        let fixture = format!(
            "tenant_repo = \"outside/outside-{suffix}\"\ntenant_ref = \"not-an-instance\"\n\
             # tenant_repo = \"comment/comment\"\n\
             [primary]\ntenant_repo = \"acme/tenant-{suffix}\"\ntenant_ref = \"main\"\n\
             [release]\ntenant_ref = \"release/v1\" # a fetched branch or tag\ntenant_repo = \"acme/tenant-{suffix}\"\n\
             [duplicate]\ntenant_repo = \"acme/tenant-{suffix}\"\ntenant_ref = \"main\"\n\
             [image]\ntenant_dir = \"examples/brewery\"\n\
             [incomplete]\ntenant_repo = \"acme/incomplete-{suffix}\"\n\
             [empty]\ntenant_repo = \"\"\ntenant_ref = \"main\"\n"
        );
        boss_testing::write_file(&instances, &fixture);
        let expected = tenant_sources(&fixture)
            .iter()
            .map(|source| format!("{}@{}", source.repo, source.reference))
            .collect::<std::collections::BTreeSet<_>>();
        let text = reclaimer_fixture_text(&instances);
        let selected = text
            .lines()
            .filter_map(|line| {
                line.split_once(" (")
                    .and_then(|(_, tail)| tail.split_once("): "))
                    .map(|(pair, _)| pair.to_string())
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            selected, expected,
            "the actual shell and Rust readers disagree:\n{text}"
        );
        assert_eq!(
            text.lines().count(),
            expected.len(),
            "each repo/ref pair is maintained once:\n{text}"
        );
    }

    #[test]
    fn the_paired_tenant_checkout_paths_are_pinned_between_readers() {
        let root = boss_testing::scratch_dir("brief-paired-tenant-checkout-equality");
        let name = format!("tenant-{}", uuid::Uuid::new_v4().simple());
        let first = format!("z-owner/{name}");
        let second = format!("a-owner/{name}");
        let pairs = [
            (&first, "stable"),
            (&first, "release/v1"),
            (&second, "main"),
            (&first, "release-v1"),
            (&first, "stable"),
        ];
        let fixture = pairs
            .iter()
            .enumerate()
            .map(|(i, (repo, reference))| {
                format!("[instance{i}]\ntenant_repo = \"{repo}\"\ntenant_ref = \"{reference}\"\n")
            })
            .collect::<String>();
        let instances = root.join("instances.toml");
        boss_testing::write_file(&instances, &fixture);
        let sources = tenant_sources(&fixture);
        let text = reclaimer_fixture_text(&instances);
        let mut selected = std::collections::BTreeSet::new();
        let mut paths = std::collections::BTreeSet::new();
        for source in &sources {
            let expected = tenant_source_checkout(source, &sources);
            assert!(
                text.contains(&format!(
                    "tenant checkout {expected} ({}@{}): absent",
                    source.repo, source.reference
                )),
                "the brief selects {expected}, but the real reclaimer said:\n{text}"
            );
            selected.insert((&source.repo, &source.reference));
            paths.insert(expected);
        }
        assert_eq!(
            paths.len(),
            selected.len(),
            "distinct pairs have distinct checkout paths"
        );
        assert_eq!(
            text.lines().count(),
            selected.len(),
            "duplicate declarations are maintained once:\n{text}"
        );
        assert_eq!(
            tenant_source_checkout(&sources[0], &sources),
            tenant_checkout(&first),
            "the existing primary checkout is preserved"
        );
    }

    /// THE TENANT REPO IS THE INSTANCE'S (design fd8b5143, backlog
    /// 6a34e9bc): read out of instances.toml the way its own header says
    /// every reader reads it, one key per line under a section. An
    /// image-sourced instance (`tenant_dir`) names no repo, and a repo
    /// with no ref cannot be delivered, so neither is a source.
    #[test]
    fn the_tenant_repo_invariant_reads_each_instances_source_from_instances_toml() {
        let text = "\
# a comment naming tenant_repo = \"nobody/else\"
source = \"prod\"
[prod]
namespace = \"boss\"
tenant_repo = \"acme/acme-co\"
tenant_ref = \"main\"
[playground]
tenant_dir = \"examples/x\"
[half]
tenant_repo = \"acme/no-ref\"
";
        assert_eq!(
            tenant_sources(text),
            vec![TenantSource {
                instance: "prod".into(),
                repo: "acme/acme-co".into(),
                reference: "main".into(),
            }]
        );
        assert_eq!(tenant_checkout("acme/acme-co"), "/work/acme-co");

        // The live file, and the invariant it becomes — filed under the
        // tenant lane alone, naming every source the file declares.
        let live = tenant_sources(
            &std::fs::read_to_string(repo().join(INSTANCES)).expect("instances.toml"),
        );
        assert!(!live.is_empty(), "prod names its tenant repo");
        let invs = invariants(&repo()).expect("the invariants derive");
        let inv = invs
            .iter()
            .find(|i| i.name == "the tenant repo")
            .expect("a tenant-repo invariant");
        assert_eq!(inv.authority, INSTANCES);
        assert_eq!(inv.lanes, vec![LANE_TENANT]);
        for s in &live {
            assert!(
                inv.lines
                    .iter()
                    .any(|l| l.contains(&s.repo) && l.contains(&tenant_source_checkout(s, &live))),
                "{:?}",
                inv.lines
            );
        }
        assert!(
            inv.lines.iter().any(|l| l.contains("merge-tenant-main")),
            "names the one way the ref moves: {:?}",
            inv.lines
        );
        // None of the car lane's gate facts reach a tenant builder.
        let tenant = invariant_section(&invs, LANE_TENANT);
        assert!(tenant.contains("the tenant repo"), "{tenant}");
        assert!(tenant.contains("the system of record"), "{tenant}");
        assert!(!tenant.contains("gate uid"), "{tenant}");
        assert!(!tenant.contains("cargo jobs"), "{tenant}");
    }

    /// A page-audit packet pinned to v2, at its `measure` step, holding
    /// the procedure that was current when it was OPENED — the live
    /// shape read from the system of record (794e8d61, 2026-09-19).
    fn pinned_at_v2() -> Value {
        json!({
            "id": "c0d2caf0-bfc5-4163-b81e-97f9273a0404",
            "kind": "page-audit",
            "workflow_version": 2,
            "steps": [{
                "spec_slug": "measure",
                "kind": "task",
                "status": "active",
                "title": "Inventory the page and the department's needs",
                "metadata": { "procedure": "Read the PAGE and the DEPARTMENT." },
            }],
        })
    }

    /// The registry's ACTIVE row, as `GET /api/workflows/{kind}` serves
    /// it: `version` plus `steps[].metadata_defaults`, which is where a
    /// step's `procedure` is copied FROM at materialisation.
    fn active_row(version: i64, procedure: &str) -> Value {
        json!({
            "kind": "page-audit",
            "version": version,
            "steps": [{
                "title": "measure",
                "metadata_defaults": { "procedure": procedure },
            }],
        })
    }

    /// NOTHING SAID WHICH VERSION OF A PROCEDURE A PACKET WAS RUNNING
    /// (backlog 794e8d61). A step's `procedure` is copied out of the
    /// Workflow row at materialisation, so a packet carries the prose
    /// that was current when it OPENED, permanently — publishing v3
    /// changes what future packets materialise and nothing else. The
    /// brief renders that stored text as the executor's specification
    /// and said nothing about its age, so the lag could not be seen,
    /// measured, or decided about: 47 page-audit packets were open on
    /// v2 and ~94 completions were due to run against superseded
    /// instructions.
    #[test]
    fn the_protocol_section_names_the_version_the_stored_procedure_came_from() {
        let job = pinned_at_v2();

        // BEHIND, AND THE TEXT REALLY MOVED: the version pair alone
        // over-reports, so the verdict is the comparison.
        let out = protocol_section(
            &job,
            now_step(&job),
            Some(&active_row(3, "Read the PAGE, then COMPLETE it.")),
        )
        .expect("a packet with a pinned version has a protocol section");
        assert!(out.contains("page-audit v2"), "{out}");
        assert!(out.contains("1 version behind"), "{out}");
        assert!(out.contains("did NOT reach"), "{out}");

        // BEHIND BY A VERSION THAT DID NOT TOUCH THIS STEP: the stored
        // text is old and current at the same time, which is the case
        // a bare version line would call stale.
        let same = protocol_section(
            &job,
            now_step(&job),
            Some(&active_row(3, "Read the PAGE and the DEPARTMENT.")),
        )
        .expect("section");
        assert!(same.contains("identical"), "{same}");
        assert!(!same.contains("did NOT reach"), "{same}");

        // PINNED TO THE CURRENT VERSION: nothing is lagging.
        let current = protocol_section(
            &job,
            now_step(&job),
            Some(&active_row(2, "Read the PAGE and the DEPARTMENT.")),
        )
        .expect("section");
        assert!(current.contains("is current"), "{current}");

        // THE ROW COULD NOT BE READ. The pin is still a fact and is
        // still printed; what is NOT known is said rather than assumed
        // — a brief that silently claims currency is the defect.
        let unread = protocol_section(&job, now_step(&job), None).expect("section");
        assert!(unread.contains("page-audit v2"), "{unread}");
        assert!(unread.contains("not read"), "{unread}");
        assert!(!unread.contains("is current"), "{unread}");

        // A packet with no pinned version prints no claim about one.
        assert_eq!(
            protocol_section(&json!({"kind": "page-audit"}), None, None),
            None
        );
    }

    /// The section rides in the brief, ABOVE the specification it
    /// dates, and a rendered brief cannot carry the stored procedure
    /// without saying which version it came from.
    #[test]
    fn the_brief_dates_the_specification_it_renders() {
        let job = pinned_at_v2();
        let row = active_row(3, "Read the PAGE, then COMPLETE it.");
        let out = render(&repo(), Some(&job), "analyst", Some(&row), None).expect("renders");
        let packet = out.find("== THE PACKET").expect("the packet half");
        let protocol = out.find("== THE PROTOCOL").expect("the protocol half");
        let step = out.find("== THE STEP").expect("the step half");
        assert!(packet < protocol && protocol < step, "{out}");
    }

    /// A TRUST-BOUNDARY PACKET'S BRIEF NAMES THE HOLD (backlog
    /// 486dde37). The mark rides the packet; the brief — and so every
    /// prompt `boss dispatch` prints, which is this rendering — says it
    /// directly under the packet, with the area read from the list and
    /// the `--hold` the gate will refuse the park without. An unmarked
    /// packet's brief carries no such section.
    #[test]
    fn a_trust_boundary_packets_brief_names_the_hold_under_the_packet() {
        let mut job = pinned_at_v2();
        job["metadata"]["trust_boundary"] =
            json!({ "area": "gateway-route", "reason": "adds a public route" });
        let out = render(&repo(), Some(&job), "builder", None, None).expect("renders");
        let packet = out.find("== THE PACKET").expect("the packet half");
        let trust = out.find("== TRUST BOUNDARY —").expect("the trust section");
        let protocol = out.find("== THE PROTOCOL").expect("the protocol half");
        assert!(packet < trust && trust < protocol, "{out}");
        assert!(out.contains("adds a public route"), "{out}");
        assert!(
            out.contains("--hold 'trust-boundary car (area gateway-route"),
            "{out}"
        );
        assert!(
            out.contains(crate::trust_boundary::REGISTRY),
            "the area is judged against the list: {out}"
        );

        let unmarked =
            render(&repo(), Some(&pinned_at_v2()), "builder", None, None).expect("renders");
        assert!(!unmarked.contains("== TRUST BOUNDARY —"), "{unmarked}");
    }

    /// THE PRE-FLIGHT DOOR IS READ, NOT RESTATED (backlog 5d919334,
    /// 2026-09-22). CLAUDE.md §Doors decides which mode a builder runs
    /// before a push; the builder rules carried their own copy of it,
    /// still reading `--quick` a day after §Doors moved to `--lint`.
    /// That is the same shape as c94ddc6f one level out: a document
    /// vouching for a tree it did not read.
    #[test]
    fn a_builder_brief_routes_candidate_checks_through_the_published_worker() {
        let invs = invariants_with(&repo(), |store| {
            crate::door_env::DevChild::Forward(store.join("dev-build"))
        })
        .expect("the invariants derive from this tree");
        let preflight = block_of(&invs, "pre-flight");
        assert!(
            preflight.starts_with(
                "/work/tools/dev-control/dev-build exec-auto -- /bin/bash infra/gate.sh --lint"
            ),
            "an ACTIVATED pre-flight must name the published controller, not run candidate lints beside credentials: {preflight}"
        );
        let worker = block_of(&invs, "worker execution");
        for required in [
            "direct interpreters",
            "Never run the candidate infra/dev/dev-build.py",
            "first dispatched builder",
        ] {
            assert!(worker.contains(required), "missing {required}: {worker}");
        }
    }

    #[test]
    fn the_uid_section_names_the_activated_controller_route() {
        let readings = std::cell::Cell::new(0);
        let invs = invariants_with(&repo(), |store| {
            readings.set(readings.get() + 1);
            crate::door_env::DevChild::Forward(store.join("dev-build"))
        })
        .expect("the invariants derive");
        let uid = block_of(&invs, "verify as the gate");
        let worker = published_worker_door(
            &read(&repo(), "crates/orchestrators/boss-cli/src/door_env.rs").unwrap(),
        )
        .unwrap();
        assert!(
            uid.starts_with(&format!("{worker} exec-auto -- <worker argv>")),
            "the UID section itself must name the activated route: {uid}"
        );
        assert!(!uid.contains("Give it the command bare"), "{uid}");
        assert!(uid.contains("ACTIVATED"), "{uid}");
        assert_eq!(
            readings.get(),
            1,
            "all sections share one isolation reading"
        );
    }

    #[test]
    fn the_uid_section_stops_on_unreadable_isolation_without_a_local_command() {
        let invs = invariants_with(&repo(), |_| {
            crate::door_env::DevChild::Refuse("fixture selector is unreadable".into())
        })
        .expect("the invariants derive");
        let uid = block_of(&invs, "verify as the gate");
        assert!(uid.starts_with("STOP:"), "{uid}");
        assert!(uid.contains("fixture selector is unreadable"), "{uid}");
        assert!(!uid.contains("<your command>"), "{uid}");
        assert!(!uid.contains("exec-auto --"), "{uid}");
    }

    #[test]
    fn the_uid_section_does_not_infer_a_closed_store_from_source_text() {
        let invs = invariants_with(&repo(), |_| crate::door_env::DevChild::Local)
            .expect("the held invariants derive");
        let uid = block_of(&invs, "verify as the gate");
        let worker = published_worker_door(
            &read(&repo(), "crates/orchestrators/boss-cli/src/door_env.rs").unwrap(),
        )
        .unwrap();
        assert!(uid.contains("HELD"), "{uid}");
        assert!(
            !uid.contains(&format!(
                "because {} is closed to it",
                worker.trim_end_matches("/dev-build")
            )),
            "{uid}"
        );
        assert!(uid.contains("If this caller cannot read"), "{uid}");
    }

    /// THE DOOR THE BRIEF NAMES MUST EXIST (backlog 5008a6c9,
    /// 2026-10-15). With activation held, `/work/tools/dev-control/
    /// enabled` does not exist and `dev-build` is a link into it, so the
    /// pre-flight the brief named exited 127 — measured again by the
    /// builder of this car, 2026-10-18 — and two builders fell back to a
    /// local run the brief had not named. Held, the brief names the
    /// route that works and says what it proves; it names no command
    /// that cannot run.
    #[test]
    fn a_held_isolation_names_the_local_preflight_and_no_dead_door() {
        let invs = invariants_with(&repo(), |_| crate::door_env::DevChild::Local)
            .expect("the invariants derive from this tree");
        let preflight = block_of(&invs, "pre-flight");
        // Through the door that reads the selector again when it RUNS
        // (backlog 9a37d9d8): this render's reading is minutes to an hour
        // old by then, and a bare `/bin/bash infra/gate.sh` would run the
        // candidate lints beside credentials if activation came between.
        // MAIN'S door, by absolute path (backlog 6d2e2653, review run
        // 012c8dcf): spelled relative, the builder's worktree ran its own
        // copy — a branch editing the door ran its edit, and a worktree
        // cut before the door landed had none and exited 127 unexplained.
        let main = crate::shared_checkout::read(&repo())
            .expect("git reads this tree")
            .main_toplevel();
        let door = main.join(HELD_DOOR);
        assert!(door.is_absolute(), "{}", door.display());
        assert!(
            preflight.starts_with(&format!(
                "/bin/bash {} infra/gate.sh --lint > <your scratch dir>/",
                door.display()
            )),
            "held, the pre-flight's first line is the local run through MAIN's held door: {preflight}"
        );
        assert!(
            preflight.contains("127") && preflight.contains(&main.display().to_string()),
            "held, the pre-flight says what a missing door means and whose checkout it is: {preflight}"
        );
        assert!(
            preflight.contains("exit 75"),
            "held, the pre-flight says what the door does once activated: {preflight}"
        );
        // The HOLD is what its owner lifts; activation is what lifting
        // it is (9a37d9d8 (a)) — the old line said the opposite.
        let worker = block_of(&invs, "worker execution");
        assert!(!worker.contains("Activation is lifted"), "{worker}");
        assert!(worker.contains(HELD_DOOR), "{worker}");
        for inv in ["pre-flight", "worker execution"] {
            let text = block_of(&invs, inv);
            assert!(
                !text.contains("exec-auto --"),
                "held, the {inv} invariant names a controller command that exits 127: {text}"
            );
            assert!(
                text.contains("HELD"),
                "{inv} does not say it is held: {text}"
            );
            assert!(
                text.contains("/work/tools/dev-control/enabled"),
                "{inv} does not name the selector it read: {text}"
            );
        }
        assert!(
            block_of(&invs, "pre-flight").contains("source preparation"),
            "held, a local pre-flight must say it is not isolation proof"
        );
    }

    /// A selector that is there and wrong is neither route: every child
    /// of this CLI refuses (design a68fc42a D1), so the brief says stop
    /// rather than printing a command that will refuse or a local run
    /// the rules forbid.
    #[test]
    fn a_refused_selector_names_a_stop_and_no_command() {
        let invs = invariants_with(&repo(), |_| {
            crate::door_env::DevChild::Refuse("its selector names /elsewhere".into())
        })
        .expect("the invariants derive from this tree");
        for inv in ["pre-flight", "worker execution"] {
            let text = block_of(&invs, inv);
            assert!(text.starts_with("STOP"), "{inv}: {text}");
            assert!(
                text.contains("its selector names /elsewhere"),
                "{inv}: {text}"
            );
            assert!(!text.contains("exec-auto --"), "{inv}: {text}");
        }
        // Nothing was printed to run, so nothing has an exit status to
        // echo (9a37d9d8 (b)).
        let preflight = block_of(&invs, "pre-flight");
        assert!(!preflight.contains("echo $?"), "{preflight}");
        assert!(!preflight.contains("NEXT command"), "{preflight}");
    }

    /// The live render reads the same selector the child door reads, at
    /// the store the tree declares — not a second opinion of its own.
    #[test]
    fn the_rendered_isolation_is_the_child_doors_own_reading() {
        let live = invariants(&repo()).expect("the invariants derive from this tree");
        let store = published_worker_door(
            &std::fs::read_to_string(repo().join("crates/orchestrators/boss-cli/src/door_env.rs"))
                .expect("door_env.rs"),
        )
        .expect("the store is declared");
        let observed =
            crate::door_env::dev_child_route(Path::new(store.trim_end_matches("/dev-build")));
        let chosen = invariants_with(&repo(), |_| observed.clone()).expect("derive");
        assert_eq!(
            block_of(&live, "pre-flight"),
            block_of(&chosen, "pre-flight")
        );
    }

    fn block_of(invs: &[Invariant], name: &str) -> String {
        invs.iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("no {name:?} invariant"))
            .lines
            .join("\n")
    }

    /// THE PARADIGM IS READ, NOT RETYPED (backlog 53abeb8d, David
    /// 2026-11-08: "systematically update protocols as we touch them to
    /// reflect the new design paradigm; departments are just the name
    /// now for the tier of stations under the Company station"). The
    /// words a touched row moves to are the lint's, which refuses a v2
    /// key the station row type does not carry, and the departments are
    /// whichever station rows stand directly under the root today.
    #[test]
    fn the_paradigm_is_read_out_of_the_lint_and_the_station_tree() {
        let invs = invariants(&repo()).expect("derive");
        let inv = invs
            .iter()
            .find(|i| i.name == "paradigm")
            .expect("a paradigm invariant");
        assert_eq!(inv.authority, PARADIGM_LINT);
        assert_eq!(inv.lanes, vec![LANE_CAR]);
        let printed = inv.lines.join("\n");
        let lint = std::fs::read_to_string(repo().join(PARADIGM_LINT)).expect("the lint");
        for var in [
            "V2_STATION_KEYS",
            "V1_STATION_KEYS",
            "V2_WORKFLOW_KEY",
            "V1_WORKFLOW_KEY",
        ] {
            let value = shell_word_list(&lint, var).unwrap_or_else(|| panic!("{var} in the lint"));
            assert!(
                printed.contains(&value),
                "{var}={value} not printed:\n{printed}"
            );
        }
        let tier_one = tier_one_stations(&repo()).expect("the station rows parse");
        assert!(
            tier_one.iter().any(|s| s == "engineering"),
            "engineering stands under the root: {tier_one:?}"
        );
        assert!(
            !tier_one.iter().any(|s| s == "algedonic" || s == "gates"),
            "the root and a tier-2 station are not departments: {tier_one:?}"
        );
        for name in &tier_one {
            assert!(
                printed.contains(name.as_str()),
                "{name} not printed:\n{printed}"
            );
        }
    }

    /// A RETIRED ROW IS NOT A DEPARTMENT (review 4a4e8146 R1 on car
    /// 97ace7fb). The tree is the active, id-bearing rows, as
    /// `boss_jobs::station_tree::tree_rows` selects them; a retired child
    /// kept in the declared files read as a current department.
    #[test]
    fn a_retired_station_is_not_a_department() {
        let root = boss_testing::scratch_dir("brief-tier-one");
        let dir = root.join(STATION_ROWS);
        boss_testing::create_dir(&dir);
        let row = |name: &str, id: &str, parent: Option<&str>, status: &str| {
            let parent = parent
                .map(|p| format!("parent = \"{p}\"\nline = \"{name}\"\n"))
                .unwrap_or_default();
            boss_testing::write_file(
                &dir.join(format!("{name}.toml")),
                &format!(
                    "[[station]]\nname = \"{name}\"\nid = \"{id}\"\n{parent}status = \"{status}\"\n"
                ),
            );
        };
        row("root", "root-id", None, "active");
        row("current", "current-id", Some("root-id"), "active");
        assert_eq!(tier_one_stations(&root).expect("read"), vec!["current"]);
        row("retired-team", "retired-id", Some("root-id"), "retired");
        // A retired root beside the live one is no second root either.
        row("old-root", "old-root-id", None, "retired");
        assert_eq!(tier_one_stations(&root).expect("read"), vec!["current"]);
    }

    /// A QUEUE THE COMPANY HOSTS IS NOT A DEPARTMENT (design 2910ec3d car
    /// 1, backlog 878fd1e7). When the executive desk dissolved, the
    /// person's queues moved to the root itself, and a department is a
    /// child of the root with a line of its own: the queue draws the
    /// company's, so the brief does not call it a department.
    #[test]
    fn a_queue_the_company_hosts_is_not_a_department() {
        let root = boss_testing::scratch_dir("brief-tier-one-hosted");
        let dir = root.join(STATION_ROWS);
        boss_testing::create_dir(&dir);
        boss_testing::write_file(
            &dir.join("root.toml"),
            "[[station]]\nname = \"root\"\nid = \"root-id\"\nstatus = \"active\"\nline = \"company\"\n",
        );
        boss_testing::write_file(
            &dir.join("works.toml"),
            "[[station]]\nname = \"works\"\nid = \"works-id\"\nparent = \"root-id\"\nstatus = \"active\"\nline = \"works\"\n",
        );
        boss_testing::write_file(
            &dir.join("my-queue.toml"),
            "[[station]]\nname = \"my-queue\"\nid = \"queue-id\"\nparent = \"root-id\"\nstatus = \"active\"\n",
        );
        assert_eq!(tier_one_stations(&root).expect("read"), vec!["works"]);
    }

    #[test]
    fn a_shell_word_list_is_read_only_from_its_own_assignment() {
        let src = "# V1_STATION_KEYS=\"nope\"\nV1_STATION_KEYS=\"department floor\"\nX=1\n";
        assert_eq!(
            shell_word_list(src, "V1_STATION_KEYS"),
            Some("department floor".into())
        );
        assert_eq!(shell_word_list(src, "V2_STATION_KEYS"), None);
        assert_eq!(
            shell_word_list("V1_STATION_KEYS=\"\"\n", "V1_STATION_KEYS"),
            None
        );
    }

    #[test]
    fn the_published_worker_door_is_derived_and_an_unread_store_is_refused() {
        assert_eq!(
            published_worker_door("const DEV_CONTROL_STORE: &str = \"/owned-control\";"),
            Some("/owned-control/dev-build".into())
        );
        for source in [
            "",
            "// const DEV_CONTROL_STORE: &str = \"/wrong\";",
            "const DEV_CONTROL_STORE: &str = \"relative\";",
        ] {
            assert_eq!(published_worker_door(source), None, "{source}");
        }
    }

    #[test]
    fn the_preflight_door_is_read_out_of_the_doors_list() {
        let claude = std::fs::read_to_string(repo().join("CLAUDE.md")).expect("CLAUDE.md");
        let door = preflight_door(&claude)
            .expect("CLAUDE.md §Doors no longer carries a `Before pushing` door");
        assert!(
            door.starts_with("infra/gate.sh --"),
            "the `Before pushing` door is a gate.sh mode; §Doors names `{door}`"
        );

        let invs = invariants(&repo()).expect("the invariants derive from this tree");
        let inv = invs
            .iter()
            .find(|i| i.name == "pre-flight")
            .expect("a `pre-flight` invariant, so a rules document can quote the door");
        assert_eq!(inv.authority, "CLAUDE.md", "§Doors decides this one");
        assert!(inv.lanes.contains(&LANE_CAR), "a car is what gets pushed");
        let lines = inv.lines.join("\n");
        assert!(
            lines.contains(&door),
            "the invariant prints a door §Doors does not name. §Doors: `{door}`\n{lines}"
        );
        // THE COLLAPSE, not a correction: ONE spelling of the mode in
        // the whole block. A second one is the copy this packet is
        // about, one word later.
        assert_eq!(
            lines.matches("infra/gate.sh ").count(),
            1,
            "the pre-flight invariant names a gate.sh mode more than once:\n{lines}"
        );
    }

    /// THE COST IS READ, NOT TYPED (backlog 07ad55b3, 2026-10-19). The
    /// pre-flight invariant said "clippy scoped to the crates this tree
    /// changed, seconds against the ~11 minutes a gate costs" under a
    /// heading claiming it was read out of CLAUDE.md's `Before pushing`
    /// entry — but the sentence was typed into this file, and after
    /// 1c03eeb0 measured `--lint` at 509-695 s the entry said minutes
    /// while every builder brief still said seconds. The figure the
    /// brief prints is now the entry's own measurement, so the two
    /// cannot disagree. Checked against a reading of CLAUDE.md made
    /// HERE, independently of `preflight_cost`, so a parser that
    /// answered with a constant would fail too.
    ///
    /// A GATE RUNS THIS WHATEVER THE CAR CHANGED (review e207853d,
    /// 2026-10-20). `invariants` refuses to render every lane's brief
    /// when the entry records no measurement, and a CLAUDE.md-only car
    /// selects no crate: the file-input index skips a slash-less literal
    /// and `path_shapes` maps no rule for it, so the docs edit that
    /// re-measures `--lint` in other words gated green and would have
    /// stopped dispatch. Declared, this test is the canary every scoped
    /// gate and `--lint` run on the live CLAUDE.md.
    ///
    /// AND IT CHARACTERISES THE COST BY THE NUMBER ALONE. The first fix
    /// printed "minutes, not seconds: that entry measured `--lint` at
    /// <n> s" — a unit typed here under "read out of that entry", which
    /// went on saying minutes when the review edited the entry to 45 s.
    // tree-wide pin — it reads CLAUDE.md, which no changed-file map attributes to boss-cli
    #[test]
    fn the_preflight_cost_is_the_measurement_the_doors_entry_records() {
        let claude = std::fs::read_to_string(repo().join("CLAUDE.md")).expect("CLAUDE.md");
        let entry: String = claude
            .split("- **Before pushing")
            .nth(1)
            .and_then(|e| e.split("\n\n- **").next())
            .expect("CLAUDE.md §Doors carries a `Before pushing` entry")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let secs = entry
            .split("`--lint` took ")
            .nth(1)
            .and_then(|r| r.split(' ').next())
            .expect("the `Before pushing` entry records what `--lint` took");
        let block = block_of(
            &invariants(&repo()).expect("the invariants derive from this tree"),
            "pre-flight",
        );
        assert!(
            block.contains(&format!("{secs} s")),
            "CLAUDE.md's `Before pushing` entry measured `--lint` at {secs} s and the \
             brief's pre-flight invariant does not print it:\n{block}"
        );
        let lower = block.to_lowercase();
        for typed in ["second", "minute"] {
            assert!(
                !lower.contains(typed),
                "the pre-flight invariant types a duration of its own ({typed:?}) beside the \
                 entry's {secs} s; only the entry's measurement may say what `--lint` \
                 costs (review e207853d):\n{block}"
            );
        }
    }

    /// The parse follows the source: change the entry's number and the
    /// reading changes with it; take the measurement out and it reads
    /// nothing, so the brief refuses rather than print a figure of its own.
    #[test]
    fn the_preflight_cost_parse_follows_the_entry() {
        let entry = "- **Before pushing — `infra/gate.sh --lint`.** on the pod\n  \
                     (2027-01-02, backlog x) `--lint`\n  took 999 s for a change.\n\n- **Next";
        assert_eq!(
            preflight_cost(entry),
            Some(PreflightCost {
                secs: 999,
                measured_on: "2027-01-02".into()
            })
        );
        assert_eq!(
            preflight_cost("- **Before pushing — `infra/gate.sh --lint`.** fast.\n\n- **Next"),
            None
        );
    }

    /// ONE ORDER, AND IT CHECKS BEFORE IT PUSHES (backlog e30ac196,
    /// 2026-09-28). The brief carried a typed `order` invariant —
    /// "cargo fmt -> COMMIT AND PUSH -> then any optional local check",
    /// marked written and citing infra/gate.sh, which states no order —
    /// while builder rule 4 and the brief's own `pre-flight` invariant
    /// put fmt, commit, clippy, the whole suites and the pre-flight
    /// BEFORE the push. Builder run 78f58d9c followed the first and
    /// breached the second. The order now lives once, in rule 4; this
    /// pins that nothing ahead of the pre-flight command in a rendered
    /// builder brief tells a builder to push, and that the rules' own
    /// push command comes after it.
    #[test]
    fn a_builder_brief_names_no_push_before_its_preflight() {
        let claude = std::fs::read_to_string(repo().join("CLAUDE.md")).expect("CLAUDE.md");
        let door = preflight_door(&claude).expect("CLAUDE.md §Doors carries the pre-flight door");
        // The door and its redirect, which every route that prints a
        // command spells — activated behind the controller, held behind
        // the held door (9a37d9d8) — so this holds whichever this host is.
        let preflight = format!("{door} > <your scratch dir>");
        let out = render(&repo(), None, "builder", None, None).expect("renders");
        let at = out
            .find(&preflight)
            .expect("a builder brief prints the pre-flight command");
        for line in out[..at].lines() {
            assert!(
                !line.to_lowercase().contains("push"),
                "a builder brief says push before it names the pre-flight `{preflight}` — \
                 builder rule 4 is the one order, and it checks first: {line:?}"
            );
        }
        // `git -C <your worktree> push …` since backlog 916fe290: the
        // needle is the command's tail, which names the push either way.
        let push = out
            .find("push origin HEAD:")
            .expect("the builder rules name the push command");
        assert!(
            at < push,
            "the builder rules name `git push` before the pre-flight `{preflight}`"
        );
    }

    /// AN INVARIANT'S FIRST LINE RUNS AS ONE PLAIN COMMAND (backlog
    /// 65cea113, 2026-09-23). The first line of an invariant is the one
    /// a builder copies into a shell, and a builder here runs in a
    /// worktree-isolated agent session whose harness refuses a command
    /// it cannot show stays out of another tree's git. Measured on run
    /// dba4bb17 against this tree, both invariant lines as printed:
    /// `bash infra/gate.sh --lint > <log> 2>&1; echo $?` was refused as
    /// "a construct too complex to verify", and `set -a; . infra/dev/
    /// pod-build.env; set +a` as "a string through ., which can't be
    /// verified" — while `bash infra/gate.sh --lint > <log> 2>&1` alone
    /// ran, and the tool reported its exit code. Three builders in one
    /// night each rediscovered the split by hand. The exit code the
    /// `; echo $?` printed is the command's own, so nothing is lost by
    /// dropping it; a pipe, a list or a sourced file is what the guard
    /// refuses, so none of them may appear before a trailing comment.
    #[test]
    fn every_invariants_first_line_runs_as_one_plain_command() {
        let invs = invariants(&repo()).expect("the invariants derive from this tree");
        let refused = [";", "&&", "||", "|", "$?", "$("];
        for inv in &invs {
            let first = inv.lines.first().expect("an invariant has a first line");
            let command = first.split(" #").next().unwrap_or(first).trim();
            for op in refused {
                assert!(
                    !command.contains(op),
                    "the {:?} invariant's first line carries `{op}`, which a worktree-isolated \
                     builder's harness refuses to run: {first}",
                    inv.name
                );
            }
            assert!(
                !command.starts_with(". ") && !command.starts_with("source "),
                "the {:?} invariant's first line sources a file, which the harness refuses: \
                 {first}",
                inv.name
            );
        }
    }

    const REPAIR_PACKET: &str = "f2b4385a-74d2-48b5-bf28-acfcecca165d";
    const REPAIR_CAR: &str = "ff1b7a35-ed93-4cb9-a1b8-d24050c21836";
    const REPAIR_REVIEWER: &str = "fae63341-0c72-4d81-9e44-368f51d2a3ed";

    /// An in-memory jobs API for a packet whose one open car stands held
    /// at head `1…1`, reviewed by [`REPAIR_REVIEWER`] with `verdict` at
    /// that head. A path named in `fail` answers a transport error, the
    /// way a reset connection or a 5xx reaches the reader; any path it
    /// does not hold answers no body.
    fn held_car_store(
        verdict: &str,
        fail: Option<String>,
    ) -> impl Fn(String) -> std::future::Ready<Result<Option<Value>>> {
        let head = "1".repeat(40);
        let listed = json!({
            "id": REPAIR_CAR, "kind": "ship-a-change", "status": "open",
            "metadata": { "backlog_item": REPAIR_PACKET, "branch": "fix/held",
                          "agent_run": "2f8f0316-3078-47bc-ac53-b93115e6c9dc" },
        });
        let mut car = listed.clone();
        car["steps"] = json!([{
            "id": "car-review", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
            "status": "ready",
            "metadata": { "hold": "trust-boundary car", "hold_sha": head,
                          "agent_run": REPAIR_REVIEWER },
        }]);
        let reviewer = json!({
            "id": REPAIR_REVIEWER, "kind": "agent-run", "status": "closed",
            "opened_at": "2026-10-20T02:25:23.187018Z",
            "metadata": {
                "packet": REPAIR_CAR, "step": "review",
                "review": crate::review_verdict::review_record(
                    &car, &head, verdict, "B1 (blocking): the lock races.", "t"),
            },
        });
        let answers = BTreeMap::from([
            (
                crate::dispatch::cars_for_item_query(REPAIR_PACKET),
                json!({ "data": [listed], "total": 1 }),
            ),
            (format!("/api/jobs/{REPAIR_CAR}"), car),
            (
                crate::dispatch::review_runs_query(REPAIR_CAR),
                json!({ "data": [reviewer.clone()], "total": 1 }),
            ),
            (format!("/api/jobs/{REPAIR_REVIEWER}"), reviewer),
        ]);
        move |path: String| {
            std::future::ready(if fail.as_deref() == Some(path.as_str()) {
                Err(anyhow::anyhow!("connection reset by peer"))
            } else {
                Ok(answers.get(&path).cloned())
            })
        }
    }

    fn repair_packet() -> Value {
        json!({ "id": REPAIR_PACKET, "kind": "backlog-item" })
    }

    /// A HAND-RUN BRIEF NAMES THE REPAIR THE DISPATCH WOULD (backlog
    /// f2b4385a). Measured on origin/main 2026-10-19: `boss brief` passed
    /// `None` for the repair, so only `boss dispatch` ever read a held
    /// car's review, and a builder briefed by hand onto a car sent back
    /// with changes was told nothing of the car, its head or the findings.
    /// The brief now reads through the dispatch's own repair read — the
    /// same list query, the car in full, the reviewer it names — and an
    /// in-memory store stands in for the jobs API.
    #[tokio::test]
    async fn a_hand_run_brief_reads_the_repair_the_dispatch_would() {
        let packet = repair_packet();
        let repair = repair_for(&packet, held_car_store("changes", None), |_| {
            Ok("1".repeat(40))
        })
        .await
        .expect("every read answered")
        .expect("a changes verdict at the hold's head is a repair, briefed by hand too");
        assert_eq!(
            (
                repair.car.as_str(),
                repair.head.as_str(),
                repair.review.as_str()
            ),
            (REPAIR_CAR, "1".repeat(40).as_str(), REPAIR_REVIEWER)
        );
        assert_eq!(repair.findings, "B1 (blocking): the lock races.");

        assert_eq!(
            repair_for(&packet, held_car_store("release", None), |_| Ok(
                "1".repeat(40)
            ))
            .await,
            Ok(None),
            "a released car is owed no repair, so the brief names none — and says nothing"
        );
    }

    /// A REPAIR THAT IS IN IS SAID (item 3221560c). The held car's changes
    /// were answered at a head no review has read, and the brief said
    /// nothing, so it read as if a build were owed. The dispatch refused
    /// the same packet with the sentence the builder needed.
    #[tokio::test]
    async fn a_hand_run_brief_says_when_the_repair_is_already_in() {
        let repaired = "2".repeat(40);
        let store = held_car_store("changes", None);
        let fetch = |path: String| {
            let car = path == format!("/api/jobs/{REPAIR_CAR}");
            let read = store(path);
            let repaired = repaired.clone();
            async move {
                let mut row = read.await?;
                if let (true, Some(row)) = (car, row.as_mut()) {
                    row["steps"][0]["metadata"]["hold_sha"] = json!(repaired);
                }
                Ok(row)
            }
        };
        let said = repair_for(&repair_packet(), fetch, |_| Ok("2".repeat(40)))
            .await
            .expect_err("a repair that is in is said, never taken for nothing owed");
        for want in [
            "the repair is in and owes a review of that head, not another build",
            &format!("boss dispatch {REPAIR_CAR} --step review"),
            "no REPAIR section",
        ] {
            assert!(said.contains(want), "{want:?} in {said}");
        }
    }

    /// …and when that head's review is already running, the brief names the
    /// run and starts no other (item 7ce824e2), whether the car's head is
    /// read off its hold or, on a car with none, at the forge.
    #[tokio::test]
    async fn a_hand_run_brief_names_the_review_already_running_on_the_repair() {
        const RUNNING: &str = "5e571078-dcf0-4f61-84fd-235f8828bcd8";
        for held in [true, false] {
            let store = held_car_store("changes", None);
            let fetch = |path: String| {
                let car = path == format!("/api/jobs/{REPAIR_CAR}");
                let runs = path == crate::dispatch::review_runs_query(REPAIR_CAR);
                let read = store(path);
                async move {
                    let mut row = read.await?.expect("the store holds every path read");
                    if car {
                        let review = &mut row["steps"][0]["metadata"];
                        review["agent_run"] = json!(RUNNING);
                        review["hold_sha"] = json!("2".repeat(40));
                        if !held {
                            *review = json!({ "agent_run": RUNNING });
                        }
                    } else if runs {
                        row["total"] = json!(2);
                        row["data"].as_array_mut().unwrap().push(json!({
                            "id": RUNNING, "kind": "agent-run", "status": "open",
                            "opened_at": "2026-10-21T02:25:23.187018Z",
                            "metadata": { "packet": REPAIR_CAR, "step": "review" },
                        }));
                    }
                    Ok(Some(row))
                }
            };
            let said = repair_for(&repair_packet(), fetch, |_| Ok("2".repeat(40)))
                .await
                .expect_err("a repair that is in is said");
            for want in ["the repair is in", RUNNING, "no REPAIR section"] {
                assert!(said.contains(want), "held {held}: {want:?} in {said}");
            }
            assert!(!said.contains("boss dispatch"), "held {held}: {said}");
        }
    }

    /// A FAILED READ IS NOT "NOT OWED" (backlog f2b4385a, review 097cb662
    /// B1). Measured on car 291c03be at 4123437a: the read of the car or of
    /// its reviewer failed into the same `Err(String)` as a judgement that
    /// no repair is owed, and `repair_for` took `.ok()` of it — so a reset
    /// connection briefed a builder with no REPAIR section and nothing said,
    /// exactly as a released car did. An unreadable read now comes back as
    /// the line the brief says, naming the car and the read that failed;
    /// "not owed" stays quiet, as the car's excludes ask.
    #[tokio::test]
    async fn a_hand_run_brief_says_when_the_repair_could_not_be_read() {
        let packet = repair_packet();
        for failed in [
            format!("/api/jobs/{REPAIR_CAR}"),
            format!("/api/jobs/{REPAIR_REVIEWER}"),
            crate::dispatch::review_runs_query(REPAIR_CAR),
        ] {
            let said = repair_for(
                &packet,
                held_car_store("changes", Some(failed.clone())),
                |_| Ok("1".repeat(40)),
            )
            .await
            .expect_err("a failed read is said, never taken for no repair");
            for want in [&REPAIR_CAR[..8], failed.as_str(), "no REPAIR section"] {
                assert!(said.contains(want), "{want:?} in {said}");
            }
        }
        // The cars list itself unreadable is said too, as it always was.
        let said = repair_for(
            &packet,
            held_car_store(
                "changes",
                Some(crate::dispatch::cars_for_item_query(REPAIR_PACKET)),
            ),
            |_| Ok("1".repeat(40)),
        )
        .await
        .expect_err("an unreadable cars list is said");
        assert!(said.contains("could not read the cars"), "{said}");
    }

    /// THE BRIEF PRINTS THE REPAIR IT READ (review 097cb662 N1). Mutant M4
    /// passed `None` for the repair in `boss brief`'s own `render_with`
    /// call and every test still passed, because only `repair_for` was
    /// tested and the wiring after it was not. The reads `boss brief`
    /// makes beyond the packet now sit behind one seam, and this renders
    /// through it.
    #[tokio::test]
    async fn boss_brief_renders_the_repair_section_it_read() {
        let packet = repair_packet();
        let out = render_reading(
            &repo(),
            Some(&packet),
            None,
            "builder",
            None,
            held_car_store("changes", None),
            |_| Ok("1".repeat(40)),
        )
        .await
        .expect("renders");
        let repair = out.find("== REPAIR").expect("the repair section");
        let invariants = out.find("== THE INVARIANTS").expect("the invariants");
        assert!(repair < invariants, "{out}");
        for want in [
            REPAIR_CAR,
            REPAIR_REVIEWER,
            "B1 (blocking): the lock races.",
        ] {
            assert!(out.contains(want), "{want:?} in the brief:\n{out}");
        }

        let out = render_reading(
            &repo(),
            Some(&packet),
            None,
            "builder",
            None,
            held_car_store("release", None),
            |_| Ok("1".repeat(40)),
        )
        .await
        .expect("renders");
        assert!(!out.contains("== REPAIR"), "{out}");
    }

    /// …but a brief for a delivery READ-BACK names no repair (backlog
    /// c84fffc5, 154092f7): the dispatch of that step reads none, and an
    /// analyst reading the live system adopts no branch. The same item
    /// briefed at its build, or before its build was delivered, still does.
    #[tokio::test]
    async fn a_delivery_read_backs_brief_names_no_repair() {
        let at = |step: &str, disposition: &str| {
            let mut packet = repair_packet();
            packet["status"] = json!("open");
            packet["steps"] = json!([
                { "id": "s-build", "spec_slug": "build", "status": "completed",
                  "metadata": { "disposition": disposition } },
                { "id": "s-step", "spec_slug": step, "status": "ready", "title": "A step",
                  "metadata": {} },
            ]);
            packet
        };
        for (packet, step, named) in [
            (
                at("prove-delivery", "delivered"),
                Some("prove-delivery"),
                false,
            ),
            (at("prove-delivery", "delivered"), None, false),
            (at("prove-delivery", "stale"), Some("prove-delivery"), true),
            (at("triage", "delivered"), Some("triage"), true),
        ] {
            let out = render_reading(
                &repo(),
                Some(&packet),
                step,
                "analyst",
                None,
                held_car_store("changes", None),
                |_| Ok("1".repeat(40)),
            )
            .await
            .expect("renders");
            assert_eq!(out.contains("== REPAIR"), named, "{step:?} of {packet}");
        }
    }
}
