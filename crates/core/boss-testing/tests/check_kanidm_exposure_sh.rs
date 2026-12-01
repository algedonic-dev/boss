//! The read-only ops verb `check-kanidm-exposure`
//! (`infra/gcp/check-kanidm-exposure.sh`): what can be known of the
//! identity provider with no credential, over the closed list
//! `infra/gcp/kanidm-exposure.json` (backlog 310872af, row B4 of design
//! 8b43be21).
//!
//! WHY. `boss` opens on this report, so what it must never do is call a
//! fact nobody can read a pass, call a redirect refused that it could not
//! tell from an accepted one, or print what it read on the way.
//!
//! HOW THIS IS MEASURED. The script runs for real, from a copy of the tree
//! it needs, over a backup directory of the test's own, with `curl`
//! stubbed on PATH. NOTHING HERE REACHES A NETWORK: the one test that
//! takes the stub away asks a name under `.invalid`, and asserts a refusal
//! before anything is asked.

use boss_testing::{repo_root, scratch_dir, write_exec, write_file};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = "infra/gcp/check-kanidm-exposure.sh";
const LIST: &str = "infra/gcp/kanidm-exposure.json";
const VERB: &str = "infra/ops/verbs/check-kanidm-exposure.json";

/// curl as the script calls it: the discovery document, or the answer to
/// one redirect — `answers/<redirect, encoded as sent>` when a test wrote
/// one, else `answers/accepted` for a redirect of the list's `registered`
/// and `answers/refused` for any other. A file of `answers/` is sourced.
const CURL: &str = r#"#!/bin/sh
D="$(cd "$(dirname "$0")/.." && pwd)"
printf 'curl %s\n' "$*" >> "$D/argv"
env >> "$D/env"
out= head= url=
while [ $# -gt 0 ]; do
    case "$1" in
        -o) out=$2; shift ;;
        -D) head=$2; shift ;;
        https://*) url=$1 ;;
    esac
    shift
done
code=200 loc= exit=0 body= headers=
case "$url" in
    *openid-configuration) . "$D/answers/discovery" ;;
    *)
        asked=${url#*redirect_uri=}
        asked=${asked%%&*}
        if [ -e "$D/answers/$asked" ]; then . "$D/answers/$asked"
        elif grep -qxF -- "$asked" "$D/answers/registered"; then . "$D/answers/accepted"
        else . "$D/answers/refused"
        fi
        ;;
esac
[ "$exit" = 0 ] || { echo "curl: (28) no answer from 104.16.0.10" >&2; exit "$exit"; }
printf 'HTTP/2 %s \r\n%b\r\n' "$code" "$headers" > "$head"
printf '%s' "$body" > "$out"
printf '%s\n%s\n' "$code" "$loc"
"#;

/// The first step of a sign-in going on: a page, and the cookie that
/// carries it.
const ACCEPTED: &str = r"code=200 headers='Set-Cookie: __cf_bm=A-CF-COOKIE; path=/\r\nset-cookie: o2-authreq=A-COOKIE; Secure\r\n' body='<form>A-BODY</form>'";
const REFUSED: &str = "code=400 body='A-BODY'";

fn read(rel: &str) -> String {
    let path = repo_root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn shipped() -> Value {
    serde_json::from_str(&read(LIST)).unwrap_or_else(|e| panic!("{LIST}: {e}"))
}

fn discovery(version: &str, body: &Value) -> String {
    format!("code=200 headers='x-kanidm-version: {version}\\r\\n' body='{body}'")
}

fn document() -> Value {
    json!({
        "issuer": "https://id.algedonic.dev/oauth2/openid/boss",
        "authorization_endpoint": "https://id.algedonic.dev/ui/oauth2",
    })
}

/// `@uri` over the characters a listed redirect may hold.
fn encoded(redirect: &str) -> String {
    redirect.replace(':', "%3A").replace('/', "%2F")
}

struct Idp {
    dir: PathBuf,
}

impl Idp {
    /// The verb as it ships and the list as it ships but for where the
    /// backups are, over a provider that answers as declared and one
    /// backup an hour old.
    fn new(name: &str) -> Self {
        for tool in ["jq", "bash", "timeout", "awk", "find"] {
            let ok = Command::new("sh")
                .args(["-c", &format!("command -v {tool}")])
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(
                ok,
                "check_kanidm_exposure_sh: no {tool} on this box — a test that cannot run must \
                 fail, never pass by returning early"
            );
        }
        let dir = scratch_dir(name);
        for rel in [
            SCRIPT,
            "infra/lib/host-check.sh",
            "infra/lib/jq.sh",
            "infra/estate/estate.toml",
        ] {
            let to = dir.join(rel);
            std::fs::create_dir_all(to.parent().expect("a parent")).expect("mkdir");
            write_file(&to, &read(rel));
        }
        for d in ["bin", "answers", "backups"] {
            std::fs::create_dir_all(dir.join(d)).expect("mkdir");
        }
        write_exec(&dir.join("bin/curl"), CURL);
        let idp = Idp { dir };
        idp.list(&idp.shipped_here());
        let registered: Vec<String> = shipped()["registered"]
            .as_array()
            .expect("registered")
            .iter()
            .map(|r| encoded(r.as_str().expect("text")))
            .collect();
        write_file(
            &idp.dir.join("answers/registered"),
            &format!("{}\n", registered.join("\n")),
        );
        idp.discovery(&discovery("1.8.4", &document()));
        idp.answers("accepted", ACCEPTED);
        idp.answers("refused", REFUSED);
        idp.backup("backup-a.json.gz", 1);
        idp
    }

    fn shipped_here(&self) -> Value {
        let mut l = shipped();
        l["backup_dir"] = json!(self.dir.join("backups").display().to_string());
        l
    }

    fn list(&self, v: &Value) {
        write_file(&self.dir.join(LIST), &v.to_string());
    }

    fn answers(&self, what: &str, with: &str) {
        write_file(&self.dir.join("answers").join(what), with);
    }

    fn discovery(&self, with: &str) {
        self.answers("discovery", with);
    }

    /// What the redirect of this `unregistered` id, or `control`, is
    /// answered with.
    fn redirect(&self, id: &str, with: &str) {
        let l = shipped();
        let asked = if id == "control" {
            l["control"].as_str().expect("control").to_string()
        } else {
            let rows = l["unregistered"].as_array().expect("rows");
            let row = rows.iter().find(|r| r["id"] == json!(id));
            row.unwrap_or_else(|| panic!("no row {id}"))["redirect"]
                .as_str()
                .expect("text")
                .to_string()
        };
        self.answers(&encoded(&asked), with);
    }

    fn backup(&self, name: &str, hours_old: i64) {
        let at = self.dir.join("backups").join(name);
        write_file(&at, "A-BACKUP-BODY");
        let ok = Command::new("touch")
            .arg("-d")
            .arg(format!("{hours_old} hours ago"))
            .arg(&at)
            .status()
            .expect("touch");
        assert!(ok.success());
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
        let mut c = Command::new("bash");
        c.arg(self.dir.join(SCRIPT))
            .args(args)
            .env("PATH", path)
            .env_remove("BOSS_FIRST_INSTALL_AS")
            // What a credentialed caller would carry: none of it may
            // reach curl.
            .env("BOSS_MACHINE_TOKEN", "A-CREDENTIAL")
            .env("HOME", &self.dir);
        for (k, v) in env {
            c.env(k, v);
        }
        c.output().expect("the script runs")
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("argv"))
            .unwrap_or_default()
            .lines()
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

/// The state of one fact, off its own line.
fn state(out: &str, name: &str) -> String {
    let mark = format!(" — {name}: ");
    let lines: Vec<&str> = out
        .lines()
        .filter_map(|l| l.strip_prefix("check-kanidm-exposure: "))
        .filter(|l| l.contains(&mark))
        .collect();
    assert_eq!(lines.len(), 1, "one line for {name}: {out}");
    lines[0].split(' ').next().unwrap_or_default().to_string()
}

fn counts(out: &str) -> Option<[i64; 4]> {
    let re = regex::Regex::new(
        "(?m)^check-kanidm-exposure: READ — known ([0-9]+), unknown ([0-9]+), unread ([0-9]+), wrong ([0-9]+)$",
    )
    .expect("a regex");
    let c = re.captures(out)?;
    Some([1, 2, 3, 4].map(|i| c[i].parse().expect("a count")))
}

/// Exit 1, the fact in that state, every other as it was, and the LAST
/// line naming it.
fn fails(o: &Output, name: &str, as_state: &str, why: &str) -> String {
    let out = text(o);
    assert_eq!(o.status.code(), Some(1), "{why}: {out}");
    assert_eq!(state(&out, name), as_state, "{why}: {out}");
    let last = out.lines().last().unwrap_or_default();
    let word = if as_state == "WRONG" {
        "wrong"
    } else {
        "not read"
    };
    assert!(
        last.starts_with("check-kanidm-exposure: FAILED — ")
            && last.contains(&format!("{name} ({word})")),
        "{why}: the last line names {name}: {out}"
    );
    out
}

/// Exit 78 and nothing asked.
fn refused(d: &Idp, o: &Output, why: &str) {
    let out = text(o);
    assert_eq!(o.status.code(), Some(78), "{why}: refused: {out}");
    assert!(d.calls().is_empty(), "{why}: something was asked: {out}");
    assert!(counts(&out).is_none(), "{why}: no verdict: {out}");
}

/// Cases are told apart by what they changed, each over a fresh provider.
fn each(name: &str, cases: &[(&str, &str, &str)], set: impl Fn(&Idp, &str), fact: &str) {
    for (why, with, as_state) in cases {
        let d = Idp::new(name);
        set(&d, with);
        fails(&d.run(), fact, as_state, why);
    }
}

#[test]
fn the_readable_facts_are_known_and_the_rest_are_named_unknown() {
    let d = Idp::new("cke-clean");
    let o = d.run();
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert_eq!(counts(&out), Some([3, 4, 0, 0]), "{out}");
    for (name, is) in [
        ("version", "KNOWN"),
        ("redirects", "KNOWN"),
        ("backup", "KNOWN"),
        ("credential-policy", "UNKNOWN"),
        ("lockout", "UNKNOWN"),
        ("recovery", "UNKNOWN"),
        ("redirect-list", "UNKNOWN"),
    ] {
        assert_eq!(state(&out, name), is, "{out}");
    }
    assert!(out.contains("Kanidm 1.8.4, "), "{out}");
    assert!(out.contains("1 hour(s) old by file time"), "{out}");
    assert!(
        out.contains("2 declared accepted (boss.algedonic.dev, playground.algedonic.dev), and 8 "),
        "{out}"
    );
    // An unknown is said last, and never as a pass.
    assert_eq!(
        out.lines().last().unwrap_or_default(),
        "check-kanidm-exposure: UNKNOWN, so not judged and not a pass: credential-policy, \
         lockout, recovery, redirect-list"
    );
}

/// States, counts, versions and redirect hosts, on every road out: never a
/// body, a cookie, a backup, an address or what curl said of one.
#[test]
fn nothing_read_on_the_way_is_printed() {
    let clean = Idp::new("cke-quiet");
    let dark = Idp::new("cke-quiet-dark");
    dark.discovery("exit=28");
    let half = Idp::new("cke-quiet-half");
    half.redirect("localhost", "exit=28");
    for d in [&clean, &dark, &half] {
        let out = text(&d.run());
        assert!(counts(&out).is_some(), "a report was made: {out}");
        for leak in [
            "A-COOKIE",
            "A-CF-COOKIE",
            "o2-authreq",
            "A-BODY",
            "A-BACKUP-BODY",
            "backup-a",
            "A-CREDENTIAL",
            "104.16.0.10",
            "E9Melhoa",
        ] {
            assert!(!out.contains(leak), "{leak} was printed: {out}");
        }
    }
}

/// What every question is asked WITH: one host, GET, the bounds, and
/// nothing that could carry a credential, name an account or follow a
/// redirect. The list is the whole of it.
#[test]
fn every_question_is_bounded_and_credentialless_and_the_list_is_all_of_them() {
    let d = Idp::new("cke-asked");
    let o = d.run();
    let calls = d.calls();
    let l = shipped();
    let mut asks = vec![
        "/oauth2/openid/boss/.well-known/openid-configuration".to_string(),
        l["control"].as_str().expect("text").to_string(),
    ];
    asks.extend(
        l["registered"]
            .as_array()
            .expect("rows")
            .iter()
            .chain(
                l["unregistered"]
                    .as_array()
                    .expect("rows")
                    .iter()
                    .map(|r| &r["redirect"]),
            )
            .map(|r| r.as_str().expect("text").to_string()),
    );
    assert_eq!(calls.len(), asks.len(), "{}", text(&o));
    for (call, ask) in calls.iter().zip(&asks) {
        let want = if ask.starts_with('/') {
            format!(" https://id.algedonic.dev{ask}")
        } else {
            format!(
                " https://id.algedonic.dev/ui/oauth2?response_type=code&client_id=boss\
                 &redirect_uri={}&scope=openid+email&state=check-kanidm-exposure\
                 &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM\
                 &code_challenge_method=S256",
                encoded(ask)
            )
        };
        assert!(call.ends_with(&want), "{want}\n{call}");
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
            "-c",
            "--cookie-jar",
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
    for leaked in ["BOSS_MACHINE_TOKEN=", "HOME="] {
        assert!(
            !env.lines().any(|l| l.starts_with(leaked)),
            "{leaked} reached curl: {env}"
        );
    }
}

#[test]
fn a_version_that_is_not_one_is_unread() {
    each(
        "cke-version",
        &[
            ("no header", "code=200", "UNREAD"),
            (
                "not a version",
                "code=200 headers='x-kanidm-version: nginx here\\r\\n'",
                "UNREAD",
            ),
            (
                "two of them",
                "code=200 headers='x-kanidm-version: 1.8.4\\r\\nx-kanidm-version: 1.8.5\\r\\n'",
                "UNREAD",
            ),
            (
                "text after it",
                "code=200 headers='x-kanidm-version: 1.8.4 A-TOKEN\\r\\n'",
                "UNREAD",
            ),
            ("no answer", "exit=28", "UNREAD"),
            ("no status", "code=000", "UNREAD"),
        ],
        Idp::discovery,
        "version",
    );
}

/// The document says where a sign-in begins; one that names another host,
/// another client, or nothing is not asked about redirects.
#[test]
fn a_document_that_is_not_this_clients_leaves_the_redirects_unread() {
    let mut elsewhere = document();
    elsewhere["authorization_endpoint"] = json!("https://id.algedonic.dev.example/ui/oauth2");
    let mut with_query = document();
    with_query["authorization_endpoint"] = json!("https://id.algedonic.dev/ui/oauth2?x=1");
    let mut another = document();
    another["issuer"] = json!("https://id.algedonic.dev/oauth2/openid/other");
    for (why, with) in [
        ("another host", discovery("1.8.4", &elsewhere)),
        ("a query of its own", discovery("1.8.4", &with_query)),
        ("another client", discovery("1.8.4", &another)),
        ("a list", discovery("1.8.4", &json!([1]))),
        (
            "no document",
            "code=200 headers='x-kanidm-version: 1.8.4\\r\\n'".into(),
        ),
        (
            "refused",
            discovery("1.8.4", &document()).replace("code=200", "code=404"),
        ),
    ] {
        let d = Idp::new("cke-discovery");
        d.discovery(&with);
        let out = fails(&d.run(), "redirects", "UNREAD", why);
        assert_eq!(counts(&out), Some([2, 4, 1, 0]), "{why}: {out}");
        assert_eq!(d.calls().len(), 1, "{why}: nothing more is asked: {out}");
    }
}

/// The finding this verb exists for: each near miss of the list, accepted.
#[test]
fn an_unregistered_redirect_that_is_accepted_is_wrong_and_named() {
    let rows = shipped()["unregistered"].clone();
    for r in rows.as_array().expect("rows") {
        let id = r["id"].as_str().expect("id");
        let d = Idp::new("cke-accepts");
        d.redirect(id, ACCEPTED);
        let out = fails(&d.run(), "redirects", "WRONG", id);
        assert!(
            out.contains(&format!("ACCEPTED and not declared: {id} (")),
            "{out}"
        );
        assert_eq!(counts(&out), Some([2, 4, 0, 1]), "{out}");
    }
    // A redirect that is followed is accepted, whatever is sent with it;
    // and an answer that could not be had does not hide one that could.
    let d = Idp::new("cke-open");
    d.redirect(
        "a-sibling-host",
        "code=302 loc='https://www.algedonic.dev/api/auth/oidc/callback?error=x'",
    );
    d.redirect("localhost", "exit=28");
    let out = fails(&d.run(), "redirects", "WRONG", "an open redirect");
    assert!(
        out.contains("a-sibling-host (www.algedonic.dev)") && out.contains("not judged: localhost"),
        "{out}"
    );
    let d = Idp::new("cke-open-control");
    d.redirect(
        "control",
        "code=302 loc='https://unregistered.invalid/api/auth/oidc/callback?error=x'",
    );
    fails(
        &d.run(),
        "redirects",
        "WRONG",
        "the control is sent where it asked",
    );
}

/// A refusal is only what the control's answer is. Anything this cannot
/// tell apart, or did not get, is never `refused`.
#[test]
fn a_redirect_that_could_not_be_judged_is_never_refused() {
    let any = |what: &'static str| move |d: &Idp, with: &str| d.answers(what, with);
    each(
        "cke-same",
        &[
            ("every redirect refused alike", REFUSED, "UNREAD"),
            ("accepted, as no sign-in", "code=201", "UNREAD"),
            ("accepted, an error page", "code=500", "UNREAD"),
            (
                "accepted, sent to a door in front",
                "code=302 loc='https://t.cloudflareaccess.com/cdn-cgi/access/login/id.algedonic.dev?k=1'",
                "UNREAD",
            ),
            ("no answer", "exit=28", "UNREAD"),
            ("throttled", "code=429", "UNREAD"),
        ],
        any("accepted"),
        "redirects",
    );
    each(
        "cke-control",
        &[
            ("the control accepted too", ACCEPTED, "UNREAD"),
            ("no answer", "exit=28", "UNREAD"),
            ("throttled", "code=429", "UNREAD"),
            ("the edge, not Kanidm", "code=502", "UNREAD"),
            ("the edge's own", "code=530", "UNREAD"),
        ],
        |d, with| d.redirect("control", with),
        "redirects",
    );
    each(
        "cke-refusals",
        &[
            ("every other throttled", "code=429", "UNREAD"),
            ("every other answered by the edge", "code=502", "UNREAD"),
            ("every answer one page", "code=200", "UNREAD"),
        ],
        |d, with| {
            d.answers("refused", with);
            if *with == *"code=200" {
                d.answers("accepted", with);
            }
        },
        "redirects",
    );
    each(
        "cke-near",
        &[
            ("no answer", "exit=28", "UNREAD"),
            ("a third answer", "code=404", "UNREAD"),
            ("throttled", "code=429", "UNREAD"),
            ("no status", "code=000", "UNREAD"),
        ],
        |d, with| d.redirect("localhost", with),
        "redirects",
    );
    // Cloudflare's cookies are not Kanidm's answer: with them alone the two
    // are the same page, and with them on one row alone it is still refused.
    let d = Idp::new("cke-cf");
    d.answers(
        "accepted",
        r"code=400 headers='set-cookie: __cf_bm=x\r\nset-cookie: CF_AppSession=x\r\n'",
    );
    fails(&d.run(), "redirects", "UNREAD", "only the edge's cookies");
    let d = Idp::new("cke-cf-one");
    d.redirect("localhost", r"code=400 headers='set-cookie: __cf_bm=x\r\n'");
    assert!(d.run().status.success(), "{}", text(&d.run()));
    // And the two declared redirects must agree on what accepted looks like.
    let d = Idp::new("cke-two");
    let second = shipped()["registered"][1]
        .as_str()
        .expect("text")
        .to_string();
    d.answers(
        &encoded(&second),
        "code=303 loc='https://id.algedonic.dev/ui/login?x=A-TOKEN'",
    );
    let out = fails(&d.run(), "redirects", "UNREAD", "two ways");
    assert!(!out.contains("A-TOKEN"), "{out}");
}

#[test]
fn the_backup_is_judged_by_its_newest_file_and_absence_is_not_an_age() {
    // The newest counts, and a file still arriving does not.
    let d = Idp::new("cke-backup");
    d.backup("backup-old.json.gz", 400);
    assert!(text(&d.run()).contains("the newest of 2 file(s) is 1 hour(s) old"));
    let at_bound = Idp::new("cke-backup-bound");
    at_bound.backup("backup-a.json.gz", 26);
    assert!(at_bound.run().status.success(), "{}", text(&at_bound.run()));

    let here = |d: &Idp| d.dir.join("backups");
    type Set<'a> = &'a dyn Fn(&Idp);
    let cases: &[(&str, &str, Set)] = &[
        ("stale", "WRONG", &|d| d.backup("backup-a.json.gz", 27)),
        ("empty", "WRONG", &|d| {
            std::fs::remove_file(here(d).join("backup-a.json.gz")).expect("rm")
        }),
        ("only a shipment still arriving", "WRONG", &|d| {
            std::fs::rename(
                here(d).join("backup-a.json.gz"),
                here(d).join(".backup-a.json.gz.Xk3"),
            )
            .expect("mv")
        }),
        ("a file of no bytes", "WRONG", &|d| {
            write_file(&here(d).join("backup-a.json.gz"), "")
        }),
        ("from the future", "UNREAD", &|d| {
            d.backup("backup-a.json.gz", -2)
        }),
        ("no directory", "UNREAD", &|d| {
            std::fs::remove_dir_all(here(d)).expect("rm")
        }),
        ("a link to another", "UNREAD", &|d| {
            std::fs::rename(here(d), d.dir.join("elsewhere")).expect("mv");
            std::os::unix::fs::symlink(d.dir.join("elsewhere"), here(d)).expect("ln");
        }),
        // Stubbed, because root reads a directory whatever its mode.
        ("a directory that will not read whole", "UNREAD", &|d| {
            write_exec(
                &d.dir.join("bin/find"),
                "#!/bin/sh\necho 1795996800.5\nexit 1\n",
            )
        }),
    ];
    for (why, as_state, set) in cases {
        let d = Idp::new("cke-backup-bad");
        set(&d);
        let out = fails(&d.run(), "backup", as_state, why);
        assert_eq!(state(&out, "redirects"), "KNOWN", "{why}: {out}");
    }
}

#[test]
fn a_list_of_any_other_shape_is_refused_whole() {
    type Edit = fn(&mut Value);
    let edits: &[(&str, Edit)] = &[
        ("another key", |l| l["also"] = json!(1)),
        ("a missing key", |l| {
            l.as_object_mut().expect("list").remove("control");
        }),
        ("a host that is a URL", |l| l["host"] = json!("https://a.b")),
        ("a host with a port", |l| l["host"] = json!("a.b:8443")),
        ("a client that is a path", |l| l["client"] = json!("../x")),
        ("no registered redirect", |l| l["registered"] = json!([])),
        ("no unregistered redirect", |l| {
            l["unregistered"] = json!([])
        }),
        ("a redirect with a query", |l| {
            l["registered"][0] = json!("https://a.b/c?d=e")
        }),
        ("a redirect naming a user", |l| {
            l["registered"][0] = json!("https://a@b.c/d")
        }),
        ("a redirect of two lines", |l| {
            l["registered"][0] = json!("https://a.b/c\nd")
        }),
        ("a control a person could register", |l| {
            l["control"] = json!("https://example.com/cb")
        }),
        ("a registered redirect among the unregistered", |l| {
            l["unregistered"][0]["redirect"] = l["registered"][0].clone()
        }),
        ("a row with another key", |l| {
            l["unregistered"][0]["also"] = json!(1)
        }),
        ("a relative backup directory", |l| {
            l["backup_dir"] = json!("backups")
        }),
        ("a backup directory that climbs", |l| {
            l["backup_dir"] = json!("/var/../etc")
        }),
        ("no bound on the backup's age", |l| {
            l["backup_stale_hours"] = json!(100000)
        }),
        ("a bound that is text", |l| {
            l["backup_stale_hours"] = json!("26")
        }),
    ];
    for (why, edit) in edits {
        let d = Idp::new("cke-list");
        let mut l = d.shipped_here();
        edit(&mut l);
        d.list(&l);
        refused(&d, &d.run(), why);
    }
    for (why, body) in [("empty", ""), ("blank", " \n"), ("not JSON", "{")] {
        let d = Idp::new("cke-list-text");
        write_file(&d.dir.join(LIST), body);
        refused(&d, &d.run(), why);
    }
}

#[test]
fn it_takes_nothing() {
    let d = Idp::new("cke-args");
    for args in [&["--for-real"][..], &["id.algedonic.dev"], &[""]] {
        refused(&d, &d.run_with(args, &[]), "an argument");
    }
}

/// On a machine that does not hold boss-gcp's address, the real curl or the
/// real backup directory is refused before anything is asked, and so when
/// the host check's own overrides, an install's, are set.
#[test]
fn a_machine_that_is_not_boss_gcp_reads_nothing() {
    for real in ["curl", "backups"] {
        let d = Idp::new("cke-elsewhere");
        let mut l = d.shipped_here();
        l["host"] = json!("identity.invalid");
        if real == "curl" {
            std::fs::remove_file(d.dir.join("bin/curl")).expect("take the stub away");
        } else {
            l["backup_dir"] = shipped()["backup_dir"].clone();
        }
        d.list(&l);
        let held = Command::new("bash")
            .args(["-c", r#". "$1"; host_addresses_held"#, "held"])
            .arg(d.dir.join("infra/lib/host-check.sh"))
            .output()
            .expect("this machine's addresses");
        let declared: String = String::from_utf8_lossy(&held.stdout)
            .lines()
            .map(|a| format!("[[node]]\nid = \"boss-gcp\"\naddress = \"{a}\"\n"))
            .collect();
        assert!(
            !declared.is_empty(),
            "this machine holds no address to declare"
        );
        let estate = d.dir.join("estate-of-this-machine.toml");
        write_file(&estate, &declared);
        let estate = estate.display().to_string();
        for env in [
            &[][..],
            &[("BOSS_FIRST_INSTALL_AS", "boss-gcp")],
            &[("BOSS_HOST_CHECK_ESTATE", estate.as_str())],
        ] {
            let o = d.run_with(&[], env);
            refused(&d, &o, real);
            assert!(
                text(&o).contains("this machine is not the estate's boss-gcp"),
                "{env:?}: {}",
                text(&o)
            );
        }
    }
}

/// The list's facts that live elsewhere in the tree, held equal to them
/// (CLAUDE.md §9a), and the verb that runs it.
#[test]
fn the_list_is_the_trees_own_facts_and_the_verb_takes_none() {
    let l = shipped();
    let access: toml::Value =
        toml::from_str(&read("infra/cluster/dns/access.toml")).expect("access.toml");
    let declared: Vec<&str> = access["oidc_redirect"]
        .as_array()
        .expect("oidc_redirect")
        .iter()
        .filter(|r| r["registered"].as_bool() == Some(true))
        .map(|r| r["redirect"].as_str().expect("redirect"))
        .collect();
    assert_eq!(
        l["registered"],
        json!(declared),
        "the registered redirects are access.toml's"
    );
    let issuer = format!(
        "{{name: BOSS_OIDC_ISSUER, value: \"https://{}/oauth2/openid/{}\"}}",
        l["host"].as_str().expect("host"),
        l["client"].as_str().expect("client")
    );
    assert!(
        read("infra/cluster/manifests/boss.yaml").contains(&issuer),
        "the host and client are the gateway's issuer: {issuer}"
    );
    let origins: toml::Value =
        toml::from_str(&read("infra/cluster/tunnel-origins.toml")).expect("origins");
    assert!(
        origins["origin"]
            .as_array()
            .expect("origin")
            .iter()
            .any(|o| o["hostname"].as_str() == l["host"].as_str()),
        "the host is a declared origin"
    );
    assert!(
        read("docs/design/idm-kanidm.md").contains(&format!(
            "`{}`",
            l["backup_dir"].as_str().expect("backup_dir")
        )),
        "the backup directory is the living contract's"
    );
    let verb: Value = serde_json::from_str(&read(VERB)).expect("the verb");
    assert_eq!(
        (&verb["hosts"], &verb["argv"], &verb["params"]),
        (&json!(["boss-gcp"]), &json!([SCRIPT]), &json!([]))
    );
    let about = verb["about"].as_str().expect("about");
    assert!(about.starts_with("READ-ONLY: ") && !about.contains("MUTATING"));
}
