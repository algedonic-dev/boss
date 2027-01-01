//! THE TOP BOARD in `boss orient` — OUTRANKS REGULAR ORDER, NEEDS YOU
//! and NEXT UP (backlog 74569e94, design ea906603, car 3).
//!
//! The IT department map's top board shows what outranks regular order,
//! what needs the viewer, and what happens next. The first and third are
//! fields on `GET /api/yard/regions` (`outranks`, `next_up`), computed
//! once on the server; in orient, NEEDS YOU uses the strict personal
//! assignments read, including registry-attested aliases. The broader
//! role read is printed separately (9b381927). One thing the
//! terminal adds: a claim an open car carries prints as that car, in MY
//! WORK's words, off the cars orient already reads (backlog e7f3ed8c).
//!
//! UNREAD IS SAID. A payload without the field (a server older than the
//! design) or a read that failed prints as unread with the reason —
//! never as "nothing outranks" or "nothing is coming", which are claims.
//!
//! Pure: the lines are functions of the payloads and the server's `now`,
//! so every shape is pinned without a server.

use boss_core::{job::Priority, priority};
use boss_jobs::audience::{self, Authority, Holder};
use chrono::{DateTime, Utc};
use serde_json::Value;

/// How many characters of a title a board line shows.
const TITLE_CHARS: usize = 60;

/// How many NEEDS YOU rows the board prints before pointing at MY WORK,
/// which lists them all.
const NEEDS_YOU_ROWS: usize = 5;

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("?")
}

fn clip(t: &str) -> String {
    t.chars()
        .take(TITLE_CHARS)
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn id8(id: &str) -> &str {
    &id[..id.len().min(8)]
}

/// A span as the board says it: `4d`, `6h52m`, `22m`, `now`.
pub(crate) fn span(minutes: i64) -> String {
    match minutes {
        m if m <= 0 => "now".to_string(),
        m if m < 60 => format!("{m}m"),
        m if m < 24 * 60 => match m % 60 {
            0 => format!("{}h", m / 60),
            r => format!("{}h{r}m", m / 60),
        },
        m => format!("{}d", m / (24 * 60)),
    }
}

/// The instant a payload was computed at — its own `now`, so countdowns
/// run on the server's clock; the caller's when the payload has none.
pub(crate) fn payload_now(map: &Value, fallback: DateTime<Utc>) -> DateTime<Utc> {
    map.get("now")
        .and_then(Value::as_str)
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map_or(fallback, |t| t.with_timezone(&Utc))
}

/// WHETHER ANYONE IS ON A CLAIM, in words — ONE formatter for every
/// section that prints the server's `run` reading
/// (`boss_jobs::outranks::claim_run`): OUTRANKS off `/api/yard/regions`,
/// NEEDS YOU and MY WORK off `assignments?for=me` (backlog e2519eca item
/// 2, which found the queue silent while the board said STALLED). The
/// first value is whether the claim is stalled — the server's
/// `StepRun::stalled`, read off the state it serialised.
pub(crate) fn run_reading(run: &Value) -> (bool, String) {
    let (stalled, words) = run_state_words(run);
    // HOW THE RUN'S PACKET WAS CHOSEN (backlog c9dd306a): the server's
    // `selected_by` word, under the run record's own key, so a reader
    // knows a queue-order fault from an operator's pick and where the
    // walk that chose it is written. A reading without it is unchanged.
    match run.get("selected_by").and_then(Value::as_str) {
        Some(word) if !word.is_empty() => (stalled, format!("{words}, selected_by {word}")),
        _ => (stalled, words),
    }
}

/// [`run_reading`] before the selection word: the state's own words.
fn run_state_words(run: &Value) -> (bool, String) {
    let ago = |m: Option<i64>| m.map_or_else(|| "?".to_string(), span);
    match s(run, "state") {
        "building" => (false, format!("run {}", id8(s(run, "run")))),
        // Handed to its gate, the verdict still open (backlog 8edfe21c):
        // the gate holds it, the builder is free for other work.
        "awaiting-verdict" => (
            false,
            format!(
                "run {} handed to its gate, awaiting the verdict: not a held build",
                id8(s(run, "run"))
            ),
        ),
        // Briefed, inside the start bound its protocol declares (backlog
        // 57326714): not stalled yet.
        "starting" => (
            false,
            format!(
                "run {} starting: briefed {}, {} allowed",
                id8(s(run, "run")),
                match ago(run.get("age_minutes").and_then(Value::as_i64)).as_str() {
                    "now" => "just now".to_string(),
                    a => format!("{a} ago"),
                },
                ago(run.get("expect_minutes").and_then(Value::as_i64)),
            ),
        ),
        "never-started" => (
            true,
            format!(
                "STALLED: run {} briefed {} ago, never started",
                id8(s(run, "run")),
                ago(run.get("age_minutes").and_then(Value::as_i64))
            ),
        ),
        "no-run" => (true, "STALLED: claimed, no open run".to_string()),
        // The reviewer recorded its verdict at the step's head and closed
        // (backlog 06a6a11a): nothing is owed to it, so not stalled. The
        // words say what the car waits on instead.
        "delivered" => {
            let verdict = s(run, "verdict");
            let waits = match (verdict, run.get("hold").and_then(Value::as_str)) {
                ("release", Some(hold)) if !hold.is_empty() => format!(", held ({hold})"),
                ("release", _) => ", awaits boarding".to_string(),
                ("changes", _) => ", awaits repair".to_string(),
                _ => String::new(),
            };
            (
                false,
                format!(
                    "run {} delivered {} at {}{waits}",
                    id8(s(run, "run")),
                    verdict.to_uppercase(),
                    id8(s(run, "head"))
                ),
            )
        }
        _ => (false, "run unread".to_string()),
    }
}

/// A row's `run` reading, where the server sent one.
pub(crate) fn row_run(row: &Value) -> Option<&Value> {
    row.get("run").filter(|run| run.is_object())
}

/// Whether a row (a board row's `at`, or a queue row) is a stalled claim.
pub(crate) fn stalled(row: &Value) -> bool {
    row_run(row).is_some_and(|run| run_reading(run).0)
}

/// A row's priority as the drain order reads it (`row["priority"]`, a
/// stored word or a number, through the one reader): Standard when the
/// row carries none or one that is neither, because ordering decides
/// who goes first, never who goes.
pub(crate) fn priority_of(row: &Value) -> Priority {
    priority::on_wire(&row["priority"]).unwrap_or(Priority::Standard)
}

/// A priority's place in the drain order: the NUMBER, higher first
/// (design 67f17da0 D1), so a key that sorts ascending drains it in
/// order — the station comparator's own key since car b1a0a277.
pub(crate) fn drain_rank(p: Priority) -> std::cmp::Reverse<u16> {
    std::cmp::Reverse(p.number())
}

/// A row's place in the drain order. NEEDS YOU, MY WORK, the shared role
/// list and the dock walk rank by it, the order `dispatch --next` takes
/// work in. It was a four-step rank (emergency, urgent, the rest) until
/// backlog 9ca42fe5's readers-first car: on it a 650 ranked level with a
/// 200 and scheduled level with standard, while the station drained by
/// the number (review 7014e0c5, note_rank_readers_left).
pub(crate) fn priority_rank(row: &Value) -> std::cmp::Reverse<u16> {
    drain_rank(priority_of(row))
}

/// Does a row drain ahead of standard work? NEEDS YOU and MY WORK name
/// such a row's priority before its title, a 650 as urgent is.
pub(crate) fn drains_ahead_of_standard(row: &Value) -> bool {
    priority_rank(row) < drain_rank(Priority::Standard)
}

/// Does `p` jump regular order — its band's `outranks_standard` flag,
/// the Critical band's today (design 67f17da0 D2)? `false` when the
/// tree's registry cannot name its band, which its own tests refuse.
pub(crate) fn outranks_standard(p: Priority) -> bool {
    priority::band_of(p).is_ok_and(|band| band.outranks_standard)
}

/// `(inside)` with the row's run reading: inside the brackets when the
/// claim is worked or unread, after them, loud, when it is stalled. No
/// reading prints the brackets as they always were.
pub(crate) fn with_run(inside: &str, row: &Value) -> String {
    match row_run(row).map(run_reading) {
        None => format!("({inside})"),
        Some((true, words)) => format!("({inside}) {words}"),
        Some((false, words)) => format!("({inside}, {words})"),
    }
}

/// The open-car reading shared by every section that prints a claim.
/// `whole` maps an item to its carrying car's clause; `partial` maps an
/// item to component clauses keyed by car id. `unread` means the car
/// relation could not be read, not that no car carries the item.
#[derive(Debug, Default)]
pub(crate) struct Carried {
    pub(crate) whole: std::collections::BTreeMap<String, String>,
    pub(crate) partial:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    pub(crate) unread: bool,
}

impl Carried {
    #[cfg(test)]
    fn new() -> Self {
        Self::default()
    }
    pub(crate) fn has_partial(&self, packet: &str) -> bool {
        self.partial
            .get(packet)
            .is_some_and(|parts| !parts.is_empty())
    }

    pub(crate) fn partial_note(&self, packet: &str) -> String {
        let Some(parts) = self.partial.get(packet).filter(|parts| !parts.is_empty()) else {
            return String::new();
        };
        let states = parts
            .iter()
            .map(|(id, state)| format!("{}: {state}", id8(id)))
            .collect::<Vec<_>>()
            .join("; ");
        format!(" — PARTIAL components ({}): {states}", parts.len())
    }

    pub(crate) fn remaining_tally(n: usize) -> String {
        match n {
            0 => String::new(),
            n => format!(
                " — {n} remaining parent claim(s) with no working run beside open partial components"
            ),
        }
    }

    fn unknown_tally(&self, n: usize) -> String {
        if self.unread && n > 0 {
            format!(" — {n} claim(s) with no working run: car relation UNKNOWN")
        } else {
            String::new()
        }
    }

    /// A partial car names one component, never the disposition or
    /// staffing of the remaining parent step (477f9d1f).
    pub(crate) fn step_reading(&self, packet: &str, inside: &str, row: &Value) -> String {
        self.with_relation(packet, &with_run(inside, row))
    }

    /// Annotate the complete step reading, including its dispatch
    /// judgment where the board supplies one (review b9d5de35).
    pub(crate) fn with_relation(&self, packet: &str, reading: &str) -> String {
        if self.unread {
            return format!("car relation UNKNOWN: cars unread; step reading: {reading}");
        }
        if self.has_partial(packet) {
            format!(
                "remaining parent work: {reading}{}",
                self.partial_note(packet)
            )
        } else {
            reading.to_string()
        }
    }
}

/// What a car says for this packet, where one carries it.
///
/// WHY (backlog e7f3ed8c). Measured 2026-10-10: most urgent items the
/// board called `STALLED: claimed, nobody on it` (1e50e66b, dea2236f,
/// 44b2087e, 167a877c, ce72aea9, 50708d76, dda26693, …) had a car parked
/// HELD at the dock, waiting on an operator's review and release. Their
/// runs had landed on the green and closed, so the server's reading was
/// honestly `no-run` — and the board sent the reader to re-dispatch work
/// that was waiting on a release. MY WORK already printed the car; this
/// is the same answer read in OUTRANKS and NEEDS YOU, so a claim reads
/// carried in every section or in none.
fn car_for<'a>(carried: &'a Carried, packet: &str) -> Option<&'a str> {
    carried.whole.get(packet).map(String::as_str)
}

/// A header's count of the rows a car carries, beside its STALLED count,
/// so a smaller stalled number says where the rest went.
fn carried_tally(n: usize) -> String {
    match n {
        0 => String::new(),
        n => format!(" — {n} carried by a car"),
    }
}

/// Each band holding more open backlog items than its `max_open`, as
/// `Critical 12/10` (design fe4a08fc D3); empty when none does.
fn over_limit(rows: &[Value]) -> String {
    let Ok(bands) = priority::bands() else {
        return String::new();
    };
    bands
        .all()
        .iter()
        .filter_map(|band| {
            let max = usize::from(band.max_open?);
            let held = rows
                .iter()
                .filter(|r| s(r, "kind") == "backlog-item")
                .filter_map(|r| priority::on_wire(&r["priority"]))
                .filter(|p| bands.band_of(p.number()).is_ok_and(|b| b.name == band.name))
                .count();
            (held > max).then(|| format!(" — {} {held}/{max}, over its limit", band.label))
        })
        .collect()
}

/// OUTRANKS REGULAR ORDER — every open packet whose priority drains
/// before standard, oldest first, where it stands.
pub(crate) fn outranks_lines(map: &Value, carried: &Carried) -> Vec<String> {
    let rows = match map.get("outranks") {
        Some(Value::Array(rows)) => rows,
        _ => {
            return vec![
                "  OUTRANKS REGULAR ORDER — unread: the regions read carried no `outranks` \
                 (a server older than design ea906603, or its read failed)"
                    .to_string(),
            ];
        }
    };
    if rows.is_empty() {
        return vec!["  OUTRANKS REGULAR ORDER — nothing outranks regular order".to_string()];
    }
    // Each row's priority read through the one reader (car 2b-1 of design
    // 67f17da0), tallied by the word it stores.
    let count = |p: Priority| {
        rows.iter()
            .filter(|r| priority::on_wire(&r["priority"]) == Some(p))
            .count()
    };
    let tally: Vec<String> = [Priority::Emergency, Priority::Urgent]
        .into_iter()
        .filter_map(|p| match count(p) {
            0 => None,
            n => Some(format!("{n} {p}")),
        })
        .collect();
    let car = |r: &Value| car_for(carried, s(r, "id"));
    // A claim a car carries is the car's, not stalled (backlog e7f3ed8c).
    let stalled = rows
        .iter()
        .filter(|r| {
            !carried.unread
                && !carried.has_partial(s(r, "id"))
                && car(r).is_none()
                && r.get("at").is_some_and(stalled)
        })
        .count();
    let carried_n = rows.iter().filter(|r| car(r).is_some()).count();
    let remaining = rows
        .iter()
        .filter(|r| {
            !carried.unread
                && car(r).is_none()
                && carried.has_partial(s(r, "id"))
                && r.get("at").is_some_and(self::stalled)
        })
        .count();
    let undispatchable = rows
        .iter()
        .filter(|r| {
            r.get("at")
                .and_then(|a| a.get("dispatch"))
                .is_some_and(|d| s(d, "state") == "undispatchable")
        })
        .count();
    let mut out = vec![format!(
        "  OUTRANKS REGULAR ORDER — {} ({}), oldest first{}{}{}{}{}{}",
        rows.len(),
        tally.join(", "),
        over_limit(rows),
        match stalled {
            0 => String::new(),
            n => format!(" — {n} STALLED: claimed, nobody on it"),
        },
        match undispatchable {
            0 => String::new(),
            n => format!(" — {n} UNDISPATCHABLE: ready, nothing can dispatch it"),
        },
        carried_tally(carried_n),
        Carried::remaining_tally(remaining),
        carried.unknown_tally(
            rows.iter()
                .filter(|r| car(r).is_none() && r.get("at").is_some_and(self::stalled))
                .count()
        ),
    )];
    for r in rows {
        let age = r
            .get("age_minutes")
            .and_then(Value::as_i64)
            .map_or_else(|| "age ?".to_string(), span);
        let at = match r.get("at") {
            Some(a) if a.is_object() => {
                let slug = a
                    .get("slug")
                    .and_then(Value::as_str)
                    .unwrap_or(s(a, "title"));
                let who = a
                    .get("assignee_id")
                    .and_then(Value::as_str)
                    .unwrap_or("unassigned");
                let status = s(a, "status");
                // WHETHER ANYONE IS ON IT (backlog 8e9d3723): the
                // server's reading of the open run on a claimed step. A
                // server that sends none prints the line as it always did.
                // WHETHER ANYTHING CAN DISPATCH IT (backlog e2519eca):
                // the server's reading of a ready step with no agent
                // block that no person holds, naming the row to fix.
                let dispatch = a.get("dispatch").filter(|d| d.is_object());
                // WHETHER A CAR CARRIES IT (backlog e7f3ed8c): the car's
                // clause, MY WORK's words, wins over the run reading.
                match car(r) {
                    Some(state) => format!(
                        "at {slug} ({status}, {who}) {state}{}",
                        carried.partial_note(s(r, "id"))
                    ),
                    None => {
                        let reading = match row_run(a) {
                            Some(_) => with_run(&format!("{status}, {who}"), a),
                            None => match dispatch {
                                None => format!("({status}, {who})"),
                                Some(d) if s(d, "state") == "undispatchable" => format!(
                                    "({status}, {who}) UNDISPATCHABLE: {} v{} declares no \
                             agent block on {slug} and no person holds it",
                                    s(d, "kind"),
                                    d.get("version")
                                        .and_then(Value::as_i64)
                                        .map_or_else(|| "?".to_string(), |v| v.to_string()),
                                ),
                                Some(_) => format!("({status}, {who}, dispatch unread)"),
                            },
                        };
                        format!("at {slug} {}", carried.with_relation(s(r, "id"), &reading))
                    }
                }
            }
            _ => "no workable step".to_string(),
        };
        out.push(format!(
            "    {} {} {} {} — {age}, {at}",
            // Word or number, as served (design 67f17da0 D3).
            priority::spelt(&r["priority"]).unwrap_or_default(),
            s(r, "kind"),
            id8(s(r, "id")),
            clip(s(r, "title")),
        ));
    }
    out
}

/// NEEDS YOU — the viewer's personal queue: the count,
/// whom it was read for, and the first few rows, urgent first then
/// oldest. MY WORK, further down, lists every row.
pub(crate) fn needs_you_lines(read: &Result<Value, String>, carried: &Carried) -> Vec<String> {
    let body = match read {
        Err(why) => return vec![format!("  NEEDS YOU — unread: {why}")],
        Ok(body) => body,
    };
    let rows: Vec<&Value> = body
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let who = for_whom(body);
    if rows.is_empty() {
        // No rows of a cut answer is not an empty queue (backlog 9061a253).
        return vec![match for_me_cut(body) {
            Some(why) => format!("  NEEDS YOU — unread for {who}: {why}"),
            None => format!("  NEEDS YOU — nothing: no ready/active step is for {who}"),
        }];
    }
    let rank = priority_rank;
    let car = |r: &Value| car_for(carried, s(r, "job_id"));
    // A claim a car carries is the car's, not stalled (backlog e7f3ed8c).
    let stalled_here = |r: &Value| car(r).is_none() && stalled(r);
    let mut sorted = rows.clone();
    // Stable: the server's order (admission) survives within a rank, and
    // a stalled claim leads its rank (backlog e2519eca item 2) — it is
    // work the queue says is in hand and nobody is doing.
    sorted.sort_by_key(|r| (rank(r), !stalled_here(r)));
    // What outranks regular order is the band's flag on the number
    // (backlog 9ca42fe5): a 750 is Critical, a 650 is not.
    let urgent = rows
        .iter()
        .filter(|r| outranks_standard(priority_of(r)))
        .count();
    let stalled_n = rows
        .iter()
        .filter(|r| !carried.unread && !carried.has_partial(s(r, "job_id")) && stalled_here(r))
        .count();
    let carried_n = rows.iter().filter(|r| car(r).is_some()).count();
    let remaining = rows
        .iter()
        .filter(|r| !carried.unread && carried.has_partial(s(r, "job_id")) && stalled_here(r))
        .count();
    let mut out = vec![format!(
        "  NEEDS YOU — {} ready/active step(s) for {who}{}{}{}{}{}",
        rows.len(),
        match urgent {
            0 => String::new(),
            n => format!(", {n} outranking regular order"),
        },
        match stalled_n {
            0 => String::new(),
            n => format!(" — {n} STALLED: claimed, nobody on it"),
        },
        carried_tally(carried_n),
        Carried::remaining_tally(remaining),
        carried.unknown_tally(rows.iter().filter(|r| stalled_here(r)).count()),
    )];
    // A cut queue says so beside its count (backlog 09074ada): the
    // count above is the rows read, not the queue.
    if let Some(why) = for_me_cut(body) {
        out.push(format!(
            "    CUT: {why}; the count above is not the whole queue"
        ));
    }
    for r in sorted.iter().take(NEEDS_YOU_ROWS) {
        let flag = if drains_ahead_of_standard(r) {
            format!("{} ", priority::spelt(&r["priority"]).unwrap_or_default())
        } else {
            String::new()
        };
        out.push(format!(
            "    {flag}{} {} {} {} {}",
            s(r, "workflow"),
            r.pointer("/step/spec_slug")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            id8(s(r, "job_id")),
            clip(s(r, "job_title")),
            match car(r) {
                Some(state) => format!("(since {}) {state}{}", s(r, "opened_on"), carried.partial_note(s(r, "job_id"))),
                None => carried.step_reading(s(r, "job_id"), &format!("since {}", s(r, "opened_on")), r),
            },
        ));
        // A release reserved for the viewer stands on somebody else's
        // review step, so its slug alone would misname the act.
        let wait = &r[boss_jobs::owned_wait_queue::ROW_KEY];
        if let (true, Some(on)) = (wait["release"].is_object(), wait["on"].as_str()) {
            out.push(format!("      waits on {on}"));
        }
    }
    if rows.len() > NEEDS_YOU_ROWS {
        out.push(format!(
            "    … {} more — MY WORK below lists every one",
            rows.len() - NEEDS_YOU_ROWS
        ));
    }
    out
}

/// Whom a `for=me` answer was read for, from its own `for` block: the
/// ids, then the roles.
pub(crate) fn for_whom(body: &Value) -> String {
    let ids = for_ids(body);
    let roles = for_roles(body);
    let who = match ids.as_slice() {
        [] => "nobody".to_string(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} (+ {})", rest.join(", ")),
    };
    match roles.as_slice() {
        [] => who,
        roles => format!("{who} or a role they hold ({})", roles.join(", ")),
    }
}

/// The ids a `for=me` answer was read for — the identities MY WORK's
/// overdue alarms are matched against.
pub(crate) fn for_ids(body: &Value) -> Vec<String> {
    for_list(body, "/for/ids")
}

/// The roles a `for=me` answer was read for — the audience a step's
/// `authority_role` is spelled in for the role-inclusive queue.
pub(crate) fn for_roles(body: &Value) -> Vec<String> {
    for_list(body, "/for/roles")
}

fn for_list(body: &Value, at: &str) -> Vec<String> {
    body.pointer(at)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// The page every `for=me` reader asks for: the server's `MAX_LIMIT`
/// (boss-jobs http/mod.rs), so a cut answer is the server's ceiling and
/// not a smaller page a reader chose.
pub(crate) const FOR_ME_LIMIT: usize = 1000;

/// The `for=me` read every reader makes: [`FOR_ME_LIMIT`] rows.
pub(crate) fn for_me_path() -> String {
    format!("/api/jobs/assignments?for=me&limit={FOR_ME_LIMIT}")
}

/// The value of `held=` that drops the role half of `for=me`, and the
/// one the answer echoes in its `for` block (backlog fa402f71).
pub(crate) const HELD_OWN: &str = "own";

/// The `for=me` read of the caller's OWN rows — its ids and aliases,
/// no role — at [`FOR_ME_LIMIT`].
pub(crate) fn own_path() -> String {
    format!("/api/jobs/assignments?for=me&held={HELD_OWN}&limit={FOR_ME_LIMIT}")
}

/// Why a `for=me` answer is NOT the caller's whole queue, or `None`
/// when it is (backlog 09074ada). The server says so in `truncated` and
/// counts `total` before its cut; a server older than that counted
/// `total` after it, so its answer is cut whenever its rows reached the
/// page. A reader that treats a cut answer as whole reports "none
/// nominated" with the caller's newest nominations past the cut — the
/// rows sort by admission, so those are exactly the ones dropped.
pub(crate) fn for_me_cut(body: &Value) -> Option<String> {
    let shown = body
        .get("data")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let total = body.get("total").and_then(Value::as_u64);
    let cut = match body.get("truncated").and_then(Value::as_bool) {
        Some(flag) => flag || total.is_some_and(|t| t > shown as u64),
        None => shown >= FOR_ME_LIMIT || total.is_none_or(|t| t > shown as u64),
    };
    cut.then(|| match total {
        Some(t) if t > shown as u64 => {
            format!("{shown} of at least {t} rows shown — the answer was cut at its limit")
        }
        _ => format!(
            "{shown} rows shown and the answer was cut at its limit — how many more is unknown"
        ),
    })
}

/// A `for=me` answer, or why it is not one. A server older than the
/// read ignores the unknown `for` and answers the no-selector empty
/// queue — a well-formed `total: 0` — so an answer without its `for`
/// block is refused as unread rather than printed as "nothing".
pub(crate) fn for_me_answer(read: anyhow::Result<Option<Value>>) -> Result<Value, String> {
    match read {
        Err(e) => Err(format!("GET /api/jobs/assignments?for=me: {e}")),
        Ok(None) => Err("GET /api/jobs/assignments?for=me answered nothing".to_string()),
        Ok(Some(body)) if body.get("for").is_some_and(Value::is_object) => Ok(body),
        Ok(Some(_)) => Err(
            "GET /api/jobs/assignments?for=me answered without its `for` block — a server \
             older than design ea906603, whose empty answer would be a guess"
                .to_string(),
        ),
    }
}

/// The caller's OWN rows, read whole by [`read_queue`] (backlog
/// fa402f71). The urgent-first door counts only
/// rows assigned to the caller, yet it paged the whole role queue — 1452
/// rows for agent-claude-b on 2026-11-21 — and a write to any of them
/// between two pages refused every dispatch. Every answer must echo
/// `held: "own"`: a server older than the selector ignores it and answers
/// the whole queue, which would read as the own one.
pub(crate) async fn read_own<F, Fut>(get: F) -> Result<Value, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    read_queue(get, own_path(), Some(HELD_OWN)).await
}

/// The display needs a qualified snapshot even when the queue fits on
/// one page. Reuse the bounded paging reader without changing the
/// compatibility rules of dispatch's admission read.
pub(crate) async fn read_display_queue<F, Fut>(
    get: F,
    caller: &str,
    own: bool,
) -> Result<Value, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    let (path, held) = if own {
        (own_path(), Some(HELD_OWN))
    } else {
        (for_me_path(), None)
    };
    let get = &get;
    read_queue(
        |path| async move {
            let (path, offset) = match path.rsplit_once("&offset=") {
                Some((_, offset)) => (path.clone(), offset.parse::<u64>()?),
                None => (format!("{path}&offset=0"), 0),
            };
            let body = get(path.clone())
                .await?
                .ok_or_else(|| anyhow::anyhow!("GET {path} answered nothing"))?;
            validate_display_page(&body, caller, own, offset)
                .ok_or_else(|| anyhow::anyhow!("GET {path} returned an invalid assignment page"))?;
            Ok(Some(body))
        },
        path,
        held,
    )
    .await
}

fn distinct_strings(values: &[String]) -> bool {
    let mut seen = std::collections::HashSet::new();
    values
        .iter()
        .all(|v| !v.trim().is_empty() && seen.insert(v))
}

fn validate_display_page(body: &Value, caller: &str, own: bool, offset: u64) -> Option<()> {
    let viewer = body.get("for")?;
    let who: boss_jobs::me::Me = serde_json::from_value(viewer.clone()).ok()?;
    let held = viewer.get("held").filter(|value| !value.is_null());
    let own_scope = held.and_then(Value::as_str) == Some(HELD_OWN) && who.roles.is_empty();
    // The caller is a MEMBER of the attested ids, not their first: the
    // login door rewrites a mapped alias to the registered agent's id
    // before resolve_me, so `ids[0]` is the canonical id and the alias
    // BOSS_ACTOR named follows it (review accec8a8: every personal and
    // shared section read "unread" as claude@algedonic.dev). Membership
    // still refuses an answer read for another viewer.
    if !who.ids.iter().any(|id| id == caller)
        || !distinct_strings(&who.ids)
        || !distinct_strings(&who.roles)
        || (own && !own_scope)
        || (!own && held.is_some())
    {
        return None;
    }

    let data = body.get("data")?.as_array()?;
    let total = body.get("total")?.as_u64()?;
    let end = offset.checked_add(data.len() as u64)?;
    let more = end < total;
    let snapshot = body.get("snapshot")?.as_str()?;
    if body.get("offset")?.as_u64()? != offset
        || body.get("limit")?.as_u64()? != FOR_ME_LIMIT as u64
        || body.get("has_more")?.as_bool()? != more
        || body.get("truncated")?.as_bool()? != (more || offset > 0)
        || snapshot.len() != 64
        || !snapshot.bytes().all(|b| b.is_ascii_hexdigit())
        || data.len() as u64 != total.checked_sub(offset)?.min(FOR_ME_LIMIT as u64)
    {
        return None;
    }

    let mut seen = std::collections::HashSet::new();
    for row in data {
        let job = row.get("job_id")?.as_str()?;
        let id = row.pointer("/step/id")?.as_str()?;
        let status = row.pointer("/step/status")?.as_str()?;
        let assignee = row
            .pointer("/step/assignee_id")
            .filter(|value| !value.is_null());
        if job.is_empty()
            || !job.is_ascii()
            || id.is_empty()
            || !seen.insert(id)
            || row.pointer("/step/job_id")?.as_str()? != job
            || !matches!(status, "ready" | "active")
            || assignee.is_some_and(|value| value.as_str().is_none_or(str::is_empty))
        {
            return None;
        }
        let (holder, authority) = assignment_reading(row, &who.ids, &who.roles);
        if holder == Holder::Caller || waits_on_caller(row, &who.ids) {
            continue;
        }
        // The broad reader preserves role visibility into a peer's
        // active work. A ready step already nominated to a peer has
        // never been part of that role queue.
        if own
            || (holder == Holder::Other && status != "active")
            || !matches!(authority, Authority::Held(_))
        {
            return None;
        }
    }
    Some(())
}

fn assignment_reading<'a>(
    row: &'a Value,
    ids: &[String],
    roles: &[String],
) -> (Holder, Authority<'a>) {
    audience::reading(
        &row["step"]["metadata"],
        row.pointer("/step/assignee_id").and_then(Value::as_str),
        |holder| ids.iter().any(|id| id == holder),
        |role| roles.iter().any(|held| held == role),
    )
}

pub(crate) fn personal_assignment(row: &Value, ids: &[String]) -> bool {
    assignment_reading(row, ids, &[]).0 == Holder::Caller || waits_on_caller(row, ids)
}

/// The server also routes a ready proof to the owner of the act it
/// waits on, and a held car's open review to the person its release is
/// reserved for (backlog ee9a627a), each preserving the step's original
/// assignee.
fn waits_on_caller(row: &Value, ids: &[String]) -> bool {
    let proof = row["step"]["status"] == "ready" && row["step"]["spec_slug"] == "proven";
    let release = row["step"]["spec_slug"] == boss_jobs::car::REVIEW_SLUG
        && row[boss_jobs::owned_wait_queue::ROW_KEY]["release"].is_object();
    row["workflow"] == "ship-a-change"
        && (proof || release)
        && row[boss_jobs::owned_wait_queue::ROW_KEY]["car"] == row["job_id"]
        && row[boss_jobs::owned_wait_queue::ROW_KEY]["owner"]
            .as_str()
            .is_some_and(|owner| ids.iter().any(|id| id == owner))
        && row[boss_jobs::owned_wait_queue::ROW_KEY]["on"]
            .as_str()
            .is_some_and(|act| !act.trim().is_empty())
}

/// One `for=me` queue at `path`, whole — complete caller assignments,
/// not the first page presented as an inbox — every answer of it
/// echoing `held` in its `for` block when one is asked for. Old servers
/// remain usable for whole answers; a cut requires explicit paging
/// metadata. Bind all pages to one visible-queue snapshot, read again
/// from the start when it drifts (up to [`FOR_ME_ATTEMPTS`] reads), and
/// fail on repeats, unsupported paging or an exhausted read budget.
pub(crate) async fn read_queue<F, Fut>(
    get: F,
    path: String,
    held: Option<&str>,
) -> Result<Value, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    let answer = |read| {
        let body = for_me_answer(read)?;
        match held {
            Some(want) if body.pointer("/for/held").and_then(Value::as_str) != Some(want) => {
                Err(format!(
                    "GET {path} answered without echoing held={want} in its `for` block — a \
                     server older than backlog fa402f71, whose answer is the whole queue"
                ))
            }
            _ => Ok(body),
        }
    };
    let first = answer(get(path.clone()).await)?;
    let Some(cut) = for_me_cut(&first) else {
        return Ok(first);
    };
    let refused = |why: &str| format!("the queue answer is cut: {cut}; assignment paging {why}");
    // A queue written between its pages is read again from offset 0, a
    // bounded number of times: the conductor's ~1075-row queue is written
    // several times a minute and refused every dispatch on the first
    // drift (backlog 9e8934db). Only drift is re-read; every other
    // refusal below is a fact about the server and stays immediate.
    'attempt: for _ in 0..FOR_ME_ATTEMPTS {
        let mut rows = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut identity: Option<(Value, u64, String)> = None;
        for _ in 0..128 {
            let offset = rows.len() as u64;
            let page = answer(get(format!("{path}&offset={offset}")).await)?;
            if page.get("offset").and_then(Value::as_u64) != Some(offset) {
                return Err(refused(
                    "did not echo the requested offset — unsupported or ignored",
                ));
            }
            let total = page
                .get("total")
                .and_then(Value::as_u64)
                .ok_or_else(|| refused("has no total"))?;
            let snapshot = page
                .get("snapshot")
                .and_then(Value::as_str)
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| refused("has no visible-queue snapshot"))?;
            let current = (page["for"].clone(), total, snapshot.to_string());
            match &identity {
                Some(want) if *want != current => continue 'attempt,
                None => identity = Some(current),
                _ => {}
            }
            let data = page
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| refused("has no rows"))?;
            let more = page
                .get("has_more")
                .and_then(Value::as_bool)
                .ok_or_else(|| refused("does not state has_more"))?;
            if data.len() > FOR_ME_LIMIT || (more && data.is_empty()) {
                return Err(refused("exceeded its page bound or made no progress"));
            }
            for row in data {
                let job = row
                    .get("job_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| refused("row has no packet id"))?;
                let step = row
                    .pointer("/step/id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| refused("row has no step id"))?;
                if !seen.insert((job.to_string(), step.to_string())) {
                    return Err(refused("repeated a step — cannot establish completeness"));
                }
            }
            rows.extend(data.iter().cloned());
            if rows.len() as u64 > total || more != ((rows.len() as u64) < total) {
                return Err(refused("row count disagrees with total or has_more"));
            }
            if !more {
                let mut whole = page;
                whole["data"] = Value::Array(rows);
                whole["truncated"] = Value::Bool(false);
                whole["offset"] = Value::from(0);
                return Ok(whole);
            }
        }
        return Err(refused(
            "exhausted its 128-page budget; nothing establishes a whole queue",
        ));
    }
    Err(refused(&format!(
        "changed its queue snapshot or caller between pages on each of \
         {FOR_ME_ATTEMPTS} attempts"
    )))
}

/// How many times [`read_queue`] reads a queue whole before a write
/// between its pages is a refusal (backlog 9e8934db).
const FOR_ME_ATTEMPTS: usize = 3;

/// NEXT UP — the IT department's upcoming events, as the server folded
/// them: timed rows soonest first (UTC, and how long until), then the
/// rows with no time and why, then the sources it could not read.
pub(crate) fn next_up_lines(map: &Value, fallback_now: DateTime<Utc>) -> Vec<String> {
    let rows = match map.get("next_up") {
        Some(Value::Array(rows)) => rows,
        _ => {
            return vec![
                "  NEXT UP — unread: the regions read carried no `next_up` (a server older \
                 than design ea906603)"
                    .to_string(),
            ];
        }
    };
    if rows.is_empty() {
        return vec!["  NEXT UP — nothing scheduled or expected".to_string()];
    }
    let now = payload_now(map, fallback_now);
    let timed = rows
        .iter()
        .filter(|r| r.get("at").is_some_and(Value::is_string))
        .count();
    let mut out = vec![format!(
        "  NEXT UP — {timed} timed event(s), UTC, soonest first"
    )];
    for r in rows {
        let unread = r.get("unread").and_then(Value::as_str);
        let at = r
            .get("at")
            .and_then(Value::as_str)
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc));
        let tilde = if r.get("estimate").and_then(Value::as_bool) == Some(true) {
            "~"
        } else {
            " "
        };
        let when = match (unread, at) {
            (Some(_), _) => "      ?          ".to_string(),
            (None, None) => "      --:--      ".to_string(),
            (None, Some(t)) => {
                let clock = if t.date_naive() == now.date_naive() {
                    t.format("%H:%MZ").to_string()
                } else {
                    t.format("%a %H:%MZ").to_string()
                };
                format!(
                    "{tilde}{clock:>10} {:>6}",
                    format!("in {}", span((t - now).num_minutes()))
                )
            }
        };
        let tail = match unread {
            Some(why) => format!("UNREAD: {why}"),
            None => s(r, "basis").to_string(),
        };
        out.push(format!(
            "    {when}  {:<12} {} — {tail}",
            s(r, "kind"),
            s(r, "title"),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    /// Car 2b-1 of design 67f17da0 (backlog 9ca42fe5): the drain rank
    /// reads the row's priority through `boss_core::priority`, so every
    /// stored word ranks as the number it migrates to (D6), and a row
    /// with no priority or an unknown one as standard. A band's name
    /// ranks as that band's default, as the wire stores it (D4, car
    /// b12e7aaa: until then `high` was this test's unknown word, and
    /// gate a18401a0 went red on it reading 500).
    #[test]
    fn the_drain_rank_reads_every_stored_word_as_its_number() {
        let row = |p: serde_json::Value| serde_json::json!({ "priority": p });
        for (p, want) in [
            (serde_json::json!("emergency"), 900),
            (serde_json::json!("urgent"), 800),
            (serde_json::json!("standard"), 200),
            (serde_json::json!("scheduled"), 100),
            (serde_json::json!("critical"), 800),
            (serde_json::json!("high"), 500),
            (serde_json::json!("elevated"), 200),
            (serde_json::Value::Null, 200),
        ] {
            let rank = super::priority_rank(&row(p.clone()));
            assert_eq!(rank, std::cmp::Reverse(want), "{p}");
        }
        assert_eq!(
            super::priority_rank(&serde_json::Value::Null),
            std::cmp::Reverse(200)
        );
    }

    /// The front of a line is the band's: a 750 is Critical (floor 700)
    /// and outranks standard as urgent does; a 650 is High and does not
    /// (backlog 9ca42fe5, note_rank_readers_left).
    #[test]
    fn what_outranks_standard_is_the_bands_flag_read_off_the_number() {
        let p = |n: u16| boss_core::job::Priority::try_from(n).expect("in range");
        assert!(super::outranks_standard(p(750)));
        assert!(super::outranks_standard(boss_core::job::Priority::Urgent));
        assert!(super::outranks_standard(
            boss_core::job::Priority::Emergency
        ));
        assert!(!super::outranks_standard(p(650)));
        assert!(!super::outranks_standard(
            boss_core::job::Priority::Standard
        ));
        assert!(!super::outranks_standard(
            boss_core::job::Priority::Scheduled
        ));
    }

    /// Readers before writers (backlog 9ca42fe5, review 7014e0c5 of car
    /// b1a0a277, note_rank_readers_left): the drain rank reads the NUMBER,
    /// higher first, as the station comparator has since b1a0a277. On
    /// the old four-step rank a 650 ranked level with a 200 and a 750
    /// level with standard, so MY WORK, orient and the dock walk would
    /// have disagreed with `dispatch --next` on the first such packet.
    #[test]
    fn the_drain_rank_reads_the_number_higher_first() {
        let rank =
            |p: serde_json::Value| super::priority_rank(&serde_json::json!({ "priority": p }));
        assert!(rank(serde_json::json!(650)) < rank(serde_json::json!(200)));
        assert!(rank(serde_json::json!(750)) < rank(serde_json::json!(650)));
        assert!(rank(serde_json::json!("urgent")) < rank(serde_json::json!(750)));
        // Scheduled drains after standard, as the station does (D1).
        assert!(rank(serde_json::json!("standard")) < rank(serde_json::json!("scheduled")));
        assert_eq!(
            rank(serde_json::json!(200)),
            rank(serde_json::json!("standard"))
        );
        // A band's name drains by its default: high (500) ahead of
        // standard, behind a 650 (D4, car b12e7aaa).
        assert!(rank(serde_json::json!("high")) < rank(serde_json::json!("standard")));
        assert!(rank(serde_json::json!(650)) < rank(serde_json::json!("high")));
        // No priority, or one that is neither a word, a band name nor
        // a number in range, ranks standard: ordering decides who goes
        // first.
        for unread in [
            serde_json::Value::Null,
            serde_json::json!("elevated"),
            serde_json::json!(1001),
        ] {
            assert_eq!(
                rank(unread.clone()),
                rank(serde_json::json!("standard")),
                "{unread}"
            );
        }
    }

    #[tokio::test]
    async fn assignment_paging_rejects_ignored_offsets_drift_repeats_and_no_progress() {
        for (case, expected) in [
            ("ignored", "echo"),
            ("changed", "changed"),
            ("repeated", "repeated"),
            ("count", "count"),
            ("empty", "progress"),
        ] {
            let row = |id: &str| serde_json::json!({"job_id": "j", "step": {"id": id}});
            let who = serde_json::json!({"ids": ["me"], "roles": []});
            let cut = serde_json::json!({"for": who, "data": [row("one")], "total": 2, "truncated": true});
            let first = serde_json::json!({"for": who, "data": [row("one")], "total": 2, "offset": 0, "has_more": true, "snapshot": "a".repeat(64)});
            let mut last = serde_json::json!({"for": who, "data": [row("two")], "total": 2, "offset": 1, "has_more": false, "snapshot": "a".repeat(64)});
            match case {
                "changed" => last["snapshot"] = serde_json::json!("b".repeat(64)),
                "repeated" => last["data"] = serde_json::json!([row("one")]),
                "count" => last["has_more"] = serde_json::json!(true),
                "empty" => {
                    last["data"] = serde_json::json!([]);
                    last["has_more"] = serde_json::json!(true);
                }
                _ => {}
            }
            let result = super::read_queue(
                |path: String| {
                    let answer = if case == "ignored" || !path.contains("offset=") {
                        cut.clone()
                    } else if path.ends_with("offset=0") {
                        first.clone()
                    } else {
                        last.clone()
                    };
                    std::future::ready(Ok(Some(answer)))
                },
                super::for_me_path(),
                None,
            )
            .await;
            assert!(
                result.as_ref().is_err_and(|e| e.contains(expected)),
                "{case}: {result:?}"
            );
        }
    }

    /// Backlog 9e8934db: the conductor's queue spans two pages and is
    /// written several times a minute, so a write between its pages
    /// refused every dispatch. A drifted read starts again from offset 0;
    /// a queue that drifts on every attempt is refused naming the count.
    #[tokio::test]
    async fn assignment_paging_rereads_a_queue_written_between_pages() {
        for (writes, whole) in [(1usize, true), (usize::MAX, false)] {
            let row = |id: &str| serde_json::json!({"job_id": "j", "step": {"id": id}});
            let who = serde_json::json!({"ids": ["me"], "roles": []});
            let cut = serde_json::json!({"for": who, "data": [row("one")], "total": 2, "truncated": true});
            let page = |v: u32, offset: usize| {
                let rows = [row("one"), row(&format!("two-{v}"))];
                serde_json::json!({"for": who, "data": [rows[offset].clone()], "total": 2, "offset": offset, "has_more": offset == 0, "snapshot": format!("{v:x}").repeat(64)})
            };
            let version = std::cell::Cell::new(0u32);
            let firsts = std::cell::Cell::new(0usize);
            let result = super::read_queue(
                |path: String| {
                    let answer = if !path.contains("offset=") {
                        cut.clone()
                    } else if path.ends_with("offset=0") {
                        firsts.set(firsts.get() + 1);
                        let answer = page(version.get(), 0);
                        // A write lands between this page and the next.
                        if firsts.get() <= writes {
                            version.set(version.get() + 1);
                        }
                        answer
                    } else {
                        page(version.get(), 1)
                    };
                    std::future::ready(Ok(Some(answer)))
                },
                super::for_me_path(),
                None,
            )
            .await;
            if whole {
                let body = result.expect("a queue that settles is read whole");
                assert_eq!(body["data"], serde_json::json!([row("one"), row("two-1")]));
                assert_eq!(body["truncated"], serde_json::json!(false));
                assert_eq!(firsts.get(), 2, "one re-read after one drift");
            } else {
                let e = result.expect_err("a queue that never settles is refused");
                assert!(
                    e.contains("changed its queue snapshot or caller between pages")
                        && e.contains("3 attempts"),
                    "{e}"
                );
                assert_eq!(
                    firsts.get(),
                    3,
                    "exactly the bounded number of page-1 reads"
                );
            }
        }
    }
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-09-27T17:08:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn spans_read_as_the_board_says_them() {
        assert_eq!(span(-3), "now");
        assert_eq!(span(22), "22m");
        assert_eq!(span(120), "2h");
        assert_eq!(span(412), "6h52m");
        assert_eq!(span(5 * 24 * 60 + 7), "5d");
    }

    /// Past its limit a band says so in the header (design fe4a08fc D3);
    /// only backlog items count, so ten and an incident say nothing.
    #[test]
    fn a_band_past_its_limit_says_so_in_the_header() {
        let header = |items: usize| {
            let row = |kind: &str, n: usize| {
                json!({"id": format!("item-{n}"), "kind": kind, "title": "t",
                       "priority": 800, "age_minutes": 5, "at": null})
            };
            let mut rows: Vec<Value> = (0..items).map(|n| row("backlog-item", n)).collect();
            rows.push(row("incident", 99));
            outranks_lines(&json!({ "outranks": rows }), &Carried::new()).remove(0)
        };
        assert!(!header(10).contains("limit"), "{}", header(10));
        assert!(
            header(12).contains(" — Critical 12/10, over its limit"),
            "{}",
            header(12)
        );
    }

    #[test]
    fn outranks_prints_each_packet_oldest_first_and_says_none_in_words() {
        let map = json!({"outranks": [
            {"id": "4a56c797-aaaa", "kind": "backlog-item", "title": "Conductor merges on a red gate",
             "priority": "urgent", "age_minutes": 3 * 24 * 60,
             "at": {"slug": "triage", "title": "Measure the claim", "status": "ready", "assignee_id": null},
             "stations": ["backlog"]},
            {"id": "e1e2e3e4-bbbb", "kind": "incident", "title": "SoR dark", "priority": "emergency",
             "age_minutes": 12, "at": null, "stations": null}
        ]});
        let lines = outranks_lines(&map, &Carried::new());
        assert_eq!(
            lines[0],
            "  OUTRANKS REGULAR ORDER — 2 (1 emergency, 1 urgent), oldest first"
        );
        assert_eq!(
            lines[1],
            "    urgent backlog-item 4a56c797 Conductor merges on a red gate — 3d, at triage (ready, unassigned)"
        );
        assert_eq!(
            lines[2],
            "    emergency incident e1e2e3e4 SoR dark — 12m, no workable step"
        );
        assert_eq!(
            outranks_lines(&json!({"outranks": []}), &Carried::new()),
            vec!["  OUTRANKS REGULAR ORDER — nothing outranks regular order"]
        );
        // An older server, or a failed read: unread, never "nothing".
        for map in [json!({}), json!({"outranks": null})] {
            let l = outranks_lines(&map, &Carried::new());
            assert!(l[0].contains("unread"), "{l:?}");
        }
    }

    /// A CLAIMED STEP SAYS WHETHER ANYONE IS ON IT (backlog 8e9d3723):
    /// `at build (active, agent-claude)` was printed alike for an item a
    /// builder was on and for five whose claims had outlived their
    /// sessions, so every drain session read them as in hand. Each state
    /// the server sends reads differently, the two stalled ones say
    /// STALLED, and the header counts them; a server that sends no `run`
    /// prints the line as before.
    #[test]
    fn a_claimed_step_names_its_run_or_says_it_is_stalled() {
        let row = |id: &str, run: Value| {
            json!({"id": id, "kind": "backlog-item", "title": "An item", "priority": "urgent",
                   "age_minutes": 60,
                   "at": {"slug": "build", "title": "Build", "status": "active",
                          "assignee_id": "agent-claude", "run": run}, "stations": []})
        };
        let mut older = row("55555555-eeee", Value::Null);
        older["at"].as_object_mut().unwrap().remove("run");
        let map = json!({"outranks": [
            row("11111111-aaaa", json!({"state": "building", "run": "086d9793-92d8-402f"})),
            row("22222222-bbbb", json!({"state": "never-started", "run": "f58a081d-4ce8", "age_minutes": 37 * 60})),
            row("33333333-cccc", json!({"state": "no-run"})),
            row("44444444-dddd", json!({"state": "unread"})),
            older,
            // Inside its worker's start bound (backlog 57326714): not
            // stalled, and not counted as such.
            row("66666666-ffff", json!({"state": "starting", "run": "0ccf6dab-4bd0", "age_minutes": 5, "expect_minutes": 15})),
            row("77777777-abab", json!({"state": "starting", "run": "1a2b3c4d-5e6f", "age_minutes": 0, "expect_minutes": 15})),
        ]});
        let lines = outranks_lines(&map, &Carried::new());
        assert_eq!(
            lines[0],
            "  OUTRANKS REGULAR ORDER — 7 (7 urgent), oldest first — 2 STALLED: claimed, nobody on it"
        );
        let tail = |l: &str| l.split(" — ").nth(1).unwrap_or_default().to_string();
        assert_eq!(
            tail(&lines[1]),
            "1h, at build (active, agent-claude, run 086d9793)"
        );
        assert_eq!(
            tail(&lines[2]),
            "1h, at build (active, agent-claude) STALLED: run f58a081d briefed 1d ago, never started"
        );
        assert_eq!(
            tail(&lines[3]),
            "1h, at build (active, agent-claude) STALLED: claimed, no open run"
        );
        assert_eq!(
            tail(&lines[4]),
            "1h, at build (active, agent-claude, run unread)"
        );
        assert_eq!(tail(&lines[5]), "1h, at build (active, agent-claude)");
        assert_eq!(
            tail(&lines[6]),
            "1h, at build (active, agent-claude, run 0ccf6dab starting: briefed 5m ago, 15m allowed)"
        );
        assert_eq!(
            tail(&lines[7]),
            "1h, at build (active, agent-claude, run 1a2b3c4d starting: briefed just now, 15m allowed)"
        );
    }

    /// A DELIVERED REVIEW IS NOT STALLED (backlog 06a6a11a): the server
    /// reads `delivered` when the run a review step names recorded its
    /// verdict at the step's head and closed. Orient printed exactly
    /// those cars `STALLED: claimed, no open run`; the words now name the
    /// run, the verdict, the head and what the car waits on, and no
    /// header counts them stalled.
    #[test]
    fn a_delivered_review_names_its_verdict_and_what_it_waits_on() {
        let reading = |run: Value| run_reading(&run);
        assert_eq!(
            reading(json!({"state": "delivered", "run": "950a5222-7d8c-4ade",
                           "verdict": "changes", "head": "1152416e7552a88f91f1"})),
            (
                false,
                "run 950a5222 delivered CHANGES at 1152416e, awaits repair".to_string()
            )
        );
        assert_eq!(
            reading(json!({"state": "delivered", "run": "e4114ab0-c60a-4c84",
                           "verdict": "release", "head": "36370f8e517616a7d2ac"})),
            (
                false,
                "run e4114ab0 delivered RELEASE at 36370f8e, awaits boarding".to_string()
            )
        );
        let map = json!({"outranks": [
            {"id": "11111111-aaaa", "kind": "ship-a-change", "title": "A car", "priority": "urgent",
             "age_minutes": 60,
             "at": {"slug": "review", "title": "Open for review", "status": "active",
                    "assignee_id": "agent-codex",
                    "run": {"state": "delivered", "run": "950a5222-7d8c", "verdict": "changes",
                            "head": "1152416e7552"}},
             "stations": []}
        ]});
        let lines = outranks_lines(&map, &Carried::new());
        assert!(!lines[0].contains("STALLED"), "{lines:?}");
        assert!(!lines[1].contains("STALLED"), "{lines:?}");
    }

    #[test]
    fn a_delivered_release_names_the_hold_placed_after_it() {
        assert_eq!(
            run_reading(&json!({"state": "delivered", "run": "e4114ab0-c60a-4c84",
                                "verdict": "release", "head": "36370f8e517616a7d2ac",
                                "hold": "boarding refused"})),
            (
                false,
                "run e4114ab0 delivered RELEASE at 36370f8e, held (boarding refused)".to_string()
            )
        );
    }

    /// THE RUN LINE SAYS HOW ITS PACKET WAS CHOSEN (backlog c9dd306a):
    /// the server's run reading carries `selected_by` — `next` for a run
    /// `boss dispatch --next` took off a station, `named` for one whose
    /// caller named the packet — and every state that names a run
    /// prints it, under the run record's own key so the reader knows
    /// where the walk is. A reading without it prints as before.
    #[test]
    fn a_run_line_names_whether_the_queue_or_the_caller_chose_it() {
        let words = |run: Value| run_reading(&run).1;
        assert_eq!(
            words(json!({"state": "building", "run": "086d9793-92d8-402f", "selected_by": "next"})),
            "run 086d9793, selected_by next"
        );
        assert_eq!(
            words(
                json!({"state": "starting", "run": "0ccf6dab-4bd0", "age_minutes": 5,
                         "expect_minutes": 15, "selected_by": "named"})
            ),
            "run 0ccf6dab starting: briefed 5m ago, 15m allowed, selected_by named"
        );
        assert_eq!(
            words(json!({"state": "never-started", "run": "f58a081d-4ce8",
                         "age_minutes": 37 * 60, "selected_by": "next"})),
            "STALLED: run f58a081d briefed 1d ago, never started, selected_by next"
        );
        assert_eq!(
            words(json!({"state": "building", "run": "086d9793-92d8-402f"})),
            "run 086d9793"
        );
    }

    /// A RUN HANDED TO ITS GATE IS NOT A HELD BUILD (backlog 8edfe21c):
    /// the server reads `awaiting-verdict` for a run whose `building`
    /// ended `handed` with its verdict still open, and MY WORK, NEEDS
    /// YOU and OUTRANKS say the gate holds it, never `run <id>` — the
    /// words of a run at work, which a seat read as a build it had to
    /// finish before starting another (codex-factory turns 623-631).
    #[test]
    fn a_run_awaiting_its_gate_verdict_says_it_is_not_a_held_build() {
        assert_eq!(
            run_reading(&json!({"state": "awaiting-verdict", "run": "6f3f4525-a1b2-c3d4"})),
            (
                false,
                "run 6f3f4525 handed to its gate, awaiting the verdict: not a held build"
                    .to_string()
            )
        );
        assert_eq!(
            run_reading(
                &json!({"state": "awaiting-verdict", "run": "6f3f4525-a1b2", "selected_by": "next"})
            )
            .1,
            "run 6f3f4525 handed to its gate, awaiting the verdict: not a held build, selected_by next"
        );
    }

    /// A READY STEP NOTHING CAN DISPATCH SAYS SO (backlog e2519eca):
    /// ff309ce6 stood at `prove-delivery (ready, agent-claude)`, worded
    /// exactly like a step a dispatch would pick up, while `boss
    /// dispatch` refused it for want of an agent block. The line names
    /// the row to fix, the header counts it beside the stalled claims,
    /// an unread judgement says unread, and a server that sends no
    /// `dispatch` prints the line as before.
    #[test]
    fn a_ready_step_nothing_can_dispatch_is_named_undispatchable() {
        let row = |id: &str, slug: &str, status: &str, dispatch: Value| {
            json!({"id": id, "kind": "backlog-item", "title": "An item", "priority": "urgent",
                   "age_minutes": 60,
                   "at": {"slug": slug, "title": "Step", "status": status,
                          "assignee_id": "agent-claude", "run": null, "dispatch": dispatch},
                   "stations": []})
        };
        let mut claimed = row("44444444-dddd", "build", "active", Value::Null);
        claimed["at"]["run"] = json!({"state": "no-run"});
        let map = json!({"outranks": [
            row("11111111-aaaa", "prove-delivery", "ready",
                json!({"state": "undispatchable", "kind": "backlog-item", "version": 15})),
            row("22222222-bbbb", "triage", "ready", json!({"state": "unread"})),
            row("33333333-cccc", "build", "ready", Value::Null),
            claimed,
        ]});
        let lines = outranks_lines(&map, &Carried::new());
        assert_eq!(
            lines[0],
            "  OUTRANKS REGULAR ORDER — 4 (4 urgent), oldest first — 1 STALLED: claimed, \
             nobody on it — 1 UNDISPATCHABLE: ready, nothing can dispatch it"
        );
        let tail = |l: &str| l.split(" — ").nth(1).unwrap_or_default().to_string();
        assert_eq!(
            tail(&lines[1]),
            "1h, at prove-delivery (ready, agent-claude) UNDISPATCHABLE: backlog-item v15 \
             declares no agent block on prove-delivery and no person holds it"
        );
        assert_eq!(
            tail(&lines[2]),
            "1h, at triage (ready, agent-claude, dispatch unread)"
        );
        assert_eq!(tail(&lines[3]), "1h, at build (ready, agent-claude)");
    }

    fn for_me(rows: Value) -> Value {
        json!({
            "data": rows,
            "total": 0,
            "for": {"ids": ["claude@algedonic.dev", "agent-claude"], "roles": ["platform-admin"]}
        })
    }

    fn step_row(prio: &str, workflow: &str, slug: &str, title: &str, opened: &str) -> Value {
        json!({"job_id": "74569e94-9c5f", "job_title": title, "workflow": workflow,
               "priority": prio, "opened_on": opened,
               "step": {"id": format!("{slug}-{opened}"), "spec_slug": slug}})
    }

    #[test]
    fn personal_and_shared_assignment_pages_keep_their_own_audiences() {
        let assignees = [
            (None, false, false),
            (Some("agent-claude"), true, false),
            (Some("claude@algedonic.dev"), true, false),
            (Some("agent-peer"), false, true),
        ];
        let roles = [
            (json!({}), false),
            (json!({"authority_role":null}), false),
            (json!({"authority_role":""}), false),
            (json!({"authority_role":" "}), false),
            (json!({"authority_role":"platform-admin"}), true),
            (json!({"authority_role":"finance"}), false),
        ];
        for (assignee, personal, peer) in assignees {
            for (metadata, role_matches) in &roles {
                for status in ["ready", "active"] {
                    let mut page = for_me(json!([{
                        "job_id": "packet",
                        "step": { "id": "step", "job_id": "packet", "status": status,
                            "assignee_id": assignee, "metadata": metadata },
                    }]));
                    page["total"] = json!(1);
                    page["offset"] = json!(0);
                    page["limit"] = json!(FOR_ME_LIMIT);
                    page["has_more"] = json!(false);
                    page["truncated"] = json!(false);
                    page["snapshot"] = json!("a".repeat(64));
                    let expected_shared =
                        personal || (*role_matches && (!peer || status == "active"));
                    assert_eq!(
                        validate_display_page(&page, "agent-claude", false, 0).is_some(),
                        expected_shared,
                        "shared: {assignee:?}, {metadata}, {status}",
                    );
                    page["for"]["held"] = json!(HELD_OWN);
                    page["for"]["roles"] = json!([]);
                    assert_eq!(
                        validate_display_page(&page, "agent-claude", true, 0).is_some(),
                        personal,
                        "personal: {assignee:?}, {metadata}, {status}",
                    );
                }
            }
        }
    }

    #[test]
    fn needs_you_leads_with_what_outranks_and_names_whom_it_read_for() {
        let rows: Vec<Value> = (0..6)
            .map(|i| {
                step_row(
                    "standard",
                    "backlog-item",
                    "triage",
                    &format!("item {i}"),
                    &format!("2026-09-2{i}"),
                )
            })
            .chain([step_row(
                "urgent",
                "ship-a-change",
                "sign-off",
                "merge-tenant-main",
                "2026-09-26",
            )])
            .collect();
        let lines = needs_you_lines(&Ok(for_me(json!(rows))), &Carried::new());
        assert_eq!(
            lines[0],
            "  NEEDS YOU — 7 ready/active step(s) for claude@algedonic.dev (+ agent-claude) \
             or a role they hold (platform-admin), 1 outranking regular order"
        );
        assert_eq!(
            lines[1],
            "    urgent ship-a-change sign-off 74569e94 merge-tenant-main (since 2026-09-26)"
        );
        assert_eq!(
            lines[2],
            "    backlog-item triage 74569e94 item 0 (since 2026-09-20)"
        );
        assert_eq!(lines.len(), 1 + NEEDS_YOU_ROWS + 1, "{lines:#?}");
        assert!(lines.last().unwrap().contains("2 more"), "{lines:#?}");

        let empty = needs_you_lines(&Ok(for_me(json!([]))), &Carried::new());
        assert!(empty[0].starts_with("  NEEDS YOU — nothing"), "{empty:?}");
        let unread = needs_you_lines(&Err("HTTP 503".into()), &Carried::new());
        assert_eq!(unread, vec!["  NEEDS YOU — unread: HTTP 503"]);
    }

    /// Readers first (design 67f17da0 D3, 2026-12-08): OUTRANKS and NEEDS
    /// YOU print a row served with its priority as the NUMBER exactly as
    /// with the word. A string read printed an empty priority in front
    /// of the kind, so the board lost the word it ranked the row by.
    #[test]
    fn a_served_priority_number_prints_as_its_word_on_the_board() {
        let numbered = |p: &str| -> Value {
            let p: Priority = serde_json::from_value(json!(p)).expect("a stored word");
            json!(p.number())
        };
        let outranks = |a: Value, b: Value| {
            json!({"outranks": [
                {"id": "4a56c797-aaaa", "kind": "backlog-item", "title": "A", "priority": a,
                 "age_minutes": 60, "at": null, "stations": null},
                {"id": "e1e2e3e4-bbbb", "kind": "incident", "title": "B", "priority": b,
                 "age_minutes": 12, "at": null, "stations": null}]})
        };
        let words = outranks_lines(
            &outranks(json!("urgent"), json!("emergency")),
            &Carried::new(),
        );
        let numbers = outranks_lines(
            &outranks(numbered("urgent"), numbered("emergency")),
            &Carried::new(),
        );
        assert_eq!(numbers, words);
        assert!(
            numbers[1].starts_with("    urgent backlog-item"),
            "{numbers:?}"
        );

        let mut row = step_row("urgent", "ship-a-change", "sign-off", "t", "2026-09-26");
        let words = needs_you_lines(&Ok(for_me(json!([row.clone()]))), &Carried::new());
        row["priority"] = numbered("urgent");
        let numbers = needs_you_lines(&Ok(for_me(json!([row]))), &Carried::new());
        assert_eq!(numbers, words);
        assert!(
            numbers[1].starts_with("    urgent ship-a-change"),
            "{numbers:?}"
        );
    }

    /// Readers before writers (backlog 9ca42fe5, note_rank_readers_left):
    /// NEEDS YOU leads with the higher NUMBER and counts as outranking
    /// what its band says outranks — a 750 (Critical) is counted, a 650
    /// (High) is named and leads standard work but is not counted.
    #[test]
    fn needs_you_ranks_and_counts_numbers_between_the_legacy_ones() {
        let row = |p: Value, title: &str, opened: &str| {
            let mut row = step_row("standard", "backlog-item", "build", title, opened);
            row["priority"] = p;
            row
        };
        let rows = json!([
            row(json!(200), "plain", "2026-09-20"),
            row(json!(650), "high", "2026-09-22"),
            row(json!(750), "critical", "2026-09-24"),
        ]);
        let lines = needs_you_lines(&Ok(for_me(rows)), &Carried::new());
        assert!(
            lines[0].ends_with(", 1 outranking regular order"),
            "{lines:#?}"
        );
        assert!(
            lines[1].starts_with("    750 backlog-item build"),
            "{lines:#?}"
        );
        assert!(
            lines[2].starts_with("    650 backlog-item build"),
            "{lines:#?}"
        );
        assert!(lines[3].starts_with("    backlog-item build"), "{lines:#?}");
    }

    /// NEEDS YOU SAYS WHETHER ANYONE IS ON A CLAIM (backlog e2519eca item
    /// 2), in OUTRANKS' own words: the server's `run` on a row prints as
    /// the board prints it, a stalled claim leads its rank and is counted
    /// in the header, an unread run says so, and a row the server sent no
    /// run for (a ready step, or an older server) prints as it always did.
    #[test]
    fn needs_you_names_a_claims_run_and_leads_with_the_stalled_ones() {
        let with = |mut row: Value, run: Value| {
            row["run"] = run;
            row
        };
        let rows = vec![
            with(
                step_row("urgent", "backlog-item", "build", "worked", "2026-10-01"),
                json!({"state": "building", "run": "086d9793-92d8-402f"}),
            ),
            step_row("urgent", "backlog-item", "triage", "waiting", "2026-10-02"),
            with(
                step_row("urgent", "backlog-item", "build", "gone", "2026-10-03"),
                json!({"state": "no-run"}),
            ),
            with(
                step_row("standard", "backlog-item", "build", "dark", "2026-10-04"),
                json!({"state": "unread"}),
            ),
        ];
        let lines = needs_you_lines(&Ok(for_me(json!(rows))), &Carried::new());
        assert_eq!(
            lines,
            vec![
                "  NEEDS YOU — 4 ready/active step(s) for claude@algedonic.dev (+ agent-claude) \
                 or a role they hold (platform-admin), 3 outranking regular order — 1 STALLED: \
                 claimed, nobody on it"
                    .to_string(),
                "    urgent backlog-item build 74569e94 gone (since 2026-10-03) STALLED: claimed, \
                 no open run"
                    .to_string(),
                "    urgent backlog-item build 74569e94 worked (since 2026-10-01, run 086d9793)"
                    .to_string(),
                "    urgent backlog-item triage 74569e94 waiting (since 2026-10-02)".to_string(),
                "    backlog-item build 74569e94 dark (since 2026-10-04, run unread)".to_string(),
            ]
        );
    }

    /// A CLAIM A CAR CARRIES IS NOT STALLED (backlog e7f3ed8c). On
    /// 2026-10-10 most urgent items the board called STALLED had a car
    /// held at the dock: the run had landed on its green and closed, so
    /// the server honestly answered `no-run`, and OUTRANKS and NEEDS YOU
    /// sent the reader to re-dispatch work waiting on a release — while
    /// MY WORK, one section down, named the car. Both sections now print
    /// the car's clause in place of STALLED, count it apart from the
    /// stalled claims, and do not lead with it; a claim no car carries
    /// still reads STALLED, and with no cars read the board is unchanged.
    #[test]
    fn a_claim_a_car_carries_names_the_car_not_stalled() {
        let held = "1e50e66b-aaaa";
        let gone = "33333333-cccc";
        let carried = Carried {
            whole: [(
                held.to_string(),
                "HELD at the dock (car fix/held): awaiting review".to_string(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let board_row = |id: &str| {
            json!({"id": id, "kind": "backlog-item", "title": "An item", "priority": "urgent",
                   "age_minutes": 60,
                   "at": {"slug": "build", "title": "Build", "status": "active",
                          "assignee_id": "agent-claude", "run": {"state": "no-run"}},
                   "stations": []})
        };
        let map = json!({"outranks": [board_row(held), board_row(gone)]});
        let lines = outranks_lines(&map, &carried);
        assert_eq!(
            lines[0],
            "  OUTRANKS REGULAR ORDER — 2 (2 urgent), oldest first — 1 STALLED: claimed, \
             nobody on it — 1 carried by a car"
        );
        assert_eq!(
            lines[1],
            "    urgent backlog-item 1e50e66b An item — 1h, at build (active, agent-claude) \
             HELD at the dock (car fix/held): awaiting review"
        );
        assert_eq!(
            lines[2],
            "    urgent backlog-item 33333333 An item — 1h, at build (active, agent-claude) \
             STALLED: claimed, no open run"
        );
        // No cars read: the server's reading, as before.
        assert!(
            outranks_lines(&map, &Carried::new())[1].contains("STALLED"),
            "{:?}",
            outranks_lines(&map, &Carried::new())
        );

        let queue_row = |job: &str, title: &str, opened: &str| {
            let mut r = step_row("urgent", "backlog-item", "build", title, opened);
            r["job_id"] = json!(job);
            r["run"] = json!({"state": "no-run"});
            r
        };
        let rows = vec![
            queue_row(held, "held", "2026-10-01"),
            queue_row(gone, "gone", "2026-10-03"),
        ];
        let lines = needs_you_lines(&Ok(for_me(json!(rows))), &carried);
        assert_eq!(
            lines,
            vec![
                "  NEEDS YOU — 2 ready/active step(s) for claude@algedonic.dev (+ agent-claude) \
                 or a role they hold (platform-admin), 2 outranking regular order — 1 STALLED: \
                 claimed, nobody on it — 1 carried by a car"
                    .to_string(),
                "    urgent backlog-item build 33333333 gone (since 2026-10-03) STALLED: claimed, \
                 no open run"
                    .to_string(),
                "    urgent backlog-item build 1e50e66b held (since 2026-10-01) HELD at the dock \
                 (car fix/held): awaiting review"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn partial_and_unknown_relations_keep_the_dispatch_and_run_readings() {
        let parent = "11111111-parent";
        let component = json!({"id":"22222222-car","status":"open","metadata":{"partial_item":parent,"branch":"fix/component"},"steps":[]});
        for carried in [
            crate::orient::carried_items(&[component], &Default::default(), &[]),
            Carried {
                unread: true,
                ..Default::default()
            },
        ] {
            for (dispatch, run, expected) in [
                (
                    json!({"state":"undispatchable","kind":"backlog-item","version":3}),
                    Value::Null,
                    "UNDISPATCHABLE: backlog-item v3 declares no agent block on build and no person holds it",
                ),
                (json!({"state":"unread"}), Value::Null, "dispatch unread"),
                (
                    Value::Null,
                    json!({"state":"building","run":"33333333-live"}),
                    "run 33333333",
                ),
                (
                    Value::Null,
                    json!({"state":"no-run"}),
                    "STALLED: claimed, no open run",
                ),
            ] {
                let map = json!({"outranks":[{"id":parent,"kind":"backlog-item","title":"remaining","priority":"urgent","age_minutes":1,
                    "at":{"slug":"build","status":"ready","dispatch":dispatch,"run":run}}]});
                let lines = outranks_lines(&map, &carried);
                assert!(lines[1].contains(expected), "{lines:#?}");
                assert!(
                    lines[1].contains(if carried.unread {
                        "car relation UNKNOWN"
                    } else {
                        "PARTIAL components (1)"
                    }),
                    "{lines:#?}"
                );
            }
        }
    }

    #[test]
    fn unknown_car_relations_count_and_prioritize_the_known_unstaffed_claims() {
        let unknown = Carried {
            unread: true,
            ..Default::default()
        };
        let mut worked = step_row("urgent", "backlog-item", "build", "worked", "2026-11-01");
        worked["run"] = json!({"state":"building","run":"33333333-live"});
        let mut unstaffed = step_row("urgent", "backlog-item", "build", "unstaffed", "2026-11-02");
        unstaffed["run"] = json!({"state":"no-run"});
        let lines = needs_you_lines(&Ok(for_me(json!([worked, unstaffed]))), &unknown);
        assert!(
            lines[0].contains("1 claim(s) with no working run: car relation UNKNOWN"),
            "{lines:#?}"
        );
        assert!(lines[1].contains("unstaffed"), "{lines:#?}");
        let map = json!({"outranks":[{"id":"parent","priority":"urgent","at":{"slug":"build","status":"active","run":{"state":"no-run"}}}]});
        let lines = outranks_lines(&map, &unknown);
        assert!(
            lines[0].contains("1 claim(s) with no working run: car relation UNKNOWN"),
            "{lines:#?}"
        );
    }

    #[test]
    fn an_unread_car_approach_keeps_the_run_reading_and_marks_the_relation_unknown() {
        let row = json!({"job_id":"11111111","workflow":"backlog-item","job_title":"remaining","opened_on":"2026-11-01","priority":"urgent","step":{"spec_slug":"build","status":"active"},"run":{"state":"no-run"}});
        let unknown = Carried {
            unread: true,
            ..Default::default()
        };
        let output = needs_you_lines(&Ok(for_me(json!([row]))), &unknown).join("\n");
        assert!(
            output.contains("car relation UNKNOWN: cars unread"),
            "{output}"
        );
        assert!(
            output.contains("step reading: ") && output.contains("no open run"),
            "{output}"
        );
        assert!(
            !output.lines().next().unwrap().contains("STALLED"),
            "{output}"
        );
        let board = json!({"outranks":[{"id":"11111111","kind":"backlog-item","title":"remaining","priority":"urgent","age_minutes":1,"at":{"slug":"build","status":"active","run":{"state":"no-run"}}}]});
        let output = outranks_lines(&board, &unknown).join("\n");
        assert!(
            output.contains("car relation UNKNOWN: cars unread"),
            "{output}"
        );
        assert!(
            output.contains("step reading: ") && output.contains("no open run"),
            "{output}"
        );
        assert!(
            !output.lines().next().unwrap().contains("STALLED"),
            "{output}"
        );
    }

    /// An older server ignores `for=me` and answers the empty no-selector
    /// queue; without the `for` block that answer is refused as unread.
    #[test]
    fn an_answer_without_its_for_block_is_not_an_empty_queue() {
        let old = for_me_answer(Ok(Some(json!({"data": [], "total": 0}))));
        assert!(old.unwrap_err().contains("older than design ea906603"));
        assert!(for_me_answer(Ok(None)).is_err());
        let ok = for_me_answer(Ok(Some(for_me(json!([]))))).unwrap();
        assert_eq!(for_ids(&ok), vec!["claude@algedonic.dev", "agent-claude"]);
    }

    #[test]
    fn next_up_prints_times_countdowns_and_what_it_could_not_read() {
        let map = json!({
            "now": "2026-09-27T17:08:00Z",
            "next_up": [
                {"kind": "train-board", "title": "next train board, 3 cars waiting",
                 "at": "2026-09-27T17:30:00Z", "estimate": true,
                 "basis": "the depth rule's 30-minute cooldown clears", "source": "cadence", "unread": null},
                {"kind": "scheduled", "title": "publish-to-github", "at": "2026-09-28T00:00:00Z",
                 "estimate": false, "basis": "the dispatcher's schedule (daily)", "source": "d", "unread": null},
                {"kind": "in-transit", "title": "PR train — deploying, expected", "at": null,
                 "estimate": false, "basis": "too little history", "source": "t", "unread": null},
                {"kind": "scheduled", "title": "scheduled rules", "at": null, "estimate": false,
                 "basis": "", "source": "d", "unread": "connection refused"}
            ]
        });
        let lines = next_up_lines(&map, now());
        assert_eq!(lines[0], "  NEXT UP — 2 timed event(s), UTC, soonest first");
        assert_eq!(
            lines[1],
            "    ~    17:30Z in 22m  train-board  next train board, 3 cars waiting — the depth rule's 30-minute cooldown clears"
        );
        assert_eq!(
            lines[2],
            "     Mon 00:00Z in 6h52m  scheduled    publish-to-github — the dispatcher's schedule (daily)"
        );
        assert_eq!(
            lines[3],
            "          --:--        in-transit   PR train — deploying, expected — too little history"
        );
        assert_eq!(
            lines[4],
            "          ?            scheduled    scheduled rules — UNREAD: connection refused"
        );
        assert_eq!(
            next_up_lines(&json!({"next_up": []}), now()),
            vec!["  NEXT UP — nothing scheduled or expected"]
        );
        assert!(next_up_lines(&json!({}), now())[0].contains("unread"));
    }

    /// A cut `for=me` answer is named as cut, by the server's flag or —
    /// from a server older than it, whose total was counted after the
    /// cut — by its rows reaching the page (backlog 09074ada).
    #[test]
    fn a_cut_for_me_answer_is_named_and_a_whole_one_is_not() {
        let rows = |n: usize| json!(vec![json!({}); n]);
        let whole = json!({ "data": rows(3), "total": 3, "truncated": false });
        assert_eq!(for_me_cut(&whole), None);
        let cut = json!({ "data": rows(3), "total": 5, "truncated": true });
        assert!(for_me_cut(&cut).is_some_and(|w| w.contains("3 of at least 5")));
        let lines = needs_you_lines(
            &Ok(json!({
                "for": { "ids": ["agent-claude"], "roles": [] },
                "data": [{ "priority": "standard", "job_id": "j", "step": {} }],
                "total": 2, "truncated": true,
            })),
            &Carried::new(),
        );
        assert!(
            lines.iter().any(|l| l.contains("CUT: 1 of at least 2")),
            "{lines:?}"
        );
        let none = needs_you_lines(
            &Ok(json!({
                "for": { "ids": ["agent-claude"], "roles": [] },
                "data": [], "total": 2, "truncated": true,
            })),
            &Carried::new(),
        );
        assert_eq!(
            none,
            vec![
                "  NEEDS YOU — unread for agent-claude: 0 of at least 2 rows shown — the answer \
                 was cut at its limit"
            ]
        );
        // An older server: no flag, and the page full.
        let old_full = json!({ "data": rows(FOR_ME_LIMIT), "total": FOR_ME_LIMIT });
        assert!(for_me_cut(&old_full).is_some());
        let old_short = json!({ "data": rows(3), "total": 3 });
        assert_eq!(for_me_cut(&old_short), None);
    }
}
