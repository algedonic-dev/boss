//! `rebuild-a-damaged-index.sh`, the road from the forge to the repair of ONE
//! damaged index of the live database (backlog 8eb77136, design 61132475,
//! car 2; David, 2026-12-25: yes). What the plan and the rebuild do to a real
//! Postgres is boss-jobs' `a_damaged_index_is_rebuilt_once.rs`; here a stub
//! `kubectl` runs the script's real in-pod program against a stand-in for
//! `index-rebuild.py` and for the jobs API. Nothing here reaches a cluster.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

const TOKEN: &str = "fixture-machine-token-5b1c";
const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const INDEX: &str = "public.event_outbox_pkey";

/// The two calls the script may make, and no other: the disk of postgres-0,
/// and the program in deploy/boss, both in namespace boss.
const KUBECTL: &str = r##"#!/usr/bin/env bash
S="${KSTATE:?}"
printf '%s\n' "$*" >> "$S/calls"
case "$*" in
    "-n boss exec postgres-0 -c postgres -- sh -c df "*) cat "$S/disk" ;;
    "-n boss exec deploy/boss -c boss -- sh -c "*)
        shift 7
        exec env -u http_proxy -u HTTP_PROXY -u BOSS_MACHINE_TOKEN_HOSTS \
            PATH="$S/bin:$PATH" BOSS_MACHINE_TOKEN_DIR="$S/token" "$@" ;;
    *) echo "stub: unmodelled call: $*" >&2; exit 1 ;;
esac
"##;

const CURL: &str = r##"#!/usr/bin/env bash
S="${KSTATE:?}"
printf '%s\n' "$*" >> "$S/curl-argv"
while [ $# -gt 0 ]; do
    case "$1" in
        -o) printf '{"data":["the recorded backups"]}' > "$2"; shift 2 ;;
        -H) case "$2" in @*) cat "${2#@}" >> "$S/headers" ;; *) printf '%s\n' "$2" >> "$S/headers" ;; esac; shift 2 ;;
        -w|--max-time) shift 2 ;;
        *) shift ;;
    esac
done
cat "$S/code"
"##;

/// Says what it was given, then answers as the fixture says.
const PROGRAM: &str = r##"
import os, pathlib, sys
state = pathlib.Path(os.environ["KSTATE"])
(state / "given").write_text(" ".join(sys.argv[1:]) + "\n" + sys.stdin.read())
sys.stdout.write((state / "out").read_text())
sys.stderr.write((state / "err").read_text())
sys.exit(int((state / "exit").read_text()))
"##;

struct Fixture {
    state: PathBuf,
}

impl Fixture {
    fn new(case: &str) -> Self {
        let state = scratch_dir(&format!("rebuild-a-damaged-index-{case}"));
        for dir in ["bin", "token", "pod"] {
            std::fs::create_dir_all(state.join(dir)).unwrap();
        }
        let f = Fixture { state };
        write_exec(&f.state.join("kubectl"), KUBECTL);
        write_exec(&f.state.join("bin/curl"), CURL);
        f.set("token/current", &format!("{TOKEN}\n"));
        f.set("pod/index-rebuild.py", PROGRAM);
        f.set("code", "200");
        f.set(
            "disk",
            "/dev/longhorn/pvc 205375464 100000000 97000000 51% /var/lib/postgresql/data\n1798140191\n",
        );
        f.answers(0, "", "");
        f
    }

    fn set(&self, name: &str, text: &str) {
        write_file(&self.state.join(name), text);
    }

    fn answers(&self, exit: i32, out: &str, err: &str) {
        self.set("exit", &exit.to_string());
        self.set("out", out);
        self.set("err", err);
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.state.join(name)).unwrap_or_default()
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new("bash")
            .arg(repo_root().join("infra/forge/rebuild-a-damaged-index.sh"))
            .args(args)
            .env("BOSS_KUBECTL", self.state.join("kubectl"))
            .env("KSTATE", &self.state)
            .env("BOSS_INDEX_REBUILD_POD_LIB", repo_root().join("infra/lib"))
            .env("BOSS_INDEX_REBUILD_POD_DIR", self.state.join("pod"))
            .env_remove("BOSS_CLUSTER_TREE")
            .output()
            .expect("the script runs");
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (
            out.status.code().unwrap_or(-1),
            text(&out.stdout),
            text(&out.stderr),
        )
    }
}

fn verb(name: &str) -> Value {
    let path = repo_root().join(format!("infra/ops/verbs/{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// How many lines the runner would take for the effect, by its own engine.
fn effects(out: &str) -> usize {
    let re = verb("rebuild-a-damaged-index")["effect"]
        .as_str()
        .unwrap()
        .to_string();
    let judged = Command::new("jq")
        .args(["-rn", "--arg", "p", out, "--arg", "re", &re])
        .arg(r#"[$p | split("\n")[] | select(test($re))] | length"#)
        .output()
        .expect("jq runs");
    String::from_utf8_lossy(&judged.stdout)
        .trim()
        .parse()
        .unwrap()
}

/// The runner hashes a plan's stdout, so it is the program's, byte for byte.
#[test]
fn a_plan_is_handed_through_as_it_was_rendered() {
    let f = Fixture::new("plan");
    f.answers(0, "plan: x\nthe act\n", "plan-sha256: abc\n");
    let (rc, out, err) = f.run(&["--plan", INDEX]);
    assert_eq!((rc, out.as_str()), (0, "plan: x\nthe act\n"), "{err}");
    assert!(err.contains("plan-sha256: abc\n"), "{err}");
    assert_eq!(
        f.read("given"),
        format!(
            "--plan {INDEX} --free-bytes 99328000000 --server-start 1798140191 --seconds 400\n\
             {{\"data\":[\"the recorded backups\"]}}"
        )
    );
    // It asks as an auditor, with the pod's own token in no argv and no output.
    let headers = f.read("headers");
    assert!(
        headers.contains(r#""id":"automation:ops-runner","role":"audit-readonly""#),
        "{headers}"
    );
    assert!(headers.contains(TOKEN), "the machine token went with it");
    for text in [out, err, f.read("calls"), f.read("curl-argv")] {
        assert!(!text.contains(TOKEN), "the token is in {text}");
    }

    f.answers(
        78,
        "",
        "index-rebuild: REFUSED: public.t_n passes the check\n",
    );
    let (rc, out, err) = f.run(&["--plan", INDEX]);
    assert_eq!((rc, out.as_str()), (78, ""));
    assert!(err.contains("passes the check"), "{err}");
}

/// Only the program's own read-back of this index is success.
#[test]
fn only_a_read_back_of_this_index_prints_the_effect() {
    let f = Fixture::new("act");
    f.answers(
        0,
        &format!("plan: x\n\nrebuilt: y\nread-back passed: {INDEX}\n"),
        "",
    );
    let (rc, out, err) = f.run(&[INDEX, HASH]);
    assert_eq!((rc, effects(&out)), (0, 1), "{out}{err}");
    assert!(
        out.starts_with("plan: x\n"),
        "the signed plan is on the record: {out}"
    );
    assert!(
        f.read("given")
            .starts_with(&format!("{INDEX} {HASH} --free-bytes "))
    );

    for (exit, said, becomes) in [
        (78, "", 78),
        (1, "plan: x\n", 1),
        (137, "plan: x\n", 1),
        (0, "plan: x\n", 1),
        (0, "read-back passed: public.another\n", 1),
        (1, "read-back passed: public.event_outbox_pkey\n", 1),
    ] {
        f.answers(exit, said, "index-rebuild: what stands\n");
        let (rc, out, err) = f.run(&[INDEX, HASH]);
        assert_eq!(
            (rc, effects(&out)),
            (becomes, 0),
            "{exit} {said:?}: {out}{err}"
        );
        assert!(err.contains("index-rebuild: what stands"), "{err}");
        assert_eq!(err.contains("NOT proven"), becomes == 1, "{err}");
    }
}

#[test]
fn a_name_or_hash_out_of_shape_never_leaves_the_forge() {
    let f = Fixture::new("shape");
    for args in [
        vec![],
        vec!["--plan"],
        vec!["--plan", "event_outbox_pkey"],
        vec!["--plan", "public.a;b"],
        vec!["--plan", "public.a b"],
        vec!["--plan", "public.a\nb.c"],
        vec!["--plan", "public.A"],
        vec!["--plan", INDEX, "--old-seconds=9999"],
        vec![INDEX],
        vec![INDEX, "abc"],
        vec![INDEX, HASH, "more"],
    ] {
        let (rc, out, err) = f.run(&args);
        assert_eq!((rc, out.as_str()), (78, ""), "{args:?}: {err}");
        assert!(err.contains("REFUSED"), "{err}");
    }
    assert_eq!(f.read("calls"), "", "nothing was asked of the cluster");
}

/// No plan is made of a fact nobody could read.
#[test]
fn what_could_not_be_read_is_no_plan() {
    let f = Fixture::new("unread");
    f.answers(0, "plan: x\n", "");
    let disk = f.read("disk");
    for bad in ["", "df: no such file\n", "/dev/x 1 1 97000000 51% /data\n"] {
        f.set("disk", bad);
        let (rc, out, err) = f.run(&["--plan", INDEX]);
        assert_eq!((rc, out.as_str()), (1, ""), "{bad:?}");
        assert!(err.contains("CANNOT ANSWER"), "{err}");
    }
    f.set("disk", &disk);
    f.set("code", "503");
    let (rc, out, err) = f.run(&["--plan", INDEX]);
    assert_eq!((rc, out.as_str()), (1, ""));
    assert!(
        err.contains("the recorded backups could not be read (HTTP 503)"),
        "{err}"
    );
    assert_eq!(f.read("given"), "", "the program never ran");
    f.set("code", "200");
    std::fs::remove_file(f.state.join("pod/index-rebuild.py")).unwrap();
    let (rc, _, err) = f.run(&["--plan", INDEX]);
    assert!(rc == 1 && err.contains("this build has no "), "{err}");
}

/// Each limit is inside the one around it: the program's own, `timeout`'s in
/// the pod with its minute to report, the verb's; a plan is rendered again
/// inside the ten minutes an approval lasts; and all of it is half an hour.
#[test]
fn every_limit_is_inside_the_one_around_it() {
    let read = |path: &str| std::fs::read_to_string(repo_root().join(path)).unwrap();
    let script = read("infra/forge/rebuild-a-damaged-index.sh");
    let number = |text: &str, key: &str| -> u64 {
        let rest = text.split(key).nth(1).unwrap_or_else(|| panic!("no {key}"));
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().unwrap()
    };
    let of = |name: &str| verb(name)["timeout"].as_u64().unwrap();
    let plan = of("plan-a-damaged-index-rebuild");
    let act = of("rebuild-a-damaged-index");
    for (own, kill, whole) in [
        ("PLAN_S=", "PLAN_KILL_S=", plan),
        ("ACT_S=", "ACT_KILL_S=", act),
    ] {
        assert!(number(&script, own) < number(&script, kill), "{own}");
        assert!(number(&script, kill) + 60 < whole, "{kill}");
    }
    assert!(script.contains("timeout -k 60 "));
    assert!(plan < number(&read("infra/ops/ops-runner.sh"), "\nAPPROVAL_TTL_S="));
    assert_eq!(act, 1800);
}
