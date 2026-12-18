//! A pool robot's account limit, on the served record (item 79a3f319,
//! part of 2ae53ee2; design 59d3cd97 D3: "a run that hits the account's
//! limit records it (the seat-rest record the seats already write), and
//! its pool closes until the limit lifts"). The launcher
//! ([`crate::build_pool_launcher`]) landed stopping on a limit until its
//! caller says the limit is recorded, and nothing recorded one.
//!
//! WHERE. On the account's own open work-session, under [`KEY`], beside
//! the seat's `factory_turn`. Not inside it: that object is one
//! replaceable beat, so a robot's limit written there would say the
//! seat's turn had ended when it had not, and the seat's next turn start
//! would erase it. The name begins with `factory_turn` because the
//! silent-session watch reads a write under that prefix as a
//! supervisor's, never as the seat speaking
//! (a-silent-factory-holding-claimed-work-is-alarmed).
//!
//! HOW. [`record`] judges one ended robot against the sessions the jobs
//! API serves: the one write still owed, or that the record already rests
//! the account at least as long. The caller writes, reads the sessions
//! again and asks again. [`Recorded`] is made only from that second
//! answer, and the launcher starts robots again only for one, so a write
//! refused, lost or overwritten leaves the pool stopped.
//!
//! WHEN IT LIFTS ([`resting`], read by
//! [`crate::build_pool_observe::seat_availability`]). At the reset the CLI
//! printed. With none, when a seat of the account has since ended a clean
//! turn, which the account could not have run at its limit; until then
//! the account is unread and its pool starts nothing.
//!
//! NOT HERE. A session's close takes its record with it: the next robot
//! then meets the limit and records it on the session that followed.
//! Nothing here reads or writes the network, and nothing calls it while
//! both runner rows are off.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::build_pool_launcher::{Ending, Robot, RobotState};
use crate::build_pool_observe::seats;
use crate::build_pool_runner::RunnerRow;
use crate::conditional_metadata::{Command, Expected};

/// The work-session key a robot's limit is kept under: one per session,
/// replaced and never added to.
pub const KEY: &str = "factory_turn_robot_limit";

/// The limit as the record holds it. The clauses the CLI printed stay in
/// the robot's ledger: their number and length are the CLI's, not ours.
#[derive(Debug, Deserialize, Serialize)]
struct Limit {
    pool: String,
    attempt: u64,
    request: Option<Uuid>,
    /// When the launcher first saw the robot had ended on it.
    at: DateTime<Utc>,
    by: String,
    reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resets_at: Option<DateTime<Utc>>,
}

impl Limit {
    /// What `session` holds; an `Err` when it cannot be read.
    fn on(session: &Value) -> Option<Result<Self, String>> {
        let held = session["metadata"].get(KEY)?;
        Some(
            Self::deserialize(held).map_err(|error| {
                format!("the robot limit on {} does not read: {error}", id(session))
            }),
        )
    }

    /// Whether this rests the account at least as long as `other`. Two
    /// robots of one account can end on one limit, and the later record
    /// must not shorten or undate what the first one says.
    fn covers(&self, other: &Self) -> bool {
        match (self.resets_at, other.resets_at) {
            (Some(held), Some(new)) => held >= new,
            (Some(held), None) => held > other.at,
            (None, None) => self.at >= other.at,
            (None, Some(_)) => false,
        }
    }
}

/// Proof that a robot's limit is on the served record. Only [`record`]
/// makes one.
#[derive(Debug, Eq, PartialEq)]
pub struct Recorded {
    pool: String,
    attempt: u64,
}

impl Recorded {
    pub fn pool(&self) -> &str {
        &self.pool
    }

    pub fn attempt(&self) -> u64 {
        self.attempt
    }
}

/// What a limit still needs.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// POST `command` to `path`, then read the sessions again and ask
    /// again, whatever the door answered.
    Write {
        path: String,
        command: Command,
    },
    Recorded(Recorded),
}

/// Judge `robot`, which ended on `row`'s account limit, against every
/// open work-session as just read. An `Err` is why it can be neither
/// written nor found, and leaves the pool stopped.
pub fn record(row: &RunnerRow, robot: &Robot, sessions: &[Value]) -> Result<Step, String> {
    let RobotState::Ended {
        ending: Ending::Limited { resets, .. },
        at,
    } = &robot.state
    else {
        return Err(format!(
            "attempt {}'s robot did not end on a limit",
            robot.attempt
        ));
    };
    let limit = Limit {
        pool: row.pool.clone(),
        attempt: robot.attempt,
        request: robot.request,
        at: *at,
        by: format!("{} pool-runner", row.account),
        reason: "model rate or capacity limit".into(),
        resets_at: reset_at(resets, *at),
    };
    let seats = seats(sessions, row)?;
    if seats
        .iter()
        .filter_map(|seat| Limit::on(seat)?.ok())
        .any(|held| held.covers(&limit))
    {
        return Ok(Step::Recorded(Recorded {
            pool: limit.pool,
            attempt: limit.attempt,
        }));
    }
    // A supervised seat's session stays open between turns; a robot's own
    // (Claude's hooks file one) closes with it.
    let seat = seats
        .into_iter()
        .max_by_key(|&seat| {
            let metadata = &seat["metadata"];
            (
                metadata["factory_turn"].is_object(),
                metadata["last_active_at"].as_str(),
            )
        })
        .ok_or("no open work-session to record the limit on")?;
    let session = seat["id"]
        .as_str()
        .ok_or("a work-session was served with no id")?;
    let held = seat["metadata"].get(KEY);
    let expected = Expected {
        present: held.is_some(),
        value: held.cloned().unwrap_or_default(),
    };
    let mut patch = serde_json::Map::new();
    patch.insert(KEY.into(), json!(limit));
    Ok(Step::Write {
        path: format!("/api/jobs/{session}/metadata/conditional"),
        command: Command {
            contract_version: 1,
            idempotency_key: Uuid::new_v4(),
            expected: BTreeMap::from([(KEY.to_string(), expected)]),
            patch,
            immutable_keys: Vec::new(),
            guarded_keys: Vec::new(),
            expected_step: None,
        },
    })
}

/// Until when the robot limits on `seats`, one account's open sessions,
/// rest it at `now`. An `Err` is a limit whose end cannot be told, which
/// is never an available account.
pub(crate) fn resting(
    seats: &[&Value],
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, String> {
    let mut until = None;
    for seat in seats {
        let Some(limit) = Limit::on(seat).transpose()? else {
            continue;
        };
        match limit.resets_at {
            Some(reset) if reset > now => until = until.max(Some(reset)),
            Some(_) => {}
            None if seats.iter().any(|seat| clean_since(seat, limit.at)) => {}
            None => {
                return Err(format!(
                    "a robot ended on the account's limit at {} with no reset reported (seat {}), \
                     and no seat of it has ended a clean turn since",
                    limit.at,
                    id(seat)
                ));
            }
        }
    }
    Ok(until)
}

/// Whether `seat`'s last beat is a clean turn's end later than `limit`.
fn clean_since(seat: &Value, limit: DateTime<Utc>) -> bool {
    let turn = &seat["metadata"]["factory_turn"];
    turn["phase"] == "end"
        && turn["outcome"] == "clean"
        && turn["at"]
            .as_str()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .is_some_and(|at| at > limit)
}

fn id(session: &Value) -> &str {
    let id = session["id"].as_str().unwrap_or("?");
    id.get(..8).unwrap_or(id)
}

/// A clock clause names the next such time, unless the last one is this
/// recent: the CLI may still be printing the reset that just passed. The
/// factory loop's longest wait between failed turns.
const JUST_PASSED: Duration = Duration::minutes(30);

/// No limit either CLI reports outlasts a week, so a reset further off
/// was misread.
const LONGEST: Duration = Duration::days(7);

/// When the limit whose reset clauses are `clauses`, seen at `seen`,
/// resets. `None` when they name no time, or two. The factory loop's
/// `reported_limit_reset` reads the same clauses in shell, because it
/// must read a turn with no `boss` at hand; boss-testing's
/// the_factory_loop_reads_limits_with_the_compiled_words holds the two to
/// one answer.
pub fn reset_at(clauses: &[String], seen: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let mut resets = clauses
        .iter()
        .filter_map(|clause| clause_reset(clause, seen))
        .filter(|reset| *reset > seen && *reset - seen <= LONGEST);
    let reset = resets.next()?;
    resets.all(|other| other == reset).then_some(reset)
}

fn clause_reset(clause: &str, seen: DateTime<Utc>) -> Option<DateTime<Utc>> {
    static CLAUSE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"(?xi)
            (?:try\ again\ at|resets\ at) [[:blank:]]+
                (?P<at>[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z) (?:[[:blank:].]|$)
            | resets [[:blank:]]+
                (?: (?P<month>[a-z]{3,9})\.? [[:blank:]]+ (?P<day>[0-9]{1,2}),? [[:blank:]]+ )?
                (?P<hour>[0-9]{1,2}) (?: :(?P<minute>[0-9]{2}) )? (?P<half>[ap]m)
                [[:blank:]]+ \(UTC\) [[:blank:]]* $",
        )
        .ok()
    });
    let found = CLAUSE.as_ref()?.captures(clause)?;
    if let Some(at) = found.name("at") {
        let at = DateTime::parse_from_rfc3339(&at.as_str().to_uppercase()).ok()?;
        return Some(at.with_timezone(&Utc));
    }
    let number = |name| {
        found
            .name(name)
            .map_or(Some(0), |digits| digits.as_str().parse::<u32>().ok())
    };
    let hour = number("hour")?;
    if !(1..=12).contains(&hour) {
        return None;
    }
    let afternoon = found["half"].eq_ignore_ascii_case("pm");
    let time = NaiveTime::from_hms_opt(
        hour % 12 + if afternoon { 12 } else { 0 },
        number("minute")?,
        0,
    )?;
    let Some(word) = found.name("month") else {
        let today = seen.date_naive().and_time(time).and_utc();
        let last = if today > seen {
            today - Duration::days(1)
        } else {
            today
        };
        return (seen - last > JUST_PASSED).then(|| last + Duration::days(1));
    };
    let month = month(word.as_str())?;
    let day = number("day")?;
    let in_year =
        |year| NaiveDate::from_ymd_opt(year, month, day).map(|date| date.and_time(time).and_utc());
    let this_year = in_year(seen.year())?;
    if this_year < seen {
        in_year(seen.year() + 1)
    } else {
        Some(this_year)
    }
}

/// A month by its full name or its first three letters, nothing else.
fn month(word: &str) -> Option<u32> {
    let found = (1..=12u8).find(|month| {
        chrono::Month::try_from(*month).is_ok_and(|month| {
            let name = month.name();
            word.eq_ignore_ascii_case(name) || word.eq_ignore_ascii_case(&name[..3])
        })
    })?;
    Some(found.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_pool_observe::seat_availability;
    use crate::build_pool_runner::{Cli, Switch};
    use crate::role_standby::Availability;
    use boss_core::job::{Job, JobStatus, Priority, Subject};

    const SEAT: &str = "05b08868-0000-4000-8000-000000000000";
    const WEEKLY: &str = "resets Dec 17, 6am (UTC)";
    const RESET: &str = "2026-12-17T06:00:00Z";

    fn time(at: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(at)
            .unwrap()
            .with_timezone(&Utc)
    }

    /// When every robot here was seen to end.
    fn seen() -> DateTime<Utc> {
        time("2026-12-15T18:00:00Z")
    }

    fn row() -> RunnerRow {
        RunnerRow {
            pool: "robots:sol".into(),
            account: "codex@algedonic.dev".into(),
            agent: "agent-codex".into(),
            cli: Cli::Codex,
            home: "/fixture/home".into(),
            switch: Switch::Off,
        }
    }

    fn limited(attempt: u64, at: DateTime<Utc>, resets: &[&str]) -> Robot {
        Robot {
            attempt,
            start: 1,
            request: Some(Uuid::from_u128(u128::from(attempt))),
            state: RobotState::Ended {
                ending: Ending::Limited {
                    code: Some(1),
                    resets: resets.iter().map(|clause| clause.to_string()).collect(),
                },
                at,
            },
        }
    }

    /// The account's supervised seat, mid-turn.
    fn seat() -> Value {
        json!({"id": SEAT, "metadata": {
            "actor": "agent-codex",
            "last_active_at": "2026-12-15T17:33:45Z",
            "factory_turn": {"turn": 191, "phase": "start", "at": "2026-12-15T17:33:45Z"},
        }})
    }

    fn write(step: Step) -> (String, Command) {
        match step {
            Step::Write { path, command } => (path, command),
            Step::Recorded(done) => panic!("a write, not {done:?}"),
        }
    }

    fn recorded(step: Result<Step, String>) -> Recorded {
        match step.unwrap() {
            Step::Recorded(done) => done,
            Step::Write { command, .. } => panic!("recorded, not a write of {command:?}"),
        }
    }

    /// The session as the jobs API holds it.
    fn served(session: &Value) -> Job {
        let mut job = Job::new(
            "work-session",
            Subject::new("custom", "/it/session"),
            "a seat's session",
            "agent-codex",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap(),
        );
        job.status = JobStatus::Open;
        job.metadata = session["metadata"].clone();
        job
    }

    /// What the conditional door does with the write `robot`'s limit owes.
    fn written(session: &mut Value, robot: &Robot) {
        let step = record(&row(), robot, std::slice::from_ref(session)).unwrap();
        let (_, command) = write(step);
        command.validate().unwrap();
        let job = served(session);
        assert!(command.matches(&job));
        session["metadata"] = command.apply(&job).unwrap().metadata;
    }

    fn account(sessions: &[Value], now: &str) -> Result<Availability, String> {
        seat_availability(sessions, &row(), time(now))
    }

    #[test]
    fn a_limit_is_recorded_only_once_the_record_serves_it() {
        let mut session = seat();
        let robot = limited(4, seen(), &[WEEKLY]);
        let (path, command) =
            write(record(&row(), &robot, std::slice::from_ref(&session)).unwrap());
        assert_eq!(path, format!("/api/jobs/{SEAT}/metadata/conditional"));
        // The seat's own beat is neither judged nor changed.
        assert_eq!(command.patch.keys().collect::<Vec<_>>(), [KEY]);
        assert_eq!(command.expected.keys().collect::<Vec<_>>(), [KEY]);
        assert_eq!(
            account(std::slice::from_ref(&session), "2026-12-15T18:01:00Z"),
            Ok(Availability::Available),
            "nothing was written yet"
        );

        written(&mut session, &robot);
        let held = &session["metadata"][KEY];
        assert_eq!(held["pool"], "robots:sol");
        assert_eq!(held["attempt"], 4);
        assert_eq!(held["by"], "codex@algedonic.dev pool-runner");
        assert_eq!(held["resets_at"], RESET);
        assert_eq!(
            session["metadata"]["factory_turn"],
            seat()["metadata"]["factory_turn"]
        );
        let sessions = [session];
        let done = recorded(record(&row(), &robot, &sessions));
        assert_eq!((done.pool(), done.attempt()), ("robots:sol", 4));

        // The pool is stopped on the record until the reset, whatever the
        // seat's next beat says.
        assert_eq!(
            account(&sessions, "2026-12-15T18:01:00Z"),
            Ok(Availability::Resting { until: time(RESET) })
        );
        let mut later = sessions;
        later[0]["metadata"]["factory_turn"] =
            json!({"phase": "end", "outcome": "clean", "at": "2026-12-16T00:00:00Z"});
        assert_eq!(
            account(&later, "2026-12-16T00:01:00Z"),
            Ok(Availability::Resting { until: time(RESET) })
        );
        assert_eq!(account(&later, RESET), Ok(Availability::Available));
    }

    #[test]
    fn a_write_lands_only_on_the_limit_it_was_judged_against() {
        let mut session = seat();
        let robot = limited(4, seen(), &[]);
        let (_, stale) = write(record(&row(), &robot, std::slice::from_ref(&session)).unwrap());
        // Another robot's limit lands between the read and the write.
        written(&mut session, &limited(5, seen(), &[WEEKLY]));
        assert!(!stale.matches(&served(&session)));
        // Read again, that one already rests the account.
        recorded(record(&row(), &robot, &[session]));
    }

    #[test]
    fn a_later_limit_never_shortens_the_rest() {
        let late = seen() + Duration::minutes(1);
        let tomorrow = "resets 6am (UTC)";
        // What is held, what is new, and whether the new one is written.
        let cases: [(&[&str], &[&str], bool); 5] = [
            (&[WEEKLY], &[tomorrow], false),
            (&[WEEKLY], &[], false),
            (&[tomorrow], &[WEEKLY], true),
            (&[], &[WEEKLY], true),
            (&[], &[], true),
        ];
        for (held, new, writes) in cases {
            let mut session = seat();
            written(&mut session, &limited(1, seen(), held));
            let step = record(&row(), &limited(2, late, new), &[session]).unwrap();
            assert_eq!(
                matches!(step, Step::Write { .. }),
                writes,
                "{held:?} held, then {new:?}"
            );
        }
    }

    #[test]
    fn a_limit_with_no_reset_holds_until_the_account_ends_a_clean_turn() {
        let mut session = seat();
        written(&mut session, &limited(4, seen(), &["resets in 3 hours"]));
        assert!(session["metadata"][KEY].get("resets_at").is_none());
        let now = "2026-12-20T00:00:00Z";
        let beats = [
            json!({"phase": "start", "at": "2026-12-15T19:00:00Z"}),
            // It ended before the robot met the limit.
            json!({"phase": "end", "outcome": "clean", "at": "2026-12-15T17:59:59Z"}),
            json!({"phase": "end", "outcome": "clean"}),
        ];
        for beat in beats {
            session["metadata"]["factory_turn"] = beat.clone();
            let why = account(std::slice::from_ref(&session), now).unwrap_err();
            assert!(why.contains("no reset reported"), "{beat}: {why}");
        }
        session["metadata"]["factory_turn"] =
            json!({"phase": "end", "outcome": "clean", "at": "2026-12-15T19:30:00Z"});
        assert_eq!(account(&[session], now), Ok(Availability::Available));
    }

    #[test]
    fn a_record_that_does_not_read_is_never_an_available_account() {
        for held in [Value::Null, json!("limited"), json!({"resets_at": RESET})] {
            let mut session = seat();
            session["metadata"][KEY] = held.clone();
            let why = account(std::slice::from_ref(&session), RESET).unwrap_err();
            assert!(why.contains("does not read"), "{held}: {why}");
            // It is not this robot's record either, and is replaced.
            written(&mut session, &limited(4, seen(), &[WEEKLY]));
            assert_eq!(account(&[session], RESET), Ok(Availability::Available));
        }
    }

    #[test]
    fn the_limit_goes_to_the_accounts_supervised_seat() {
        // A robot's own session was heard from last and closes with it.
        let mut robots = seat();
        robots["id"] = "11111111-0000-4000-8000-000000000000".into();
        robots["metadata"] = json!({"actor": "codex@algedonic.dev",
            "last_active_at": "2026-12-15T17:59:00Z"});
        let mut foreign = seat();
        foreign["id"] = "22222222-0000-4000-8000-000000000000".into();
        foreign["metadata"]["actor"] = "claude@algedonic.dev".into();
        let robot = limited(4, seen(), &[WEEKLY]);
        let sessions = [robots.clone(), seat(), foreign.clone()];
        let (path, _) = write(record(&row(), &robot, &sessions).unwrap());
        assert!(path.contains(SEAT), "{path}");

        // Another account's session is never written, and its limit is
        // not this one's.
        written(&mut robots, &robot);
        foreign["metadata"][KEY] = robots["metadata"][KEY].clone();
        assert!(record(&row(), &robot, std::slice::from_ref(&foreign)).is_err());
        write(record(&row(), &robot, &[seat(), foreign]).unwrap());
    }

    #[test]
    fn only_a_limit_is_recorded() {
        let mut robot = limited(4, seen(), &[]);
        robot.state = RobotState::Ended {
            ending: Ending::Crashed { code: Some(3) },
            at: seen(),
        };
        assert!(record(&row(), &robot, &[seat()]).is_err());
    }

    #[test]
    fn the_silent_session_watch_reads_the_write_as_a_supervisors() {
        let path = "infra/dispatcher/rules/a-silent-factory-holding-claimed-work-is-alarmed.toml";
        let rule = std::fs::read_to_string(boss_testing::repo_root().join(path)).unwrap();
        let (_, prefixes) = rule
            .split_once(r#"ignore_key_prefixes = "\""#)
            .expect("the rule declares its ignored prefixes");
        let (prefixes, _) = prefixes.split_once('\\').unwrap();
        assert!(
            prefixes.split(',').any(|prefix| KEY.starts_with(prefix)),
            "{prefixes}"
        );
    }

    #[test]
    fn two_resets_that_differ_are_no_reset() {
        let read = |clauses: &[&str]| {
            let clauses: Vec<String> = clauses.iter().map(|clause| clause.to_string()).collect();
            reset_at(&clauses, seen())
        };
        assert_eq!(read(&[WEEKLY, WEEKLY]), Some(time(RESET)));
        assert_eq!(read(&[WEEKLY, "resets 6am (UTC)"]), None);
        assert_eq!(read(&[WEEKLY, "resets soon"]), Some(time(RESET)));
        assert_eq!(read(&[]), None);
    }
}
