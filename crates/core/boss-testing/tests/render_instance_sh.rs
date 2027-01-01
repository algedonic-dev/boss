//! `infra/cluster/render-instance.sh` is RUN, not read — against the
//! tree's own manifests and against fixture trees, so every verdict
//! below is one the script actually reached. Nothing here touches a
//! cluster.
//!
//! WHY THE RENDERER EXISTS (backlog 07d7549c; design ffc83387, decided
//! by David 2026-09-16). playground.algedonic.dev is a SECOND NAMESPACE
//! on the current cluster, and both it and prod converge on every
//! train. Every manifest under infra/cluster/manifests/ hard-codes
//! `namespace: boss`, one tenant path, `BOSS_SIM_ENABLED=false` and one
//! public hostname; a second namespace as a second copy of the YAML
//! would be the §9a pair that drifts. So there is ONE source — the
//! directory, which IS the prod instance — and an instance is rendered
//! from it at converge time with four parameters substituted, in the
//! idiom `manifests_with_image` already uses for the image sha.
//!
//! What each case pins:
//!   * the roster (`infra/cluster/instance-manifests.txt`) classifies
//!     every manifest in the directory in exactly one set, read here
//!     INDEPENDENTLY of the script — a new file must be classified
//!     (CLAUDE.md §9a: a fact that lives twice gets an equality test);
//!   * the prod render is BYTE-IDENTICAL to the directory, so landing
//!     the renderer changes nothing live until the runner is told to
//!     render a second instance;
//!   * the playground render substitutes exactly the four parameters
//!     (namespace, tenant, sim, hostname) plus the namespace-scoped DNS
//!     names, and drops the LoadBalancer IP pins that only one Service
//!     on the LAN can hold;
//!   * the refusals: an unknown namespace pattern, a tenant outside
//!     examples/, a manifest the roster does not classify, and a source
//!     value the files do not carry (the prod entry drifting from the
//!     files would make every other instance's substitution a no-op
//!     that answers instead of erroring).

use boss_testing::{repo_root, scratch_dir, write_file};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const SCRIPT: &str = "infra/cluster/render-instance.sh";
const ROSTER: &str = "infra/cluster/instance-manifests.txt";
const INSTANCES: &str = "infra/cluster/instances.toml";
const MANIFESTS: &str = "infra/cluster/manifests";

/// The exit code the renderer uses for a refusal — distinct from 0
/// (rendered) and 1 (something else went wrong), so a caller can tell
/// "this was refused, and the reason is on stderr" from a crash.
const REFUSED: i32 = 2;

/// The roster, read the way a second reader would: `<file> <set>` per
/// line, comments and blanks dropped.
fn roster_of(tree: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(tree.join(ROSTER))
        .expect("the tree carries infra/cluster/instance-manifests.txt")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let mut it = l.split_whitespace();
            (
                it.next().unwrap().to_string(),
                it.next().unwrap_or("").to_string(),
            )
        })
        .collect()
}

/// Every `*.yaml` basename in a manifests directory.
fn yaml_names(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".yaml"))
        .collect()
}

/// `key = "value"` / `key = true` lines under `[name]` headers — the
/// shell-readable subset the script itself parses.
/// The directory under /opt/boss an instance's pod reads: `tenant_dir`
/// for an image-sourced instance, `tenant` (the delivered ConfigMap
/// mount) for a repo-sourced one — prod, since the flip (2026-09-16).
fn tenant_of(inst: &BTreeMap<String, String>) -> String {
    inst.get("tenant_dir")
        .cloned()
        .unwrap_or_else(|| "tenant".to_string())
}

fn instances_of(tree: &Path) -> BTreeMap<String, BTreeMap<String, String>> {
    let text = std::fs::read_to_string(tree.join(INSTANCES))
        .expect("the tree carries infra/cluster/instances.toml");
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut section = String::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_string();
            out.entry(section.clone()).or_default();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.entry(section.clone())
                .or_default()
                .insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
        }
    }
    out
}

fn run(tree: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new("bash")
        .arg(repo_root().join(SCRIPT))
        .args(args)
        .env("BOSS_CLUSTER_TREE", tree)
        .output()
        .expect("bash runs the renderer");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// A fixture tree: the repository's own manifests, roster and instance
/// list copied into scratch, so a case can perturb one thing and watch
/// the refusal it earns.
fn fixture(case: &str) -> PathBuf {
    let tree = scratch_dir(&format!("render-instance-{case}")).join("tree");
    let dir = tree.join(MANIFESTS);
    std::fs::create_dir_all(&dir).unwrap();
    for name in yaml_names(&repo_root().join(MANIFESTS)) {
        std::fs::copy(repo_root().join(MANIFESTS).join(&name), dir.join(&name)).unwrap();
    }
    std::fs::copy(repo_root().join(ROSTER), tree.join(ROSTER)).unwrap();
    std::fs::copy(repo_root().join(INSTANCES), tree.join(INSTANCES)).unwrap();
    // The tenant directories the instance list points at must exist in
    // the tree with a manifest — the renderer refuses one it cannot
    // find (`tenant_dir`, since f4f5c387; the examples keep the manifest
    // at seeds/tenant.toml).
    for inst in instances_of(&repo_root()).values() {
        if let Some(d) = inst.get("tenant_dir") {
            let t = format!("{d}/seeds/tenant.toml");
            let dst = tree.join(&t);
            std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
            std::fs::copy(repo_root().join(&t), &dst).unwrap();
        }
    }
    tree
}

#[test]
fn the_collector_read_role_is_exact_and_stays_out_of_converge() {
    let tree = repo_root();
    let proposal = std::fs::read_to_string(tree.join("docs/managed-collector-read-permissions.md"))
        .expect("the reviewed Role is staged in documentation");
    let (_, fragment) = proposal
        .split_once("```json\n")
        .expect("the Role is a JSON block");
    let (role, _) = fragment
        .split_once("\n```")
        .expect("the Role block has an end");
    let role: serde_json::Value = serde_json::from_str(role).expect("one Kubernetes Role object");
    let name = "credential-broker-collector-identity-read";
    assert_eq!(
        role,
        serde_json::json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": {"name": name, "namespace": "boss-dev"},
            "rules": [
                {"apiGroups": [""], "resources": ["pods"], "verbs": ["list"]},
                {"apiGroups": [""], "resources": ["serviceaccounts"],
                 "resourceNames": ["boss-managed-cache-collector"], "verbs": ["get"]}
            ]
        })
    );

    let out = scratch_dir("render-instance-collector-read-role").join("out");
    let (rc, _, err) = run(&tree, &["--all", out.to_str().unwrap()]);
    assert_eq!(rc, 0, "--all: {err}");
    for namespace in std::fs::read_dir(out).unwrap() {
        let namespace = namespace.unwrap().path();
        for file in yaml_names(&namespace) {
            let manifest = namespace.join(file);
            let body = std::fs::read_to_string(&manifest).unwrap();
            assert!(
                !body.contains(name),
                "{} contains the staged Role name or a reference to it",
                manifest.display()
            );
        }
    }
}

#[test]
fn the_roster_classifies_every_manifest_exactly_once() {
    let roster = roster_of(&repo_root());
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for (file, set) in &roster {
        assert!(
            set == "instance" || set == "pipeline",
            "{ROSTER}: {file} is in set `{set}` — the sets are `instance` and `pipeline`"
        );
        *seen.entry(file.clone()).or_default() += 1;
    }
    let dups: Vec<_> = seen
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(f, _)| f)
        .collect();
    assert!(
        dups.is_empty(),
        "{ROSTER} names these more than once: {dups:?}"
    );
    let in_dir = yaml_names(&repo_root().join(MANIFESTS));
    let in_roster: BTreeSet<String> = seen.keys().cloned().collect();
    let unclassified: Vec<_> = in_dir.difference(&in_roster).collect();
    let phantom: Vec<_> = in_roster.difference(&in_dir).collect();
    assert!(
        unclassified.is_empty(),
        "{MANIFESTS} holds manifests {ROSTER} does not classify: {unclassified:?} — \
         add each as `instance` (rendered per instance) or `pipeline` (applied once, in prod)"
    );
    assert!(
        phantom.is_empty(),
        "{ROSTER} names manifests that are not in {MANIFESTS}: {phantom:?}"
    );
    // The script's own reading of the roster agrees with this one.
    let (rc, out, err) = run(&repo_root(), &["--roster"]);
    assert_eq!(rc, 0, "--roster: {err}");
    let printed: BTreeSet<(String, String)> = out
        .lines()
        .map(|l| {
            let (f, s) = l.split_once('\t').expect("file<TAB>set");
            (f.to_string(), s.to_string())
        })
        .collect();
    assert_eq!(printed, roster.into_iter().collect::<BTreeSet<_>>());
}

#[test]
fn the_instance_list_declares_prod_and_the_playground() {
    let inst = instances_of(&repo_root());
    let prod = &inst["prod"];
    let play = &inst["playground"];
    assert_eq!(prod["namespace"], "boss");
    assert_eq!(
        prod["sim"], "false",
        "the sim stays parked on prod (2026-09-05)"
    );
    assert_eq!(play["namespace"], "boss-playground");
    assert_eq!(
        play["sim"], "true",
        "the brewery sim runs on the playground"
    );
    assert_eq!(
        play["tenant_dir"], "examples/brewery",
        "the playground boots the public example from the image"
    );
    assert_eq!(
        prod["tenant_repo"], "david/algedonic-llc",
        "prod boots the company's own tenant from its repo (the flip, 2026-09-16)"
    );
    assert_eq!(play["hostname"], "playground.algedonic.dev");
    assert_eq!(
        inst[""]["source"], "prod",
        "the directory is written for prod"
    );
    // GUEST ACCESS IS PER INSTANCE (backlog 0d2d7daa, 2026-09-16), and
    // since design 2830b6b7 (2026-09-25) it says WHICH read a guest
    // gets: false | "basic" (a `visitor`) | "audit" (audit-readonly).
    // David, 2026-09-25: "boss.algedonic.dev won't support any guests.
    // Playground will support anonymous guests with the system-audit
    // policy grant." The flip (2026-09-16) set prod false here and "0"
    // in boss.yaml together; that pin stays.
    assert_eq!(
        play["guest"], "audit",
        "the public playground opts its guests into the system-audit read"
    );
    assert_eq!(
        prod["guest"], "false",
        "the operating site hands out no anonymous session (the flip)"
    );
}

#[test]
fn the_prod_render_is_byte_identical_to_the_tree() {
    let out = scratch_dir("render-instance-prod").join("out");
    let (rc, _, err) = run(&repo_root(), &["--all", out.to_str().unwrap()]);
    assert_eq!(rc, 0, "--all: {err}");
    let dir = repo_root().join(MANIFESTS);
    let rendered = yaml_names(&out.join("boss"));
    assert_eq!(
        rendered,
        yaml_names(&dir),
        "the prod render carries every manifest — instance AND pipeline — and nothing else"
    );
    for name in rendered {
        let want = std::fs::read(dir.join(&name)).unwrap();
        let got = std::fs::read(out.join("boss").join(&name)).unwrap();
        assert!(
            want == got,
            "{name}: the prod render differs from the tree — the substitutions must be the \
             identity for the source instance, or landing the renderer changes what is live"
        );
    }
    // The stream form says the same thing, file after file — with the
    // source's own parameters, read from instances.toml (the site is
    // the optional sixth; a_tenant_site_per_instance.rs).
    let prod = &instances_of(&repo_root())["prod"];
    let site = prod.get("site").cloned().unwrap_or_default();
    let (rc, stream, err) = run(
        &repo_root(),
        &[
            &prod["namespace"],
            &tenant_of(prod),
            &prod["sim"],
            &prod["hostname"],
            &prod["guest"],
            &site,
        ],
    );
    assert_eq!(rc, 0, "stream render: {err}");
    let boss_yaml = std::fs::read_to_string(dir.join("boss.yaml")).unwrap();
    assert!(
        stream.contains(&boss_yaml),
        "the stream carries boss.yaml verbatim"
    );
}

#[test]
fn the_playground_render_substitutes_the_four_parameters() {
    let out = scratch_dir("render-instance-playground").join("out");
    let (rc, _, err) = run(&repo_root(), &["--all", out.to_str().unwrap()]);
    assert_eq!(rc, 0, "--all: {err}");
    let play = out.join("boss-playground");
    let instance_set: BTreeSet<String> = roster_of(&repo_root())
        .into_iter()
        .filter(|(_, s)| s == "instance")
        .map(|(f, _)| f)
        .collect();
    assert_eq!(
        yaml_names(&play),
        instance_set,
        "the playground gets the instance set and no pipeline object"
    );
    let dir = repo_root().join(MANIFESTS);
    for name in &instance_set {
        let src = std::fs::read_to_string(dir.join(name)).unwrap();
        let got = std::fs::read_to_string(play.join(name)).unwrap();
        for (n, line) in got.lines().enumerate() {
            let t = line.trim_start();
            if t.starts_with('#') {
                continue;
            }
            assert!(
                !t.eq("namespace: boss"),
                "{name}:{}: still in namespace boss",
                n + 1
            );
            assert!(
                !line.contains(".boss.svc.cluster.local"),
                "{name}:{}: still names a prod service by DNS: {line}",
                n + 1
            );
            assert!(
                !t.starts_with("loadBalancerIP:")
                    && !t.starts_with("io.cilium/lb-ipam-ips:")
                    && !t.starts_with("metallb.universe.tf/loadBalancerIPs:"),
                "{name}:{}: a LoadBalancer IP pin survived into the playground — only one \
                 Service on the LAN can hold it: {line}",
                n + 1
            );
        }
        let src_ns = src.matches("\n  namespace: boss\n").count();
        let got_ns = got.matches("\n  namespace: boss-playground\n").count();
        assert_eq!(got_ns, src_ns, "{name}: every object moved namespace");
        let src_dns = src.matches(".boss.svc.cluster.local").count();
        let got_dns = got.matches(".boss-playground.svc.cluster.local").count();
        assert_eq!(
            got_dns, src_dns,
            "{name}: every in-cluster DNS name moved namespace"
        );
    }
    let boss_yaml = std::fs::read_to_string(play.join("boss.yaml")).unwrap();
    assert!(
        boss_yaml.contains("kind: Namespace\nmetadata:\n  name: boss-playground\n"),
        "the Namespace object is the playground's"
    );
    assert!(
        boss_yaml.contains("name: boss\n  namespace: boss-playground\n"),
        "the Deployment keeps its name inside the new namespace"
    );
    assert!(
        boss_yaml.contains("BOSS_SIM_ENABLED, value: \"true\""),
        "the brewery sim runs on the playground"
    );
    assert!(
        !boss_yaml.contains("BOSS_SIM_ENABLED, value: \"false\""),
        "the sim flag was substituted, not duplicated"
    );
    assert!(
        boss_yaml.contains("BOSS_GUEST_ACCESS, value: \"audit\""),
        "the playground's guests read as audit-readonly (guest = \"audit\")"
    );
    assert!(
        !boss_yaml.contains("BOSS_GUEST_ACCESS, value: \"0\""),
        "the guest value was substituted, not duplicated"
    );
    let play_tenant = instances_of(&repo_root())["playground"]["tenant_dir"].clone();
    assert!(
        boss_yaml.contains(&format!("BOSS_TENANT_DIR, value: /opt/boss/{play_tenant}")),
        "the tenant directory is rendered under /opt/boss as the image ships it"
    );
    assert!(
        boss_yaml.contains("io.cilium/lb-ipam-ips"),
        "the pin is commented, not erased — the record of what prod holds stays readable"
    );
    // The hostname parameter lands on the gateway's own public URL:
    // since 21c17ebc (2026-09-17) there is no TLS front — Cloudflare
    // terminates TLS at the edge and the tunnel connector proxies each
    // hostname to the instance's gateway Service in plain HTTP — so the
    // one place an instance's hostname appears is BOSS_PUBLIC_URL.
    assert!(
        boss_yaml.contains("BOSS_PUBLIC_URL, value: \"https://playground.algedonic.dev\""),
        "the gateway's public URL is the playground's hostname"
    );
    assert!(
        !boss_yaml.contains("boss.algedonic.dev"),
        "no prod hostname survives into the playground's boss.yaml"
    );
    // The chores open their packets on the playground's own jobs door.
    let chore = std::fs::read_to_string(play.join("boss-audit-integrity.yaml")).unwrap();
    assert!(chore.contains("http://boss-jobs-internal.boss-playground.svc.cluster.local:7900"));
    // A different tenant renders as a different path — the parameter
    // is honoured, not the one value the tree happens to carry today.
    let tree = fixture("other-tenant");
    let other = tree.join("examples/other/tenant.toml");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    write_file(&other, "[tenant]\nname = \"other\"\n");
    let (rc, stream, err) = run(
        &tree,
        &[
            "boss-other",
            "examples/other",
            "true",
            "other.example",
            "false",
        ],
    );
    assert_eq!(rc, 0, "{err}");
    assert!(stream.contains("BOSS_TENANT_DIR, value: /opt/boss/examples/other}"));
    assert!(
        !stream.contains("/opt/boss/tenant}"),
        "the source value was substituted away"
    );
    // guest = false renders the value the gateway reads as "no guest
    // button" (boss-gateway local_auth.rs GuestAccess::from_env_value:
    // "0" is Off) — the line the flip car put on prod.
    assert!(
        stream.contains("BOSS_GUEST_ACCESS, value: \"0\""),
        "guest = false renders BOSS_GUEST_ACCESS \"0\":\n{stream}"
    );
    // And the delivered mount of a repo-sourced instance (f4f5c387):
    // `tenant` is nowhere in the tree by design.
    let (rc, stream, err) = run(
        &tree,
        &["boss-other", "tenant", "true", "other.example", "basic"],
    );
    assert_eq!(rc, 0, "{err}");
    assert!(stream.contains("BOSS_TENANT_DIR, value: /opt/boss/tenant}"));
}

/// The machine token's host list follows the instance (backlog 2ee29275,
/// review of 54d9a23a MEDIUM-1). boss-core stamps a Service name only
/// when the process lists its namespace, so every instance manifest that
/// sends to one of its own Services by DNS carries
/// `BOSS_MACHINE_TOKEN_HOSTS` naming ITS namespace as a suffix — written
/// `.boss.svc.cluster.local` in the tree and rewritten per instance —
/// and the playground's render names the playground's namespace and
/// never prod's, so prod's token cannot be stamped onto its Services
/// and its own chores still stamp theirs.
#[test]
fn the_token_host_list_names_each_instances_own_namespace() {
    const VAR: &str = "BOSS_MACHINE_TOKEN_HOSTS";
    const PROD: &str = ".boss.svc.cluster.local";
    let dir = repo_root().join(MANIFESTS);
    let instance_set: BTreeSet<String> = roster_of(&repo_root())
        .into_iter()
        .filter(|(_, s)| s == "instance")
        .map(|(f, _)| f)
        .collect();
    let value_line = |text: &str| -> Vec<String> {
        let lines: Vec<&str> = text.lines().collect();
        lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.contains(VAR) && !l.trim_start().starts_with('#'))
            .map(|(i, l)| {
                // Either `{name: VAR, value: "…"}` on one line, or the
                // `value:` on the next.
                let src = if l.contains("value:") {
                    l
                } else {
                    lines[i + 1]
                };
                src.split("value:")
                    .nth(1)
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches('}')
                    .trim()
                    .trim_matches('"')
                    .to_string()
            })
            .collect()
    };
    let mut carriers = 0;
    for name in &instance_set {
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        let sends_to_own_service = text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .any(|l| l.contains("http://boss-") && l.contains(PROD));
        let values = value_line(&text);
        if sends_to_own_service || name == "boss.yaml" {
            assert!(
                !values.is_empty(),
                "{name} sends to its own Services by DNS (or is the stack), so it names its \
                 namespace in {VAR}"
            );
        }
        for v in &values {
            assert_eq!(v, PROD, "{name}: {VAR} names the instance's own namespace");
        }
        carriers += values.len();
    }
    assert!(carriers > 0, "the scan found no carrier at all");

    let out = scratch_dir("render-instance-token-hosts").join("out");
    let (rc, _, err) = run(&repo_root(), &["--all", out.to_str().unwrap()]);
    assert_eq!(rc, 0, "--all: {err}");
    let mut rendered = 0;
    for name in &instance_set {
        let got = std::fs::read_to_string(out.join("boss-playground").join(name)).unwrap();
        for v in value_line(&got) {
            assert_eq!(
                v, ".boss-playground.svc.cluster.local",
                "{name}: the playground lists its own namespace, never prod's"
            );
            rendered += 1;
        }
    }
    assert_eq!(rendered, carriers, "every carrier is rendered per instance");
}

#[test]
fn each_guest_answer_renders_exactly_the_value_the_gateway_reads() {
    // Design 2830b6b7 (decided 2026-09-25): ONE instance key with three
    // answers, rendered as the three BOSS_GUEST_ACCESS spellings the
    // gateway parses — never a role name, and never "1", which the
    // gateway still reads as basic only so an unedited OSS install keeps
    // working. Each answer lands on the one line, substituted for the
    // source's "0", and the line appears exactly once.
    let tree = fixture("guest-answers");
    for (answer, rendered) in [("false", "0"), ("basic", "basic"), ("audit", "audit")] {
        let (rc, stream, err) = run(
            &tree,
            &["boss-other", "tenant", "true", "other.example", answer],
        );
        assert_eq!(rc, 0, "guest {answer}: {err}");
        let lines: Vec<&str> = stream
            .lines()
            .filter(|l| l.contains("BOSS_GUEST_ACCESS"))
            .map(str::trim)
            .collect();
        assert_eq!(
            lines,
            [format!(
                "- {{name: BOSS_GUEST_ACCESS, value: \"{rendered}\"}}"
            )],
            "guest {answer} renders BOSS_GUEST_ACCESS \"{rendered}\", once"
        );
    }
    // The fact lives twice — the renderer's three spellings and the
    // gateway's parser — so every spelling the renderer can emit is one
    // the parser names (CLAUDE.md §9a). A spelling the gateway did not
    // know would boot the instance with no guest, logged but unseen.
    let parser =
        std::fs::read_to_string(repo_root().join("crates/core/boss-gateway/src/local_auth.rs"))
            .unwrap();
    let body = parser
        .split_once("pub fn from_env_value(")
        .expect("local_auth.rs defines GuestAccess::from_env_value")
        .1;
    let body = body.split_once("\n    }\n").map_or(body, |(b, _)| b);
    for rendered in ["0", "basic", "audit"] {
        assert!(
            body.contains(&format!("Some(\"{rendered}\")")),
            "the renderer emits BOSS_GUEST_ACCESS \"{rendered}\" and \
             GuestAccess::from_env_value does not name it"
        );
    }
}

#[test]
fn the_renderer_refuses_guest_true_by_name() {
    // `true` said "a guest may read" before a guest had a choice of
    // reads; since 2830b6b7 it has not said WHICH, and reading it as
    // either would decide for the instance what the design asks it to
    // declare. So it is refused, naming the value and both answers.
    let tree = fixture("guest-true");
    let toml = std::fs::read_to_string(tree.join(INSTANCES)).unwrap();
    let (head, play) = toml.split_once("[playground]").unwrap();
    let old = play
        .lines()
        .find(|l| l.trim_start().starts_with("guest ="))
        .expect("the playground declares guest")
        .to_string();
    let play = play.replacen(&format!("{old}\n"), "guest = true\n", 1);
    write_file(&tree.join(INSTANCES), &format!("{head}[playground]{play}"));
    let out = tree.join("out");
    let (rc, _, err) = run(&tree, &["--all", out.to_str().unwrap()]);
    assert_eq!(rc, REFUSED, "guest = true must refuse the render: {err}");
    assert!(
        err.contains("[playground]") && err.contains("true"),
        "the refusal names the instance and the value: {err}"
    );
    assert!(
        err.contains("\"basic\"") && err.contains("\"audit\""),
        "the refusal names both answers that replace it: {err}"
    );
    assert!(
        !out.join("boss").exists(),
        "nothing was rendered — not even the source instance"
    );
}

#[test]
fn the_oss_quickstart_offers_a_basic_guest() {
    // The newcomer path (David, 2026-09-25: "We can have the default for
    // the OSS repo be guest accounts with only basic access, whatever
    // that means for that install"). The quickstart states the answer by
    // name rather than leaning on "1" reading as basic, so what a new
    // install hands a stranger is readable in the file it runs.
    let compose =
        std::fs::read_to_string(repo_root().join("infra/oss-quickstart/docker-compose.yml"))
            .unwrap();
    let lines: Vec<&str> = compose
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && l.contains("BOSS_GUEST_ACCESS"))
        .collect();
    assert_eq!(
        lines,
        ["BOSS_GUEST_ACCESS: \"basic\""],
        "the OSS quickstart's guest is a basic visitor, declared once"
    );
}

#[test]
fn no_manifest_references_the_boss_tls_secret_or_the_lego_jobs() {
    // Let's Encrypt left the cluster (backlog 21c17ebc; design 4c565f8c,
    // decided 2026-09-16): Cloudflare terminates TLS at the edge and
    // every public hostname reaches an instance's gateway through the
    // tunnel, so the lego DNS-01 Jobs, the Caddy front and the `boss-tls`
    // Secret they existed for are gone. Measured 2026-09-17: the
    // playground was SKIPPED on every converge for want of that Secret
    // (`instances_skipped: boss-playground (secrets absent: boss-tls)`)
    // because boss-tls-front.yaml still mounted it. The converge DERIVES
    // an instance's required Secrets from its rendered manifests, so the
    // skip ends exactly when the last reference does — this pins that no
    // reference comes back.
    let dir = repo_root().join(MANIFESTS);
    for gone in ["boss-tls.yaml", "boss-tls-front.yaml"] {
        assert!(
            !dir.join(gone).exists(),
            "{MANIFESTS}/{gone} is back — Let's Encrypt left the cluster with 21c17ebc"
        );
    }
    let roster = roster_of(&repo_root());
    assert!(
        !roster
            .iter()
            .any(|(f, _)| f == "boss-tls.yaml" || f == "boss-tls-front.yaml"),
        "{ROSTER} still classifies a TLS manifest the directory no longer holds"
    );
    for name in yaml_names(&dir) {
        let text = std::fs::read_to_string(dir.join(&name)).unwrap();
        for (n, line) in text.lines().enumerate() {
            let t = line.trim_start();
            if t.starts_with('#') {
                continue;
            }
            assert!(
                !line.contains("boss-tls") && !line.contains("goacme/lego"),
                "{MANIFESTS}/{name}:{}: references the retired TLS machinery — a `boss-tls` \
                 reference makes the converge skip every instance whose namespace lacks a \
                 Secret nothing mints: {line}",
                n + 1
            );
        }
    }
}

#[test]
fn the_renderer_refuses_bad_parameters() {
    let tree = repo_root();
    let prod_tenant = tenant_of(&instances_of(&tree)["prod"]);
    let tenant = prod_tenant.as_str();
    let cases: &[(&[&str], &str)] = &[
        (
            &["prod", tenant, "false", "h.example", "basic"],
            "namespace",
        ),
        (
            &["boss-dev", tenant, "false", "h.example", "basic"],
            "namespace",
        ),
        (
            &["Boss", tenant, "false", "h.example", "basic"],
            "namespace",
        ),
        (
            &["boss_x", tenant, "false", "h.example", "basic"],
            "namespace",
        ),
        (
            &["boss-x", "../etc/passwd", "false", "h.example", "basic"],
            "tenant",
        ),
        (
            &["boss-x", "infra/cluster", "false", "h.example", "basic"],
            "tenant",
        ),
        (
            &["boss-x", "examples/nope", "false", "h.example", "basic"],
            "tenant",
        ),
        (&["boss-x", tenant, "yes", "h.example", "basic"], "sim"),
        (&["boss-x", tenant, "true", "bad host", "basic"], "hostname"),
        // The guest answer is false | basic | audit (2830b6b7): `true`
        // no longer says which read, "1" and "0" are the gateway's
        // spellings rather than the instance's answer, and a role name
        // is never an answer.
        (&["boss-x", tenant, "true", "h.example", "true"], "guest"),
        (&["boss-x", tenant, "true", "h.example", "1"], "guest"),
        (&["boss-x", tenant, "true", "h.example", "0"], "guest"),
        (&["boss-x", tenant, "true", "h.example", "Audit"], "guest"),
        (&["boss-x", tenant, "true", "h.example", "visitor"], "guest"),
        (
            &["boss-x", tenant, "true", "h.example", "audit-readonly"],
            "guest",
        ),
        (&["boss-x", tenant, "true", "h.example"], "usage"),
        (&["boss-x", tenant, "true"], "usage"),
    ];
    for (args, what) in cases {
        let (rc, out, err) = run(&tree, args);
        assert_eq!(rc, REFUSED, "{args:?} must be refused, got rc {rc}: {err}");
        assert!(
            out.is_empty(),
            "{args:?}: a refusal renders nothing, got: {out}"
        );
        assert!(
            err.to_lowercase().contains(what),
            "{args:?}: the refusal names what was wrong ({what}): {err}"
        );
    }
}

#[test]
fn the_renderer_refuses_a_manifest_the_roster_does_not_classify() {
    // A file in the directory the roster has never heard of.
    let tree = fixture("unclassified");
    write_file(
        &tree.join(MANIFESTS).join("boss-extra.yaml"),
        "kind: Service\nmetadata:\n  name: extra\n  namespace: boss\n",
    );
    let out = tree.join("out");
    let (rc, _, err) = run(&tree, &["--all", out.to_str().unwrap()]);
    assert_eq!(
        rc, REFUSED,
        "an unclassified manifest must refuse the render: {err}"
    );
    assert!(
        err.contains("boss-extra.yaml"),
        "the refusal names the file: {err}"
    );
    assert!(
        !out.exists() || yaml_names(&out.join("boss")).is_empty(),
        "nothing was rendered"
    );

    // A roster entry with no file behind it.
    let tree = fixture("phantom");
    std::fs::remove_file(tree.join(MANIFESTS).join("boss-files-gc.yaml")).unwrap();
    let (rc, _, err) = run(&tree, &["--roster"]);
    assert_eq!(rc, REFUSED, "a phantom roster entry must refuse: {err}");
    assert!(
        err.contains("boss-files-gc.yaml"),
        "the refusal names the entry: {err}"
    );

    // A file in both sets.
    let tree = fixture("both");
    let roster = std::fs::read_to_string(tree.join(ROSTER)).unwrap();
    write_file(
        &tree.join(ROSTER),
        &format!("{roster}\nboss-files-gc.yaml pipeline\n"),
    );
    let (rc, _, err) = run(&tree, &["--roster"]);
    assert_eq!(rc, REFUSED, "a manifest in both sets must refuse: {err}");
    assert!(
        err.contains("boss-files-gc.yaml"),
        "the refusal names the entry: {err}"
    );
}

#[test]
fn the_renderer_refuses_an_instance_that_does_not_say_whether_guests_may_read() {
    // A missing `guest` must not read as "guest access on": an
    // instance that inherited a guest answer by silence would hand
    // anonymous visitors the operating company's read-only view.
    let tree = fixture("no-guest");
    let toml = std::fs::read_to_string(tree.join(INSTANCES)).unwrap();
    let (head, play) = toml.split_once("[playground]").unwrap();
    let play = play.replacen("guest = \"audit\"\n", "", 1);
    assert_ne!(
        play, toml,
        "the fixture removes the playground's guest line"
    );
    write_file(&tree.join(INSTANCES), &format!("{head}[playground]{play}"));
    let out = tree.join("out");
    let (rc, _, err) = run(&tree, &["--all", out.to_str().unwrap()]);
    assert_eq!(
        rc, REFUSED,
        "an instance with no guest line must refuse: {err}"
    );
    assert!(
        err.contains("[playground]") && err.contains("guest"),
        "the refusal names the instance and the parameter: {err}"
    );
}

#[test]
fn the_renderer_refuses_a_source_value_the_files_do_not_carry() {
    // The prod entry says www while the files still say boss: every
    // other instance's hostname substitution would silently match
    // nothing. That is a wrong target answering instead of erroring.
    let tree = fixture("source-drift");
    let toml = std::fs::read_to_string(tree.join(INSTANCES)).unwrap();
    let drifted = toml.replacen("boss.algedonic.dev", "www.algedonic.dev", 1);
    assert_ne!(toml, drifted, "the fixture perturbs prod's hostname");
    write_file(&tree.join(INSTANCES), &drifted);
    let out = tree.join("out");
    let (rc, _, err) = run(&tree, &["--all", out.to_str().unwrap()]);
    assert_eq!(
        rc, REFUSED,
        "a source value absent from the files must refuse: {err}"
    );
    assert!(
        err.contains("www.algedonic.dev") && err.to_lowercase().contains("hostname"),
        "the refusal names the value and the parameter: {err}"
    );
}

// ---- the bootstrap identity (backlog abf0ce29) ------------------------------
//
// boss-operator-baseline-seed makes BOSS_BOOTSTRAP_ADMIN_EMAIL the
// instance's platform-admin, and the playground's anonymous guests read
// the roster by decision (design 2830b6b7). Until 2026-11-29 the value
// was one literal in boss.yaml that every render copied, so the public
// instance's roster was declared to hold the operator's own address. No
// assertion below prints an address: a test that names one has copied
// it into the gate log.

const BOOTSTRAP: &str = "bootstrap_admin";
/// The variables an instance manifest names its operator by.
const IDENTITY_VARS: [&str; 2] = ["BOSS_BOOTSTRAP_ADMIN_EMAIL", "BOSS_DEFAULT_USER_EMAIL"];

fn domain_of(address: &str) -> &str {
    address.split_once('@').expect("an address has a domain").1
}

/// Every non-comment line of `text` naming one of the identity variables.
fn identity_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && IDENTITY_VARS.iter().any(|v| l.contains(v)))
        .map(str::to_string)
        .collect()
}

/// The tree's instance list with `section`'s bootstrap line replaced by
/// `line` ("" removes it), written back.
fn with_bootstrap(tree: &Path, section: &str, line: &str) {
    let toml = std::fs::read_to_string(tree.join(INSTANCES)).unwrap();
    let header = format!("[{section}]\n");
    let (head, body) = toml.split_once(&header).unwrap();
    let old = body
        .lines()
        .find(|l| l.starts_with(BOOTSTRAP))
        .unwrap_or_else(|| panic!("[{section}] declares {BOOTSTRAP}"))
        .to_string();
    let body = body.replacen(&old, line, 1);
    write_file(&tree.join(INSTANCES), &format!("{head}{header}{body}"));
}

/// Render everything and expect a refusal that rendered NOTHING and
/// printed neither instance's address. Returns stderr.
fn refused_whole(tree: &Path) -> String {
    let declared: Vec<String> = instances_of(&repo_root())
        .values()
        .filter_map(|i| i.get(BOOTSTRAP).cloned())
        .collect();
    let out = tree.join("out");
    let (rc, _, err) = run(tree, &["--all", out.to_str().unwrap()]);
    assert_eq!(rc, REFUSED, "the render must be refused");
    assert!(
        !out.exists(),
        "a refusal renders nothing, not even the source"
    );
    assert!(
        declared.iter().all(|a| !err.contains(a.as_str())),
        "a refusal prints no address"
    );
    err
}

#[test]
fn each_instance_declares_its_own_bootstrap_identity() {
    let inst = instances_of(&repo_root());
    let prod = inst["prod"]
        .get(BOOTSTRAP)
        .expect("prod declares bootstrap_admin");
    let play = inst["playground"]
        .get(BOOTSTRAP)
        .expect("the playground declares bootstrap_admin");
    assert_eq!(
        domain_of(play),
        "boss.example",
        "the playground's identity is synthetic, on the reserved domain emp-audit already uses"
    );
    assert!(
        domain_of(play) != domain_of(prod),
        "the two instances do not share an identity domain"
    );

    let out = scratch_dir("render-instance-bootstrap").join("out");
    let (rc, _, err) = run(&repo_root(), &["--all", out.to_str().unwrap()]);
    assert_eq!(rc, 0, "--all: {err}");
    // boss-init's credential, the boss container's roster row, and the
    // default-user line: the same three lines in both renders, each
    // carrying its own instance's value and nothing else.
    for (ns, address) in [("boss", prod), ("boss-playground", play)] {
        let text = std::fs::read_to_string(out.join(ns).join("boss.yaml")).unwrap();
        let lines = identity_lines(&text);
        let want: Vec<String> = [
            "BOSS_BOOTSTRAP_ADMIN_EMAIL",
            "BOSS_DEFAULT_USER_EMAIL",
            "BOSS_BOOTSTRAP_ADMIN_EMAIL",
        ]
        .iter()
        .map(|v| format!("- {{name: {v}, value: {address}}}"))
        .collect();
        assert!(
            lines == want,
            "{ns}: the three identity lines carry the instance's own declared address"
        );
    }
    // No file of the playground render carries a company address, in a
    // value or in a comment.
    let company = format!("@{}", domain_of(prod));
    for name in yaml_names(&out.join("boss-playground")) {
        let text = std::fs::read_to_string(out.join("boss-playground").join(&name)).unwrap();
        for (n, line) in text.lines().enumerate() {
            assert!(
                !line.contains(&company),
                "{name}:{}: the playground render carries a company address",
                n + 1
            );
        }
    }
    // A roster that declared the address would make the baseline inject
    // nothing, and the instance would have no platform-admin (Q7).
    let roster = std::fs::read_to_string(
        repo_root()
            .join(&inst["playground"]["tenant_dir"])
            .join("seeds/employees.json"),
    )
    .unwrap();
    assert!(
        !roster
            .to_ascii_lowercase()
            .contains(&play.to_ascii_lowercase()),
        "the playground tenant's own roster does not hold the bootstrap address"
    );
}

#[test]
fn the_renderer_refuses_an_instance_without_a_bootstrap_identity() {
    // Silence must not read as "the source's": that inheritance is the
    // defect.
    for section in ["playground", "prod"] {
        let tree = fixture(&format!("no-bootstrap-{section}"));
        with_bootstrap(&tree, section, "");
        let err = refused_whole(&tree);
        assert!(
            err.contains(&format!("[{section}]")) && err.contains(BOOTSTRAP),
            "the refusal names the instance and the key: {err}"
        );
    }
}

#[test]
fn the_renderer_refuses_another_instance_a_company_address() {
    let company = domain_of(&instances_of(&repo_root())["prod"][BOOTSTRAP]).to_string();
    for (case, domain) in [
        ("exact", company.clone()),
        ("case", company.to_ascii_uppercase()),
        ("subdomain", format!("playground.{company}")),
    ] {
        let tree = fixture(&format!("company-{case}"));
        with_bootstrap(
            &tree,
            "playground",
            &format!("{BOOTSTRAP} = \"someone@{domain}\""),
        );
        let err = refused_whole(&tree);
        assert!(
            err.contains("[playground]") && err.contains("company address"),
            "{case}: the refusal names the instance and the reason: {err}"
        );
        assert!(!err.contains("someone@"), "{case}: and no address: {err}");
    }
    // Not an address at all.
    for bad in ["someone", "a b@boss.example", "a@b@boss.example", "a@host"] {
        let tree = fixture("bootstrap-shape");
        with_bootstrap(&tree, "playground", &format!("{BOOTSTRAP} = \"{bad}\""));
        let err = refused_whole(&tree);
        assert!(
            err.contains("[playground]") && err.contains(BOOTSTRAP),
            "{err}"
        );
    }
}

#[test]
fn the_renderer_refuses_a_company_address_anywhere_in_another_instances_render() {
    // A later variable, or a comment, that spells a company mailbox in a
    // file every instance renders. The substitution knows two variables;
    // this is what catches the third.
    let company = domain_of(&instances_of(&repo_root())["prod"][BOOTSTRAP]).to_string();
    for (case, line) in [
        (
            "variable",
            format!("            - {{name: X, value: someone@{company}}}"),
        ),
        ("comment", format!("# ask Someone@{company}.")),
    ] {
        let tree = fixture(&format!("company-in-{case}"));
        let file = tree.join(MANIFESTS).join("boss-files-gc.yaml");
        let text = std::fs::read_to_string(&file).unwrap();
        write_file(&file, &format!("{line}\n{text}"));
        let err = refused_whole(&tree);
        assert!(
            err.contains("boss-files-gc.yaml:1") && err.contains("company address"),
            "{case}: the refusal names the file and line: {err}"
        );
        assert!(
            !err.to_ascii_lowercase().contains("someone@"),
            "{case}: {err}"
        );
        // The stream form emits nothing before it refuses.
        let (rc, stream, err) = run(
            &tree,
            &[
                "boss-playground",
                "examples/brewery",
                "true",
                "playground.example",
                "audit",
            ],
        );
        assert_eq!(rc, REFUSED, "{case}: the stream form refuses too: {err}");
        assert!(stream.is_empty(), "{case}: and streams nothing");
    }
}

#[test]
fn the_renderer_refuses_a_source_bootstrap_identity_the_files_do_not_carry() {
    // Drifted from the files, the playground's substitution would match
    // nothing and leave the operator's address where it was.
    let tree = fixture("bootstrap-drift");
    let prod = instances_of(&tree)["prod"][BOOTSTRAP].clone();
    with_bootstrap(
        &tree,
        "prod",
        &format!("{BOOTSTRAP} = \"other@{}\"", domain_of(&prod)),
    );
    let err = refused_whole(&tree);
    assert!(
        err.contains("[prod]") && err.contains("drifted"),
        "the refusal names the source and the drift: {err}"
    );
    // ONE of the lines spelled so the substitution would miss it.
    for (case, spelled) in [
        ("quoted", format!("value: \"{prod}\"}}")),
        ("other", format!("value: x{prod}}}")),
    ] {
        let tree = fixture(&format!("bootstrap-{case}"));
        let file = tree.join(MANIFESTS).join("boss.yaml");
        let text = std::fs::read_to_string(&file).unwrap();
        let edited = text.replacen(&format!("value: {prod}}}"), &spelled, 1);
        assert!(edited != text, "{case}: the fixture perturbs one line");
        write_file(&file, &edited);
        let err = refused_whole(&tree);
        assert!(err.contains("drifted"), "{case}: {err}");
    }
}

#[test]
fn a_render_of_no_declared_instance_names_nobody() {
    // The positional form takes any `boss-<name>`. A namespace no row
    // declares gets an EMPTY identity, which boss-init refuses by name
    // (`BOSS_BOOTSTRAP_ADMIN_EMAIL must be set`), never the source's.
    let args = ["tenant", "true", "other.example", "false"];
    let (rc, stream, err) = run(&repo_root(), &[&["boss-other"][..], &args[..]].concat());
    assert_eq!(rc, 0, "{err}");
    let lines = identity_lines(&stream);
    assert_eq!(lines.len(), 3, "the three lines are all there");
    assert!(
        lines.iter().all(|l| l.ends_with("value: \"\"}")),
        "an undeclared namespace names nobody"
    );
    // A declared one gets its own row's, in this form too.
    let play = instances_of(&repo_root())["playground"][BOOTSTRAP].clone();
    let (rc, stream, err) = run(
        &repo_root(),
        &[&["boss-playground"][..], &args[..]].concat(),
    );
    assert_eq!(rc, 0, "{err}");
    assert!(
        identity_lines(&stream)
            .iter()
            .all(|l| l.ends_with(&format!("value: {play}}}"))),
        "the playground's own address"
    );
}
