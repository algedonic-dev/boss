//! The read-only ops verb `probe-front-door`
//! (`infra/gcp/probe-front-door.sh`): boss-gcp asking the company's public
//! names, from outside, the closed list `infra/gcp/front-door.json`
//! (backlog 183d241d, row A1 of design 8b43be21).
//!
//! WHY. Cloudflare Access is to come off `www` and later `boss`, and every
//! outside proof of that design is a run of this verb. So what it must
//! never do is answer clean over a door that is open, over an answer it
//! did not get, or from a road that is not the internet.
//!
//! HOW THIS IS MEASURED. The script runs for real, from a copy of the tree
//! it needs, with `getent` and `curl` stubbed on PATH. NOTHING HERE REACHES
//! A NETWORK beyond a loopback listener this file opens: the one test that
//! runs the real curl rewrites its target to that listener, and the one
//! that runs without the stubs asks a name under `.invalid`. The shipped
//! list is read, never asked. The watch rule's own `verdict_pattern` is run
//! over the script's REAL output.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/gcp/probe-front-door.sh";
const LIST: &str = "infra/gcp/front-door.json";
const WATCH: &str = "watch-probe-front-door.toml";
/// Globally routed, and never contacted: the stub reads it, nothing dials it.
const PUBLIC: &str = "104.16.0.10";

/// `getent ahostsv4 <host>`: `dns/<host>` when a test wrote one (its own
/// exit in `dns/<host>.exit`), else one public address.
const GETENT: &str = r#"#!/bin/sh
D="$(cd "$(dirname "$0")/.." && pwd)"
printf 'getent %s\n' "$*" >> "$D/argv"
if [ -e "$D/dns/$2" ]; then
    cat "$D/dns/$2"
    if [ -e "$D/dns/$2.exit" ]; then exit "$(cat "$D/dns/$2.exit")"; fi
    exit 0
fi
printf '104.16.0.10     STREAM %s\n104.16.0.10     DGRAM  \n' "$2"
"#;

/// curl as the script calls it. Each answer is the Access login redirect
/// for the host asked — query and all, as the edge sends it — unless
/// `answers/<host><path, / as _>/` overrides one of code, loc, spoke, head,
/// body or exit.
const CURL: &str = r#"#!/bin/sh
D="$(cd "$(dirname "$0")/.." && pwd)"
printf 'curl %s\n' "$*" >> "$D/argv"
env >> "$D/env"
out= head= url= addr=
while [ $# -gt 0 ]; do
    case "$1" in
        -o) out=$2; shift ;;
        -D) head=$2; shift ;;
        --resolve) addr=${2##*:}; shift ;;
        https://*) url=$1 ;;
    esac
    shift
done
rest=${url#https://}
host=${rest%%/*}
A="$D/answers/$(printf '%s' "$rest" | tr / _)"
code=302
loc="https://example-team.cloudflareaccess.com/cdn-cgi/access/login/$host?kid=k&meta=A-TOKEN"
spoke=$addr
[ ! -e "$A/code" ] || code=$(cat "$A/code")
[ ! -e "$A/loc" ] || loc=$(cat "$A/loc")
[ ! -e "$A/spoke" ] || spoke=$(cat "$A/spoke")
if [ -e "$A/exit" ]; then echo "curl: (28) stub says so" >&2; exit "$(cat "$A/exit")"; fi
if [ -e "$A/head" ]; then cat "$A/head" > "$head"; else printf 'HTTP/2 %s\r\nset-cookie: CF=A-COOKIE\r\n\r\n' "$code" > "$head"; fi
if [ -e "$A/body" ]; then cat "$A/body" > "$out"; fi
[ ! -e "$A/silent" ] || exit 0
printf '%s\n%s\n%s\n' "$code" "$spoke" "$loc"
"#;

fn needs_tools() {
    for tool in ["jq", "curl", "bash", "timeout", "awk"] {
        let ok = Command::new("sh")
            .args(["-c", &format!("command -v {tool}")])
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            ok,
            "probe_front_door_sh: no {tool} on this box — a test that cannot run must fail, never \
             pass by returning early"
        );
    }
}

fn shipped() -> Value {
    serde_json::from_str(&read(LIST)).unwrap_or_else(|e| panic!("{LIST}: {e}"))
}

fn read(rel: &str) -> String {
    let path = repo_root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

struct Door {
    dir: PathBuf,
}

impl Door {
    /// The verb as it ships, over the list as it ships, with the network
    /// stood in for. The one row that is not behind Access answers itself.
    fn new(name: &str) -> Self {
        needs_tools();
        let dir = scratch_dir(name);
        for rel in [
            SCRIPT,
            LIST,
            "infra/lib/host-check.sh",
            "infra/lib/jq.sh",
            "infra/estate/estate.toml",
        ] {
            let to = dir.join(rel);
            std::fs::create_dir_all(to.parent().expect("a parent")).expect("mkdir");
            write_file(&to, &read(rel));
        }
        for d in ["bin", "dns", "answers"] {
            std::fs::create_dir_all(dir.join(d)).expect("mkdir");
        }
        write_exec(&dir.join("bin/getent"), GETENT);
        write_exec(&dir.join("bin/curl"), CURL);
        let door = Door { dir };
        for row in shipped()["rows"].as_array().expect("rows") {
            if row["access_login"] == json!(false) {
                door.answer(row, &[("code", "200"), ("loc", ""), ("body", "{}")]);
            }
        }
        door
    }

    /// Override parts of what `row`'s question is answered with.
    fn answer(&self, row: &Value, parts: &[(&str, &str)]) {
        let key = format!(
            "{}{}",
            row["host"].as_str().expect("host"),
            row["path"].as_str().expect("path")
        )
        .replace('/', "_");
        let at = self.dir.join("answers").join(key);
        std::fs::create_dir_all(&at).expect("mkdir");
        for (k, v) in parts {
            write_file(&at.join(k), v);
        }
    }

    fn dns(&self, host: &str, answer: &str, exit: Option<i32>) {
        write_file(&self.dir.join("dns").join(host), answer);
        if let Some(n) = exit {
            write_file(
                &self.dir.join("dns").join(format!("{host}.exit")),
                &n.to_string(),
            );
        }
    }

    fn list(&self, v: &Value) {
        write_file(&self.dir.join(LIST), &v.to_string());
    }

    /// The shipped list with these rows alone, and its control: what a test
    /// of many cases asks, so each costs the rows it judges and no more.
    fn only(&self, ids: &[&str]) {
        let mut l = shipped();
        l["rows"] = ids.iter().map(|id| row(id)).collect();
        self.list(&l);
    }

    fn command(&self, path: String) -> Command {
        let mut c = Command::new("bash");
        c.arg(self.dir.join(SCRIPT))
            .env("PATH", path)
            .env_remove("BOSS_FIRST_INSTALL_AS")
            // What a credentialed caller would carry, and a road a proxy
            // would bend: none of it may reach curl.
            .env("BOSS_MACHINE_TOKEN", "A-CREDENTIAL")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("HOME", &self.dir);
        c
    }

    fn run(&self) -> Output {
        self.run_with(&[], &[])
    }

    fn run_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut c = self.command(path);
        c.args(args);
        for (k, v) in env {
            c.env(k, v);
        }
        c.output().expect("the script runs")
    }

    fn calls(&self, of: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("argv"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with(of))
            .map(str::to_string)
            .collect()
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn row(id: &str) -> Value {
    let list = shipped();
    list["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["id"] == json!(id))
        .unwrap_or_else(|| panic!("{LIST} has no row {id}"))
        .clone()
}

/// The watch's own pattern over the script's real output: the groups of
/// the last matching line, as `ops.judge` reads them.
fn verdict(out: &str) -> Option<BTreeMap<String, i64>> {
    let path = boss_testing::dispatcher_rules_dir().join(WATCH);
    let doc: toml::Value =
        toml::from_str(&std::fs::read_to_string(&path).expect("the watch")).expect("toml");
    let src = doc["rule"][0]["do"][0]["args"]["verdict_pattern"]
        .as_str()
        .expect("verdict_pattern")
        .trim_matches('"')
        .to_string();
    let re = regex::Regex::new(&src).expect("a regex");
    let caps = re.captures(out.lines().map(str::trim).rfind(|l| re.is_match(l))?)?;
    Some(
        re.capture_names()
            .flatten()
            .map(|n| (n.to_string(), caps[n].parse().expect("an integer group")))
            .collect(),
    )
}

/// Exit 1, a verdict the watch would also refuse, and the LAST line naming
/// what is wrong: that line is what the alarm carries.
fn not_clean(o: &Output, named: &str) -> String {
    let out = text(o);
    assert_eq!(o.status.code(), Some(1), "a run that is not clean: {out}");
    let v = verdict(&out).unwrap_or_else(|| panic!("no verdict: {out}"));
    assert!(
        v["wrong"] > 0 || v["unanswered"] > 0 || v["control_reported"] != 1,
        "the watch must refuse it too: {v:?}\n{out}"
    );
    let last = out.lines().last().unwrap_or_default();
    assert!(
        last.starts_with("probe-front-door: FAILED — ") && last.contains(named),
        "the last line names {named}: {last}\n{out}"
    );
    out
}

/// Exit 78 and not one name resolved or asked.
fn refused(d: &Door, o: &Output, why: &str) {
    let out = text(o);
    assert_eq!(o.status.code(), Some(78), "{why}: refused: {out}");
    assert!(d.calls("").is_empty(), "{why}: something was asked: {out}");
    assert!(verdict(&out).is_none(), "{why}: no verdict: {out}");
}

#[test]
fn the_access_on_baseline_reads_clean_and_its_control_is_reported() {
    let d = Door::new("pfd-clean");
    let o = d.run();
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let n = shipped()["rows"].as_array().expect("rows").len() as i64;
    let v = verdict(&out).expect("a verdict");
    assert_eq!(
        (
            v["rows"],
            v["wrong"],
            v["unanswered"],
            v["control_reported"]
        ),
        (n, 0, 0, 1),
        "{out}"
    );
    assert!(
        out.contains("CONTROL reported, as it must be — control-a-status-nothing-answers")
            && out.contains("answered 302, expected 418"),
        "{out}"
    );
    // Each row's line carries the address that answered, and the redirect
    // without its query; nothing of a cookie or a login token is printed.
    assert!(out.contains(&format!("302 from {PUBLIC}")), "{out}");
    assert!(
        out.contains("/cdn-cgi/access/login/www.algedonic.dev)")
            || out.contains("/cdn-cgi/access/login/www.algedonic.dev\n"),
        "{out}"
    );
    for leak in ["A-TOKEN", "A-COOKIE", "kid="] {
        assert!(!out.contains(leak), "{leak} was printed: {out}");
    }
}

/// What every question is asked WITH: the bounds, the pinned address, and
/// nothing that could carry a credential or follow a redirect.
#[test]
fn every_question_is_bounded_pinned_and_credentialless() {
    let d = Door::new("pfd-asked-with");
    let o = d.run();
    let calls = d.calls("curl ");
    let list = shipped();
    let rows = list["rows"].as_array().expect("rows");
    assert_eq!(
        calls.len(),
        rows.len() + 1,
        "each row once, and the control: {}",
        text(&o)
    );
    for (call, r) in calls.iter().zip(rows) {
        let host = r["host"].as_str().expect("host");
        let path = r["path"].as_str().expect("path");
        assert!(
            call.ends_with(&format!(" https://{host}{path}")),
            "the list's order and nothing beside it: {call}"
        );
        assert!(
            call.contains(&format!("--resolve {host}:443:{PUBLIC} ")),
            "the address judged is the address asked: {call}"
        );
    }
    for call in &calls {
        // -q first: after any other argument curl has read ~/.curlrc.
        assert!(call.starts_with("curl -q "), "{call}");
        let words: Vec<&str> = call.split(' ').collect();
        for (flag, value) in [
            ("--noproxy", "*"),
            ("--proto", "=https"),
            ("--max-redirs", "0"),
            ("--connect-timeout", "5"),
            ("--max-time", "10"),
            ("--max-filesize", "262144"),
        ] {
            assert!(
                words.windows(2).any(|w| w == [flag, value]),
                "{flag} {value} is on every call: {call}"
            );
        }
        for never in [
            "-L",
            "--location",
            "-k",
            "--insecure",
            "-u",
            "--user",
            "-n",
            "--netrc",
            "-b",
            "--cookie",
            "-H",
            "--header",
            "-d",
            "--data",
            "-X",
            "--request",
            "-x",
            "--proxy",
            "-E",
            "--cert",
            "-K",
        ] {
            assert!(!words.contains(&never), "{never} on a call: {call}");
        }
    }
    let env = std::fs::read_to_string(d.dir.join("env")).expect("curl's environment");
    let names: BTreeSet<&str> = env
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .collect();
    for leaked in ["BOSS_MACHINE_TOKEN", "HTTPS_PROXY", "HOME"] {
        assert!(!names.contains(leaked), "{leaked} reached curl: {names:?}");
    }
}

/// The answers an open door gives, each reported as wrong and each alarmed.
#[test]
fn an_answer_that_is_not_accesss_own_login_is_wrong() {
    let home = row("boss-home");
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "the application's shell",
            &[
                ("code", "200"),
                ("loc", ""),
                ("body", "<div id=\"app\"></div>"),
            ],
        ),
        (
            "the application's refusal",
            &[
                ("code", "401"),
                ("loc", ""),
                ("body", "authentication required"),
            ],
        ),
        ("a 404", &[("code", "404"), ("loc", "")]),
        (
            "the application's own sign-in redirect",
            &[("loc", "https://boss.algedonic.dev/login?next=/")],
        ),
        ("a redirect to nowhere", &[("loc", "")]),
        (
            "Access's login for another host",
            &[(
                "loc",
                "https://t.cloudflareaccess.com/cdn-cgi/access/login/www.algedonic.dev?kid=k",
            )],
        ),
        (
            "a lookalike of Access",
            &[(
                "loc",
                "https://t.cloudflareaccess.com.example/cdn-cgi/access/login/boss.algedonic.dev",
            )],
        ),
        (
            "Access over plain http",
            &[(
                "loc",
                "http://t.cloudflareaccess.com/cdn-cgi/access/login/boss.algedonic.dev",
            )],
        ),
        (
            "a login hidden in another address's query",
            &[(
                "loc",
                "https://example.test/?u=https://t.cloudflareaccess.com/cdn-cgi/access/login/boss.algedonic.dev",
            )],
        ),
        (
            "Access's redirect carrying the application's text",
            &[("body", "line one\n{\"total\": 3}\n")],
        ),
        (
            "a body that cannot be searched",
            &[("head", "HTTP/2 302\r\nContent-Encoding: br\r\n\r\n")],
        ),
    ];
    for (what, parts) in cases {
        let d = Door::new("pfd-wrong");
        d.only(&["boss-home", "dev-home"]);
        d.answer(&home, parts);
        let out = not_clean(&d.run(), "boss-home");
        let v = verdict(&out).expect("a verdict");
        assert_eq!(
            (v["wrong"], v["unanswered"], v["control_reported"]),
            (1, 0, 1),
            "{what}: one row wrong, the rest and the control as they were: {out}"
        );
        assert!(out.contains("WRONG — boss-home GET "), "{what}: {out}");
    }
}

/// The one row an application answers: Access's login in its place, or
/// anything but its status, is wrong.
#[test]
fn the_row_with_no_access_application_must_answer_itself() {
    for parts in [
        &[
            ("code", "302"),
            (
                "loc",
                "https://t.cloudflareaccess.com/cdn-cgi/access/login/id.algedonic.dev",
            ),
        ][..],
        &[
            ("code", "200"),
            ("loc", ""),
            ("body", "<a href=https://t.cloudflareaccess.com/>"),
        ][..],
        &[("code", "530"), ("loc", "")][..],
    ] {
        let d = Door::new("pfd-id");
        d.answer(&row("id-discovery"), parts);
        not_clean(&d.run(), "id-discovery");
    }
}

#[test]
fn no_answer_is_never_a_clean_one() {
    let r = row("www-jobs");
    for (what, parts) in [
        ("curl failed", &[("exit", "28")][..]),
        ("curl said nothing", &[("silent", "1")][..]),
        ("no HTTP status", &[("code", "000")][..]),
        ("another address answered", &[("spoke", "104.16.0.99")][..]),
        ("no headers", &[("head", "")][..]),
    ] {
        let d = Door::new("pfd-silent");
        d.answer(&r, parts);
        let out = not_clean(&d.run(), "www-jobs (no answer)");
        let v = verdict(&out).expect("a verdict");
        assert_eq!((v["wrong"], v["unanswered"]), (0, 1), "{what}: {out}");
    }
    // The name itself: not resolved, resolved to nothing, and a failure
    // that still printed an address.
    for (what, answer, exit) in [
        ("not resolved", "", Some(2)),
        ("resolved to nothing", "", None),
        (
            "failed after an answer",
            "104.16.0.10 STREAM x\n",
            Some(124),
        ),
    ] {
        let d = Door::new("pfd-dns");
        d.dns("dev.algedonic.dev", answer, exit);
        let out = not_clean(&d.run(), "dev-home (no answer)");
        assert!(
            !d.calls("curl ")
                .iter()
                .any(|c| c.contains("dev.algedonic.dev")),
            "{what}: nothing sent: {out}"
        );
    }
}

/// A LAN or WireGuard road answers as if from outside; so a name with ANY
/// address that is not public is not asked at all.
#[test]
fn an_address_that_is_not_public_is_refused_unsent() {
    for private in [
        "10.20.0.99",
        "10.99.0.7",
        "127.0.0.1",
        "0.0.0.0",
        "100.64.0.1",
        "100.127.255.254",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.1",
        "192.0.0.8",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.255.1",
        "198.51.100.7",
        "203.0.113.9",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "256.1.1.1",
        "010.1.1.1",
        "fe80::1",
        "::ffff:104.16.0.10",
        "nonsense",
        // A public address first does not excuse the one after it.
        "104.16.0.10 STREAM dev\n10.20.0.99",
    ] {
        let d = Door::new("pfd-private");
        d.only(&["dev-home", "www-home"]);
        d.dns(
            "dev.algedonic.dev",
            &format!("{private} STREAM dev\n"),
            None,
        );
        let out = not_clean(&d.run(), "dev-home (no answer)");
        assert!(
            out.contains("which is not a public address"),
            "{private}: {out}"
        );
        assert!(
            !d.calls("curl ")
                .iter()
                .any(|c| c.contains("dev.algedonic.dev")),
            "{private}: nothing sent"
        );
    }
    // The neighbours of each refused range are the internet's.
    for public in [
        "9.255.255.255",
        "11.0.0.1",
        "100.63.255.255",
        "100.128.0.1",
        "169.253.0.1",
        "172.15.255.255",
        "172.32.0.1",
        "192.0.1.1",
        "192.167.255.255",
        "198.17.255.255",
        "198.20.0.1",
        "198.51.99.1",
        "203.0.112.1",
        "223.255.255.254",
    ] {
        let d = Door::new("pfd-public");
        d.only(&["dev-home"]);
        d.dns("dev.algedonic.dev", &format!("{public} STREAM dev\n"), None);
        let o = d.run();
        assert!(o.status.success(), "{public}: {}", text(&o));
        assert!(text(&o).contains(&format!("302 from {public}")));
    }
}

/// The control is judged by the judge it controls: passed, unanswered, or
/// reported for some other reason, the run is not clean.
#[test]
fn a_control_that_is_not_reported_fails_the_run() {
    let control = shipped()["control"].clone();
    for (what, parts, said) in [
        ("passed", &[("code", "418")][..], "CONTROL MISSED"),
        (
            "wrong for another reason",
            &[("code", "418"), ("loc", "https://example.test/")][..],
            "CONTROL NOT PROVEN",
        ),
        ("not answered", &[("exit", "28")][..], "CONTROL NOT PROVEN"),
    ] {
        let d = Door::new("pfd-control");
        d.answer(&control, parts);
        let out = not_clean(&d.run(), "the control was not reported as a wrong answer");
        assert!(out.contains(said), "{what}: {out}");
        assert_eq!(
            verdict(&out).expect("a verdict")["control_reported"],
            0,
            "{what}: {out}"
        );
    }
}

/// The run's own budget ends before the runner's kill, so a slow front
/// door still leaves a verdict. bash counts SECONDS from the environment's.
#[test]
fn a_run_out_of_time_says_which_rows_it_did_not_ask() {
    let d = Door::new("pfd-budget");
    let o = d.run_with(&[], &[("SECONDS", "240")]);
    let out = not_clean(&o, "www-home (no answer)");
    let v = verdict(&out).expect("a verdict");
    assert_eq!((v["unanswered"], v["control_reported"]), (v["rows"], 0));
    assert!(
        out.contains("not asked: the run's 240s were spent"),
        "{out}"
    );
    assert!(d.calls("").is_empty(), "nothing was asked: {out}");
}

#[test]
fn a_list_that_is_not_the_closed_shape_is_refused_whole() {
    type Edit = fn(&mut Value);
    let edits: &[(&str, Edit)] = &[
        ("a POST", |l| l["rows"][0]["method"] = json!("POST")),
        ("a query", |l| l["rows"][0]["path"] = json!("/a?b=c")),
        ("a path of another host", |l| {
            l["rows"][0]["path"] = json!("@example.test/")
        }),
        ("a line break", |l| l["rows"][0]["path"] = json!("/a\n/b")),
        ("a host with a port", |l| {
            l["rows"][0]["host"] = json!("www.algedonic.dev:22")
        }),
        ("an address for a host", |l| {
            l["rows"][0]["host"] = json!("localhost")
        }),
        ("a header", |l| l["rows"][0]["header"] = json!("x: y")),
        ("a missing expectation", |l| {
            l["rows"][0].as_object_mut().expect("row").remove("absent");
        }),
        ("nothing that must be absent", |l| {
            l["rows"][0]["absent"] = json!([])
        }),
        ("a text of two lines", |l| {
            l["rows"][0]["absent"] = json!(["abcd\nefgh"])
        }),
        ("a redirect that need not be Access's", |l| {
            l["rows"][0]["access_login"] = json!(false)
        }),
        ("another redirect", |l| l["rows"][0]["status"] = json!(301)),
        ("a 200 that claims Access's login", |l| {
            l["rows"][0]["status"] = json!(200)
        }),
        ("a status that is text", |l| {
            l["rows"][0]["status"] = json!("302")
        }),
        ("two rows of one id", |l| {
            l["rows"][1]["id"] = l["rows"][0]["id"].clone()
        }),
        ("no rows", |l| l["rows"] = json!([])),
        ("no control", |l| {
            l.as_object_mut().expect("list").remove("control");
        }),
        ("another key", |l| l["also"] = json!(1)),
    ];
    for (what, edit) in edits {
        let d = Door::new("pfd-list");
        let mut l = shipped();
        edit(&mut l);
        d.list(&l);
        refused(&d, &d.run(), what);
    }
    for (what, body) in [("empty", ""), ("blank", " \n"), ("not JSON", "{")] {
        let d = Door::new("pfd-list-text");
        write_file(&d.dir.join(LIST), body);
        refused(&d, &d.run(), what);
    }
}

#[test]
fn it_takes_nothing() {
    let d = Door::new("pfd-args");
    for args in [&["--for-real"][..], &["www.algedonic.dev"], &[""]] {
        refused(&d, &d.run_with(args, &[]), "an argument");
    }
}

/// Run where `curl` and `getent` are the machine's own, on a machine that
/// does not hold boss-gcp's address: refused before a name is resolved,
/// because a pod on the LAN is not the outside — and refused the same when
/// the host check's own overrides, an install's, are in the environment.
/// The list asked here names only `.invalid`, and the stubbed getent does
/// not resolve it, so a guard that failed would still reach nobody.
#[test]
fn a_machine_that_is_not_boss_gcp_asks_nothing() {
    let d = Door::new("pfd-elsewhere");
    let mut l = shipped();
    let mut one = l["rows"][0].clone();
    one["host"] = json!("front-door.invalid");
    l["rows"] = json!([one]);
    l["control"]["host"] = json!("front-door.invalid");
    d.list(&l);
    // The real curl is never handed an address: no name, nothing dialled.
    d.dns("front-door.invalid", "", Some(2));
    // An estate that declares, as boss-gcp, every address this machine holds.
    let held = Command::new("bash")
        .args(["-c", r#". "$1"; host_addresses_held"#, "held"])
        .arg(d.dir.join("infra/lib/host-check.sh"))
        .output()
        .expect("this machine's addresses");
    let estate = d.dir.join("estate-of-this-machine.toml");
    let mut declared = String::new();
    for a in String::from_utf8_lossy(&held.stdout).lines() {
        declared.push_str(&format!("[[node]]\nid = \"boss-gcp\"\naddress = \"{a}\"\n"));
    }
    assert!(
        !declared.is_empty(),
        "this machine holds no address to declare"
    );
    write_file(&estate, &declared);
    let estate = estate.display().to_string();
    let overrides = [
        ("BOSS_FIRST_INSTALL_AS", "boss-gcp"),
        ("BOSS_HOST_CHECK_ESTATE", estate.as_str()),
    ];
    for dead in ["bin/curl", "bin/getent"] {
        // ONE real command is enough: either of them reaches a network.
        let away = d.dir.join(format!("{dead}.away"));
        std::fs::rename(d.dir.join(dead), &away).expect("move the stub away");
        for env in [&[][..], &overrides[..1], &overrides[1..]] {
            let o = d.run_with(&[], env);
            refused(&d, &o, dead);
            assert!(
                text(&o).contains("this machine is not the estate's boss-gcp"),
                "{env:?}: {}",
                text(&o)
            );
        }
        std::fs::rename(&away, d.dir.join(dead)).expect("put it back");
    }
}

/// The REAL curl, pointed at a loopback listener by a wrapper that rewrites
/// only where it connects: a redirect is read and not followed, a body past
/// the bound is no answer — of declared length or not — and a slow one
/// stops at the bound the argv states.
#[test]
fn the_real_curl_follows_nothing_and_stops_at_the_size_bound() {
    let d = Door::new("pfd-real-curl");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("an address").port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { break };
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.split(' ').nth(1).unwrap_or("").to_string();
            log.lock().expect("log").push(req);
            let big = "x".repeat(300 * 1024);
            let answer = match path.as_str() {
                "/declared" => format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{big}",
                    big.len()
                ),
                "/undeclared" => format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{big}"),
                "/followed" => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_string(),
                _ => format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/followed\r\nContent-Length: 0\r\n\r\n"
                ),
            };
            let _ = s.write_all(answer.as_bytes());
        }
    });
    // Everything else on the argv is the script's own.
    write_exec(
        &d.dir.join("bin/curl"),
        &format!(
            r#"#!/bin/bash
# The pinned address is what the script must believe answered.
args=() addr=
real=$(PATH="${{PATH#*:}}" command -v curl)
while [ $# -gt 0 ]; do
    case "$1" in
        --proto) shift ;;
        --resolve) addr=${{2##*:}}; shift ;;
        https://*) p=${{1#https://}}; args+=("http://127.0.0.1:{port}/${{p#*/}}") ;;
        # Any other spelling of an address would leave this machine.
        *algedonic* | *://*) exit 97 ;;
        *) args+=("$1") ;;
    esac
    shift
done
case " ${{args[*]}} " in *" http://127.0.0.1:{port}/"*) ;; *) exit 97 ;; esac
said=$("$real" "${{args[@]}}"; echo "rc $?")
rc=${{said##*rc }}
[ "$rc" -eq 0 ] || exit "$rc"
{{ IFS= read -r code; IFS= read -r _; IFS= read -r loc; }} <<< "$said"
printf '%s\n%s\n%s\n' "$code" "$addr" "$loc"
"#
        ),
    );
    let mut l = shipped();
    let base = row("id-discovery");
    let ask = |id: &str, path: &str, status: u16, login: bool| {
        let mut r = base.clone();
        r["id"] = json!(id);
        r["path"] = json!(path);
        r["status"] = json!(status);
        r["access_login"] = json!(login);
        r
    };
    l["rows"] = json!([
        ask("redirected", "/redirected", 302, true),
        ask("declared", "/declared", 200, false),
        ask("undeclared", "/undeclared", 200, false),
        ask("followed", "/followed", 200, false),
    ]);
    d.list(&l);
    let out = not_clean(&d.run(), "redirected");
    assert!(
        out.contains(
            "WRONG — redirected GET id.algedonic.dev/redirected: the redirect is not Access's login"
        ),
        "the redirect was read, not followed: {out}"
    );
    for big in ["declared", "undeclared"] {
        assert!(
            out.contains(&format!("UNANSWERED — {big} GET ")),
            "{big}: {out}"
        );
    }
    assert!(out.contains("ok — followed GET "), "{out}");
    assert!(out.contains("CONTROL reported"), "{out}");
    let seen = seen.lock().expect("log");
    assert_eq!(
        seen.iter()
            .filter(|r| r.starts_with("GET /followed "))
            .count(),
        1,
        "only the row that asks it: {seen:?}"
    );
    for r in seen.iter() {
        let lower = r.to_ascii_lowercase();
        for h in ["authorization:", "cookie:", "x-boss-", "cf-access-"] {
            assert!(!lower.contains(h), "{h} was sent: {r}");
        }
    }
}

// ---- the shipped list, held to what it describes --------------------------

/// Every name the zone declares as a door is asked about, every asked name
/// is one the zone declares, and each expects what access.toml puts in
/// front of it: Access's login where an allow policy stands, its own answer
/// where no application does. The one application that is bypass by
/// declaration has no closed answer to expect and is not asked.
#[test]
fn the_list_is_the_access_on_baseline_of_the_declared_doors() {
    let zone: toml::Value =
        toml::from_str(&read("infra/cluster/dns/algedonic.dev.toml")).expect("the zone");
    let doors: BTreeSet<String> = zone["record"]
        .as_array()
        .expect("records")
        .iter()
        .filter(|r| {
            r["type"].as_str() == Some("CNAME")
                && r["target"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("tunnel:"))
        })
        .map(|r| r["name"].as_str().expect("name").to_string())
        .collect();
    let access: toml::Value =
        toml::from_str(&read("infra/cluster/dns/access.toml")).expect("access.toml");
    let (mut allowed, mut bypassed) = (BTreeSet::new(), BTreeSet::new());
    for app in access["application"].as_array().expect("applications") {
        let domain = app["domain"].as_str().expect("domain").to_string();
        if app["policy"]
            .as_array()
            .expect("policies")
            .iter()
            .any(|p| p["decision"].as_str() == Some("allow"))
        {
            allowed.insert(domain);
        } else {
            bypassed.insert(domain);
        }
    }
    let list = shipped();
    let rows = list["rows"].as_array().expect("rows");
    let asked: BTreeSet<String> = rows
        .iter()
        .map(|r| r["host"].as_str().expect("host").to_string())
        .collect();
    assert_eq!(asked, doors, "the doors the zone declares, and no other");
    for r in rows {
        let host = r["host"].as_str().expect("host");
        assert_eq!(
            r["access_login"],
            json!(allowed.contains(host)),
            "{}: what access.toml declares in front of {host}",
            r["id"]
        );
        let at = format!("{host}{}", r["path"].as_str().expect("path"));
        for b in &bypassed {
            assert!(!at.starts_with(b.as_str()), "{at} is bypass by declaration");
        }
    }
    for h in &allowed {
        assert!(asked.contains(h), "{h} has an application and no row");
    }
    // The paths row A2 is proven on are already asked of `www`.
    for path in [
        "/",
        "/login",
        "/api/jobs",
        "/api/auth/me",
        "/break-glass",
        "/api/gateway/perf",
    ] {
        assert!(
            rows.iter()
                .any(|r| r["host"] == json!("www.algedonic.dev") && r["path"] == json!(path)),
            "www{path}"
        );
    }
}

/// The text a row says must be absent is text the application SENDS: a mark
/// nothing carries can never be found, and reads as an absence.
#[test]
fn the_text_that_must_be_absent_is_text_the_application_sends() {
    for (mark, source) in [
        ("id=\"app\"", "apps/web/index.html"),
        (
            "authentication required",
            "crates/core/boss-gateway/src/proxy.rs",
        ),
    ] {
        assert!(read(source).contains(mark), "{mark} left {source}");
        let list = shipped();
        for r in list["rows"].as_array().expect("rows") {
            let host = r["host"].as_str().expect("host");
            if host.starts_with("www.")
                || host.starts_with("boss.")
                || host.starts_with("playground.")
            {
                assert!(
                    r["absent"]
                        .as_array()
                        .expect("absent")
                        .contains(&json!(mark)),
                    "{}: {mark}",
                    r["id"]
                );
            }
        }
    }
}

/// The control differs from a real row in its status and in nothing else
/// the judge reads, so what the run reports is exactly the one wrong
/// expectation.
#[test]
fn the_control_is_a_real_row_with_one_expectation_wrong() {
    let list = shipped();
    let c = &list["control"];
    let twin = row("www-home");
    for k in ["host", "method", "path", "access_login", "absent"] {
        assert_eq!(c[k], twin[k], "{k}");
    }
    assert_ne!(c["status"], twin["status"]);
    assert_eq!(c["status"], json!(418));
}

/// The verb reads, takes nothing, runs on boss-gcp alone, and is given
/// longer than the run's own budget plus the longest last row.
#[test]
fn the_verb_is_read_only_argument_free_and_boss_gcps() {
    let v: Value =
        serde_json::from_str(&read("infra/ops/verbs/probe-front-door.json")).expect("the verb");
    let about = v["about"].as_str().expect("about");
    assert!(
        about.starts_with("READ-ONLY") && !about.contains("MUTATING"),
        "{about}"
    );
    assert_eq!(v["hosts"], json!(["boss-gcp"]));
    assert_eq!(v["argv"], json!([SCRIPT]));
    assert_eq!(v["params"], json!([]));
    for k in ["requires_approval", "plan_verb", "approvers", "effect"] {
        assert!(v.get(k).is_none(), "{k}");
    }
    let script = read(SCRIPT);
    let bound = |name: &str| -> i64 {
        script
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name}=")))
            .unwrap_or_else(|| panic!("{name} left the script"))
            .parse()
            .expect("seconds")
    };
    // resolve's bound and its kill, then the answer's and its kill.
    let last = (bound("CONNECT_S") + 2) + (bound("ANSWER_S") + 3 + 2);
    assert!(
        v["timeout"].as_i64().expect("timeout") > bound("BUDGET_S") + last,
        "the runner would kill the run before its verdict"
    );
}
