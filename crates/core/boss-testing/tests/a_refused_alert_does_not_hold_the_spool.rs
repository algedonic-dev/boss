//! `infra/forge/alert-lib.sh`'s `alert_replay` is RUN, against a stub
//! jobs API, and a body the API REFUSES no longer holds every alert
//! behind it.
//!
//! THE DEFECT (backlog 9ecd12ea, residue of car 7849553a's review,
//! finding 3, still standing on origin/main 3356517ba on 2026-10-10).
//! The replay stopped at the first kept alert that was not filed,
//! whatever the answer. A body the jobs API judged bad — a 4xx, which
//! the next tick will get again — was therefore retried every five
//! minutes for ever by the cluster watchdog, and every alert raised
//! after it, "cluster DARK: hands needed" among them, waited behind it
//! and was never filed. The dev memory watch had already answered this
//! for its own spool (dev-memory-watch.sh `file_kept_alerts`); the
//! forge's spool now follows the same rule:
//!
//! * no answer or a 5xx is the API failing, not a judgement of the
//!   body: the replay stops and counts nothing against the alert;
//! * any other refusal backs the body off and the ones behind it are
//!   still tried;
//! * at the fifth refusal the body is moved aside to `refused/` with the
//!   answer it got beside it, kept, and counted by `alert_refused_count`.

use boss_testing::repo_root;
use boss_testing::scratch;
use std::process::Command;

const FIXTURE: &str = r#"#!/usr/bin/env bash
set -uo pipefail
export ALERT_SPOOL="$CELL/spool" JOBS_API="http://stub" BOSS_PLATFORM_OWNER=emp-fixture
# No token in reach and no sor.env: this test's answer must not depend on
# what credentials the runner holds.
export BOSS_MACHINE_TOKEN_DIR=/nonexistent/no-machine-token BOSS_SOR_ENV=/nonexistent/no-sor.env
unset BOSS_JOBS_URL BOSS_MACHINE_TOKEN_HOSTS
. "$REPO/infra/forge/alert-lib.sh"
# The stub API. $CELL/api is what it does: 000 (no answer), 503, or 201
# — and at 201 it REFUSES, 422 with a body, any alert titled `refused`.
curl() {
    local out=/dev/null body api
    while [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift ;; esac; shift; done
    body=$(cat)
    printf '%s\n' "$body" >> "$CELL/posted"
    api=$(cat "$CELL/api")
    case "$api" in
        000) printf 000; return 7 ;;
        201) case "$body" in *'"title":"refused'*) printf 'owner cannot be resolved' > "$out"; printf 422; return 0 ;; esac ;;
    esac
    printf '%s' "$api"
}
posts() { [ -f "$CELL/posted" ] && wc -l < "$CELL/posted" | tr -d ' ' || echo 0; }
tries() { ls -1 "$ALERT_SPOOL" | grep -c '\.tries$'; }
mkdir -p "$ALERT_SPOOL"
# The refused body is the OLDER, so the replay meets it first.
printf '%s' "$(alert_body 'refused body' d)" > "$ALERT_SPOOL/2026-01-01T00:00:00Z-1-1-1.json"
printf '%s' "$(alert_body 'cluster DARK later' d)" > "$ALERT_SPOOL/2026-01-01T00:00:01Z-1-2-1.json"

echo 000 > "$CELL/api"
alert_replay 2> /dev/null; echo "dark: rc=$? waiting=$(alert_count) tries=$(tries)"
echo 503 > "$CELL/api"
alert_replay 2> /dev/null; echo "failing: rc=$? waiting=$(alert_count) tries=$(tries)"

echo 201 > "$CELL/api"
alert_replay 2> /dev/null; rc=$?
grep -c '"title":"cluster DARK later"' "$CELL/posted" > /dev/null && later=posted || later=unposted
echo "first refusal: rc=$rc waiting=$(alert_count) later=$later tries=$(cat "$ALERT_SPOOL"/*.tries | cut -d' ' -f1)"

before=$(posts)
alert_replay 2> /dev/null
echo "inside the back-off: new posts=$(( $(posts) - before ))"

for _ in 2 3 4 5; do
    t=$(ls "$ALERT_SPOOL"/*.tries 2> /dev/null) || break
    read -r k _ < "$t"; printf '%s 0\n' "$k" > "$t"
    alert_replay 2> /dev/null
done
echo "moved aside: waiting=$(alert_count) refused=$(alert_refused_count) tries=$(tries)"
echo "why: $(head -n1 "$ALERT_SPOOL"/refused/*.why)"
grep -q 'owner cannot be resolved' "$ALERT_SPOOL"/refused/*.why && echo "why keeps the answer"
grep -q '"title":"refused body"' "$ALERT_SPOOL"/refused/*.json && echo "body kept"
"#;

/// A refusal that judges the CALLER, not the body (review 4d18be3a of car
/// 97edf615, finding 1). With the machine gate enforcing and the forge's
/// token stale or revoked, every POST answers 401 while the watchdog's
/// liveness read (exempt from the gate) still says `ok`, so the replay
/// runs every tick. Counted against each body, five of those ticks moved
/// every kept alert — "cluster DARK" first — into `refused/`, and none was
/// filed once the credential was repaired. 401, 403 (the create door's
/// policy answer, asked of the caller and the kind, never of what the
/// body says), 407, 408 and 429 now stop the replay like silence does.
/// And a curl that exits non-zero after an answer (exit 23: the answer
/// could not be written; 28: timed out after the headers) is no answer,
/// so a 201 it could not record is neither counted nor moved aside.
const CALLER_FIXTURE: &str = r#"#!/usr/bin/env bash
set -uo pipefail
export ALERT_SPOOL="$CELL/spool" JOBS_API="http://stub" BOSS_PLATFORM_OWNER=emp-fixture
export BOSS_MACHINE_TOKEN_DIR=/nonexistent/no-machine-token BOSS_SOR_ENV=/nonexistent/no-sor.env
unset BOSS_JOBS_URL BOSS_MACHINE_TOKEN_HOSTS
. "$REPO/infra/forge/alert-lib.sh"
# $CELL/api: a code to answer with, or `201-exit23` (filed, but curl
# could not write the answer and exits 23 after printing the code).
curl() {
    local out=/dev/null api
    while [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift ;; esac; shift; done
    cat > /dev/null
    api=$(cat "$CELL/api")
    case "$api" in
        201-exit23) printf 201; return 23 ;;
        201) printf 201; return 0 ;;
    esac
    printf 'refused for who you are' > "$out"; printf '%s' "$api"
}
tries() { ls -1 "$ALERT_SPOOL" | grep -c '\.tries$'; }
mkdir -p "$ALERT_SPOOL"
printf '%s' "$(alert_body 'cluster DARK: hands needed' d)" > "$ALERT_SPOOL/2026-01-01T00:00:00Z-1-1-1.json"
printf '%s' "$(alert_body 'second alert' d)" > "$ALERT_SPOOL/2026-01-01T00:00:01Z-1-2-1.json"
for code in 401 403 407 408 429; do
    echo "$code" > "$CELL/api"
    # Ten ticks, each past any back-off a refusal could have set.
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        for t in "$ALERT_SPOOL"/*.tries; do [ -f "$t" ] || continue; read -r k _ < "$t"; printf '%s 0\n' "$k" > "$t"; done
        alert_replay 2> /dev/null
    done
    echo "$code x10: waiting=$(alert_count) refused=$(alert_refused_count) tries=$(tries)"
done
echo 201-exit23 > "$CELL/api"
alert_replay 2> /dev/null; echo "answer unwritten: rc=$? waiting=$(alert_count) refused=$(alert_refused_count) tries=$(tries) code=$ALERT_POST_CODE"
echo 201 > "$CELL/api"
alert_replay 2> /dev/null; echo "credential fixed: rc=$? waiting=$(alert_count) refused=$(alert_refused_count)"
"#;

#[test]
fn a_refusal_of_the_caller_stops_the_replay_and_counts_nothing_against_the_body() {
    let stdout = run_fixture("a-caller-refusal-does-not-move-the-spool", CALLER_FIXTURE);
    let want = [
        "401 x10: waiting=2 refused=0 tries=0",
        "403 x10: waiting=2 refused=0 tries=0",
        "407 x10: waiting=2 refused=0 tries=0",
        "408 x10: waiting=2 refused=0 tries=0",
        "429 x10: waiting=2 refused=0 tries=0",
        "answer unwritten: rc=1 waiting=2 refused=0 tries=0 code=000",
        "credential fixed: rc=0 waiting=0 refused=0",
    ];
    for line in want {
        assert!(
            stdout.lines().any(|l| l == line),
            "alert_replay: expected the line {line:?}\n{stdout}"
        );
    }
}

/// Run a fixture in its own scratch cell; stdout, with stderr appended
/// under a marker so a failed assertion shows both.
fn run_fixture(name: &str, fixture: &str) -> String {
    let cell = scratch::scratch_dir(name);
    let script = cell.join("fixture.sh");
    scratch::write_exec(&script, fixture);
    let out = Command::new("bash")
        .arg(&script)
        .env("REPO", repo_root())
        .env("CELL", &cell)
        .output()
        .unwrap_or_else(|e| panic!("run {}: {e}", script.display()));
    format!(
        "{}--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn a_refused_alert_backs_off_and_is_moved_aside_while_the_rest_are_filed() {
    let stdout = run_fixture("a-refused-alert-does-not-hold-the-spool", FIXTURE);
    let want = [
        // Silence and a failing server are not judgements of the body.
        "dark: rc=1 waiting=2 tries=0",
        "failing: rc=1 waiting=2 tries=0",
        // A refusal no longer holds the alert behind it.
        "first refusal: rc=1 waiting=1 later=posted tries=1",
        "inside the back-off: new posts=0",
        "moved aside: waiting=0 refused=1 tries=0",
        "why: refused 5 times, last answer 422:",
        "why keeps the answer",
        "body kept",
    ];
    for line in want {
        assert!(
            stdout.lines().any(|l| l == line),
            "alert_replay: expected the line {line:?}\n{stdout}"
        );
    }
}

/// `alert` and `alert_replay` run against a stub that records each body:
/// one alert is filed at once, one is kept while the API is dark and
/// filed by the replay, and one was kept by a copy of this lib from
/// before 2026-12-26, whose body says `urgent` (a host runs its old copy
/// until its next converge, and what that copy kept outlives it).
const PRIORITY_FIXTURE: &str = r#"#!/usr/bin/env bash
set -uo pipefail
export ALERT_SPOOL="$CELL/spool" JOBS_API="http://stub" BOSS_PLATFORM_OWNER=emp-fixture
export BOSS_MACHINE_TOKEN_DIR=/nonexistent/no-machine-token BOSS_SOR_ENV=/nonexistent/no-sor.env
unset BOSS_JOBS_URL BOSS_MACHINE_TOKEN_HOSTS
. "$REPO/infra/forge/alert-lib.sh"
curl() {
    local body; body=$(cat)
    [ "$(cat "$CELL/api")" = 201 ] || { printf 000; return 7; }
    printf 'body %s\n' "$body" >&3
    printf 201
}
exec 3>&1
echo 201 > "$CELL/api"
alert 'filed at once' d 2> /dev/null
echo 000 > "$CELL/api"
alert 'kept while dark' d 2> /dev/null
sed 's/"priority":"[a-z]*"/"priority":"urgent"/; s/kept while dark/kept by the old copy/' \
    "$ALERT_SPOOL"/*.json > "$ALERT_SPOOL/2026-01-01T00:00:00Z-1-1-1.json"
echo "kept: $(alert_count)"
echo 201 > "$CELL/api"
alert_replay 2> /dev/null; echo "replay: rc=$? waiting=$(alert_count) refused=$(alert_refused_count)"
"#;

/// Every body the lib writes names its priority by its band, and is stored
/// as 800, the number `urgent` migrated to: filed at once, and filed from
/// the spool with no API in reach when it was raised (backlog 9ca42fe5,
/// design 67f17da0 D4). A body an older copy kept says `urgent`, and the
/// door refuses it: it is moved aside at its fifth 422, with the refusal
/// beside it, and counted as `refused` on the host's next packet. The
/// three newest converge and three newest watchdog packets read on
/// 2026-12-31, before the door began to refuse, each counted none kept.
#[test]
fn an_alert_is_stored_at_eight_hundred_filed_now_or_from_the_spool() {
    let stdout = run_fixture("an-alert-names-its-band", PRIORITY_FIXTURE);
    for line in ["kept: 2", "replay: rc=0 waiting=0 refused=0"] {
        assert!(stdout.lines().any(|l| l == line), "{line:?}\n{stdout}");
    }
    let bodies: Vec<serde_json::Value> = stdout
        .lines()
        .filter_map(|l| l.strip_prefix("body "))
        .map(|l| serde_json::from_str(l).expect("an alert body is JSON"))
        .collect();
    let read: Vec<(&str, &str, Option<u16>)> = bodies
        .iter()
        .map(|b| {
            let taken = boss_core::priority::refuse_old_word(&b["priority"])
                .ok()
                .map(|()| {
                    serde_json::from_value::<boss_core::job::Priority>(b["priority"].clone())
                        .unwrap_or_else(|e| panic!("the wire refuses this priority: {e}\n{b}"))
                });
            (
                b["title"].as_str().expect("a title"),
                b["priority"].as_str().expect("a priority by name"),
                taken.map(|p| p.number()),
            )
        })
        .collect();
    assert_eq!(
        read,
        [
            ("filed at once", "critical", Some(800)),
            ("kept by the old copy", "urgent", None),
            ("kept while dark", "critical", Some(800)),
        ],
        "{stdout}"
    );
}

/// `alert_spool_counts` against spools it can read and spools it cannot.
/// Each line is `<case> <the JSON it printed>`, with the scratch path
/// taken out.
const COUNTS_FIXTURE: &str = r#"#!/usr/bin/env bash
set -uo pipefail
export JOBS_API="http://stub" BOSS_PLATFORM_OWNER=emp-fixture
export BOSS_MACHINE_TOKEN_DIR=/nonexistent/no-machine-token BOSS_SOR_ENV=/nonexistent/no-sor.env
unset BOSS_JOBS_URL BOSS_MACHINE_TOKEN_HOSTS
. "$REPO/infra/forge/alert-lib.sh"
curl() { cat > /dev/null; printf 000; return 7; }
say() { printf '%s %s\n' "$1" "$(alert_spool_counts | sed "s|$CELL|CELL|g")"; }
at() { ALERT_SPOOL="$CELL/$1"; }

at never-made; say never-made
at no/parent; say no-parent
at empty; mkdir "$ALERT_SPOOL"; say empty

# Two bodies as this lib keeps them, one an older copy kept, a back-off
# file, and two moved aside with their answers.
at held
alert 'one' 'quotes "priority":"critical" in its prose' 2> /dev/null; alert 'two' d 2> /dev/null
sed 's/"priority":"[a-z]*"/"priority":"urgent"/' "$(ls "$ALERT_SPOOL"/*.json | sed -n 1p)" > "$ALERT_SPOOL/2026-01-01T00:00:00Z-1-1-1.json"
echo '1 0' > "$ALERT_SPOOL/2026-01-01T00:00:00Z-1-1-1.json.tries"
mkdir "$ALERT_SPOOL/refused"
for n in a b; do echo '{}' > "$ALERT_SPOOL/refused/$n.json"; echo why > "$ALERT_SPOOL/refused/$n.json.why"; done
say held

at a-file; : > "$ALERT_SPOOL"; say a-file
at dangling; ln -s "$CELL/nowhere" "$ALERT_SPOOL"; say dangling
at closed; mkdir "$ALERT_SPOOL"; echo '{}' > "$ALERT_SPOOL/a.json"; chmod 0000 "$ALERT_SPOOL"; say closed; chmod 0700 "$ALERT_SPOOL"
mkdir "$CELL/shut"; at shut/spool; chmod 0000 "$CELL/shut"; say shut-parent; chmod 0700 "$CELL/shut"
at refused-is-a-file; mkdir "$ALERT_SPOOL"; : > "$ALERT_SPOOL/refused"; say refused-is-a-file
at body-closed; mkdir "$ALERT_SPOOL"; echo '{}' > "$ALERT_SPOOL/a.json"; chmod 0000 "$ALERT_SPOOL/a.json"; say body-closed
at body-is-a-pipe; mkdir "$ALERT_SPOOL"; mkfifo "$ALERT_SPOOL/a.json"; say body-is-a-pipe
at 'quote"d'; : > "$ALERT_SPOOL"; say quoted
"#;

/// The forge's two runs put these numbers on their packets so a reader of
/// the record can say the spools are empty, or hold nothing an older copy
/// of the lib wrote, before the jobs API refuses the old priority words
/// (backlog 9ca42fe5). So a spool that was not read says why and carries
/// no number: `alert_count` answers 0 there.
#[test]
fn the_spools_counts_are_numbers_or_say_why_they_were_not_read() {
    let stdout = run_fixture("the-spools-counts", COUNTS_FIXTURE);
    let said = |case: &str| -> serde_json::Value {
        let line = stdout
            .lines()
            .find_map(|l| l.strip_prefix(case)?.strip_prefix(' '))
            .unwrap_or_else(|| panic!("no line for {case}\n{stdout}"));
        serde_json::from_str(line).unwrap_or_else(|e| panic!("{case}: {e}: {line}\n{stdout}"))
    };
    for (case, kept, kept_not_critical, refused) in [
        ("never-made", 0, 0, 0),
        ("empty", 0, 0, 0),
        ("held", 3, 1, 2),
    ] {
        assert_eq!(
            said(case),
            serde_json::json!({
                "spool": format!("CELL/{case}"),
                "kept": kept,
                "kept_not_critical": kept_not_critical,
                "refused": refused,
            }),
            "{case}\n{stdout}"
        );
    }
    for (case, spool, why) in [
        ("no-parent", "no/parent", "its parent CELL/no cannot be"),
        ("a-file", "a-file", "listed as a directory"),
        ("dangling", "dangling", "listed as a directory"),
        ("closed", "closed", "listed as a directory"),
        (
            "shut-parent",
            "shut/spool",
            "its parent CELL/shut cannot be",
        ),
        ("refused-is-a-file", "refused-is-a-file", "its refused/"),
        ("body-closed", "body-closed", "a kept body"),
        ("body-is-a-pipe", "body-is-a-pipe", "a kept body"),
        ("quoted", "quote\"d", "listed as a directory"),
    ] {
        let said = said(case);
        let unread = said["unread"].as_str().unwrap_or_default();
        assert!(unread.contains(why), "{case}: {said}\n{stdout}");
        assert_eq!(
            said,
            serde_json::json!({ "spool": format!("CELL/{spool}"), "unread": unread }),
            "{case}: a spool that was not read carries no number\n{stdout}"
        );
    }
}
