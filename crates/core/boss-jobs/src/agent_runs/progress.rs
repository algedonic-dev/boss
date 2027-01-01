//! What a running agent says about its work, held in memory (feedback
//! a4e440f3, design 5763e2ca; docs/architecture-decisions.md, "A run is
//! watched through an outbound stream").
//!
//! This is the board alone. The two doors onto it, and who may use each,
//! are in `http/run_progress.rs`.
//!
//! NOT THE RECORD (Q4). The lines are telemetry about work, and the
//! work's own events (claims, completions, gates) are the record. So
//! nothing here emits an event, reaches a projection or survives a
//! restart. The board says when it may have lost something
//! ([`Reading::whole_since`]), so a reader is never shown an empty
//! stream as a run that did nothing.
//!
//! THE RUN SENDS AGAIN WHAT THE BOARD LOST. Lines are numbered from 1 by
//! the run, from its own transcript. A batch that starts past the next
//! number is refused with the last number held ([`Refused::Gap`]), and
//! the run sends from there, so a restart costs a resend and a browser
//! that reconnects gets no line twice.
//!
//! WHAT IT CANNOT CHECK. A line is a tool's own one-line description or
//! the first [`LINE_MAX`] characters of assistant text, never a command,
//! its output or a file's content (Q4). The board holds a line to its
//! length, to one line and to text a page can show as written. It cannot
//! tell a description from a short command, or an ordinary word from a
//! token: which text becomes a line is the sender's to get right.
//!
//! BOUNDED. Every size below is a constant, and [`HELD_AT_MOST`] is what
//! they multiply out to.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use uuid::Uuid;

/// The most characters a line carries (design 5763e2ca Q4). Characters,
/// not bytes: the sender cuts between them.
pub const LINE_MAX: usize = 200;
/// The most lines one post carries, and one read hands back.
pub const BATCH_MAX: usize = 100;
/// The newest lines a run keeps for a replay.
const LINES_KEPT: usize = 1_000;
/// The runs the board holds. Past it the one quiet longest makes room.
const RUNS_KEPT: usize = 32;
/// How long a run's lines outlive its last post. A run that is only
/// quiet sends them again; a run that ended is read from its report.
const KEPT_FOR: Duration = Duration::from_secs(2 * 60 * 60);
/// The streams open at once, and those one reader may hold.
const READERS_MAX: usize = 128;
const READERS_EACH: usize = 16;

/// The text the board can hold, at four bytes a character.
const HELD_AT_MOST: usize = RUNS_KEPT * LINES_KEPT * LINE_MAX * 4;
const _: () = assert!(HELD_AT_MOST <= 32 * 1024 * 1024);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    /// A tool the run used, as that tool's own one-line description.
    Tool,
    /// What the run said, cut to [`LINE_MAX`].
    Text,
}

/// One line. A field it does not name is refused, so a sender that adds
/// a tool's input or output beside the description is told so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// From 1, one higher each time: the browser's `Last-Event-ID`.
    pub seq: u64,
    /// When the run wrote it, by the run's own clock.
    pub at: DateTime<Utc>,
    pub kind: LineKind,
    pub line: String,
}

/// Why a batch was not taken. None of it was.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The line at `seq` may not be shown, or is out of order.
    Line { seq: u64, why: String },
    /// Lines are missing between the last one held and these.
    Gap { held: u64 },
}

/// What the board holds of one run past a given line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// The next lines, at most [`BATCH_MAX`].
    pub lines: Vec<Line>,
    /// The oldest and newest numbers held, or `None` when no line is.
    pub held: Option<(u64, u64)>,
    /// The board has dropped no run's lines since. A run opened earlier
    /// may have said something it no longer holds.
    pub whole_since: DateTime<Utc>,
}

struct Run {
    lines: VecDeque<Line>,
    last_post: Instant,
}

struct Held {
    runs: HashMap<Uuid, Run>,
    readers: HashMap<String, usize>,
    whole_since: DateTime<Utc>,
}

/// Every watched run's lines.
#[derive(Clone)]
pub struct ProgressBoard {
    held: Arc<Mutex<Held>>,
    /// Moves on every post that added a line. It carries no line, so a
    /// reader that is slow or gone holds nothing back: it reads the
    /// board when it is ready.
    news: Arc<watch::Sender<u64>>,
}

/// One open stream's place, given back when it is dropped.
pub struct Seat {
    held: Arc<Mutex<Held>>,
    reader: String,
}

/// Nothing done under the lock can leave the board half written, so a
/// poisoned one is still readable.
fn lock(held: &Mutex<Held>) -> MutexGuard<'_, Held> {
    held.lock().unwrap_or_else(|e| e.into_inner())
}

impl ProgressBoard {
    /// An empty board. `now` is the start of what it can vouch for.
    pub fn new(now: DateTime<Utc>) -> Self {
        ProgressBoard {
            held: Arc::new(Mutex::new(Held {
                runs: HashMap::new(),
                readers: HashMap::new(),
                whole_since: now,
            })),
            news: Arc::new(watch::channel(0).0),
        }
    }

    /// Take `lines`, all or none, and answer the last number held. Lines
    /// already held are passed over, so a retried post is harmless, and
    /// an empty one asks where to send from.
    pub fn post(&self, run: Uuid, lines: Vec<Line>, now: Instant) -> Result<u64, Refused> {
        for (at, line) in lines.iter().enumerate() {
            may_show(line).map_err(|why| Refused::Line { seq: line.seq, why })?;
            let before = at.checked_sub(1).map(|i| lines[i].seq);
            if before.is_some_and(|before| before.checked_add(1) != Some(line.seq)) {
                return Err(Refused::Line {
                    seq: line.seq,
                    why: "it does not follow the line before it".into(),
                });
            }
        }
        let mut board = lock(&self.held);
        board.expire(now);
        let held = board.newest(run);
        if lines.first().is_some_and(|l| l.seq > held + 1) {
            return Err(Refused::Gap { held });
        }
        let new: Vec<Line> = lines.into_iter().filter(|l| l.seq > held).collect();
        let Some(last) = new.last().map(|l| l.seq) else {
            return Ok(held);
        };
        if !board.runs.contains_key(&run) && board.runs.len() >= RUNS_KEPT {
            board.drop_quietest();
        }
        let r = board.runs.entry(run).or_insert_with(|| Run {
            lines: VecDeque::new(),
            last_post: now,
        });
        r.last_post = now;
        r.lines.extend(new);
        let over = r.lines.len().saturating_sub(LINES_KEPT);
        r.lines.drain(..over);
        drop(board);
        self.news.send_modify(|n| *n = n.wrapping_add(1));
        Ok(last)
    }

    /// The lines of `run` after `from`, and what the board can vouch for.
    pub fn after(&self, run: Uuid, from: u64, now: Instant) -> Reading {
        let mut board = lock(&self.held);
        board.expire(now);
        let whole_since = board.whole_since;
        let lines = board.runs.get(&run).map(|r| &r.lines);
        Reading {
            lines: lines
                .into_iter()
                .flatten()
                .filter(|l| l.seq > from)
                .take(BATCH_MAX)
                .cloned()
                .collect(),
            held: lines.and_then(|l| Some((l.front()?.seq, l.back()?.seq))),
            whole_since,
        }
    }

    /// Wakes when any run has said something new. Subscribe before the
    /// first read, so no line falls between the two.
    pub fn news(&self) -> watch::Receiver<u64> {
        self.news.subscribe()
    }

    /// A place for one more stream, or `None` when the board, or this
    /// reader, holds as many as it may.
    pub fn sit(&self, reader: &str) -> Option<Seat> {
        let mut board = lock(&self.held);
        let all: usize = board.readers.values().sum();
        let theirs = board.readers.get(reader).copied().unwrap_or(0);
        if all >= READERS_MAX || theirs >= READERS_EACH {
            return None;
        }
        board.readers.insert(reader.to_string(), theirs + 1);
        Some(Seat {
            held: self.held.clone(),
            reader: reader.to_string(),
        })
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut board = lock(&self.held);
        if let Some(theirs) = board.readers.get_mut(&self.reader) {
            *theirs -= 1;
            if *theirs == 0 {
                board.readers.remove(&self.reader);
            }
        }
    }
}

impl Held {
    fn newest(&self, run: Uuid) -> u64 {
        let newest = self.runs.get(&run).and_then(|r| r.lines.back());
        newest.map_or(0, |l| l.seq)
    }

    /// Let go of every run quiet for [`KEPT_FOR`].
    fn expire(&mut self, now: Instant) {
        let before = self.runs.len();
        self.runs
            .retain(|_, r| now.saturating_duration_since(r.last_post) < KEPT_FOR);
        if self.runs.len() < before {
            self.whole_since = boss_clock_client::wall_now();
        }
    }

    fn drop_quietest(&mut self) {
        let quietest = self.runs.iter().min_by_key(|(_, r)| r.last_post);
        if let Some(id) = quietest.map(|(id, _)| *id) {
            self.runs.remove(&id);
            self.whole_since = boss_clock_client::wall_now();
        }
    }
}

/// Why `line` may not be shown. The reason never repeats the text it
/// refuses.
fn may_show(line: &Line) -> Result<(), String> {
    if line.seq == 0 {
        return Err("lines are numbered from 1".into());
    }
    if line.line.trim().is_empty() {
        return Err("it says nothing".into());
    }
    let said = line.line.chars().count();
    if said > LINE_MAX {
        return Err(format!(
            "{said} characters, over the {LINE_MAX} a line may carry"
        ));
    }
    if line.line.chars().any(unshowable) {
        return Err("it spans lines, or carries a control character".into());
    }
    Ok(())
}

/// A character that breaks the line, drives a terminal, or reorders the
/// text around it so that a page shows something the run did not write.
fn unshowable(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: Uuid = Uuid::from_u128(0xA4E4);

    fn board() -> ProgressBoard {
        ProgressBoard::new(DateTime::UNIX_EPOCH)
    }

    fn line(seq: u64, said: &str) -> Line {
        Line {
            seq,
            at: DateTime::UNIX_EPOCH,
            kind: LineKind::Tool,
            line: said.into(),
        }
    }

    fn lines(seqs: std::ops::RangeInclusive<u64>) -> Vec<Line> {
        seqs.map(|n| line(n, &format!("step {n}"))).collect()
    }

    /// Every line held after `from`, page by page as a stream reads them.
    fn replay(board: &ProgressBoard, run: Uuid, mut from: u64, now: Instant) -> Vec<u64> {
        let mut seqs = Vec::new();
        loop {
            let page = board.after(run, from, now).lines;
            assert!(page.len() <= BATCH_MAX);
            match page.last() {
                Some(last) => from = last.seq,
                None => return seqs,
            }
            seqs.extend(page.iter().map(|l| l.seq));
        }
    }

    fn fill(board: &ProgressBoard, run: Uuid, last: u64, now: Instant) {
        let mut held = 0;
        while held < last {
            let to = last.min(held + BATCH_MAX as u64);
            held = board.post(run, lines(held + 1..=to), now).unwrap();
        }
    }

    #[test]
    fn lines_keep_their_order_and_a_replay_answers_only_what_follows() {
        let (board, now) = (board(), Instant::now());
        assert_eq!(board.post(RUN, lines(1..=3), now), Ok(3));
        // A retried post that overlaps adds only what is new.
        assert_eq!(board.post(RUN, lines(2..=5), now), Ok(5));
        assert_eq!(replay(&board, RUN, 0, now), [1, 2, 3, 4, 5]);
        assert_eq!(replay(&board, RUN, 3, now), [4, 5]);
        assert_eq!(board.after(RUN, 3, now).held, Some((1, 5)));
        // One run's lines are never another's.
        assert_eq!(board.after(Uuid::from_u128(9), 0, now).held, None);
        // Nothing sent asks where to send from.
        assert_eq!(board.post(RUN, vec![], now), Ok(5));
    }

    #[test]
    fn a_batch_past_the_last_line_held_is_refused_with_where_to_send_from() {
        let (board, now) = (board(), Instant::now());
        // A server that restarted holds nothing, and says so.
        assert_eq!(
            board.post(RUN, lines(8..=9), now),
            Err(Refused::Gap { held: 0 })
        );
        assert_eq!(board.post(RUN, lines(1..=2), now), Ok(2));
        assert_eq!(
            board.post(RUN, lines(4..=4), now),
            Err(Refused::Gap { held: 2 })
        );
        assert_eq!(replay(&board, RUN, 0, now), [1, 2]);
    }

    #[test]
    fn a_line_a_page_may_not_show_takes_its_batch_with_it() {
        let (board, now) = (board(), Instant::now());
        let secret = "x".repeat(LINE_MAX + 1);
        for bad in [
            secret.as_str(),
            "one\ntwo",
            "one\rtwo",
            "\u{1b}[31mred",
            "\0",
            "\u{9b}31m",
            "one\u{2028}two",
            "safe\u{202e}txt.exe",
            "\u{2066}hidden",
            "left\u{200e}right",
            "right\u{200f}left",
            "\u{61c}letter",
            " ",
            "",
        ] {
            let refused = board.post(RUN, vec![line(1, "fine"), line(2, bad)], now);
            let Err(Refused::Line { seq: 2, why }) = refused else {
                panic!("{bad:?} was not refused by its number: {refused:?}");
            };
            assert!(
                bad.trim().is_empty() || !why.contains(bad),
                "the reason repeats the text: {why}"
            );
        }
        for order in [
            vec![line(0, "a")],
            vec![line(1, "a"), line(3, "b")],
            vec![line(1, "a"), line(1, "b")],
            vec![line(u64::MAX, "a"), line(1, "b")],
        ] {
            let refused = board.post(RUN, order, now);
            assert!(matches!(refused, Err(Refused::Line { .. })), "{refused:?}");
        }
        assert_eq!(board.after(RUN, 0, now).held, None, "nothing half taken");
        // Characters, not bytes; and joined emoji are ordinary text.
        let long = "é".repeat(LINE_MAX);
        assert_eq!(board.post(RUN, vec![line(1, &long)], now), Ok(1));
        assert_eq!(
            board.post(RUN, vec![line(2, "👩\u{200d}🔧 at work")], now),
            Ok(2)
        );
    }

    #[test]
    fn a_line_has_no_field_for_what_a_tool_was_given_or_answered() {
        let plain = serde_json::json!({
            "seq": 1, "at": "2026-12-27T04:00:00Z", "kind": "tool", "line": "Run the tests",
        });
        assert!(serde_json::from_value::<Line>(plain.clone()).is_ok());
        for extra in ["input", "output", "command"] {
            let mut more = plain.clone();
            more[extra] = "psql".into();
            assert!(serde_json::from_value::<Line>(more).is_err(), "{extra}");
        }
    }

    #[test]
    fn a_long_run_keeps_its_newest_lines() {
        let (board, now) = (board(), Instant::now());
        let last = LINES_KEPT as u64 + 10;
        fill(&board, RUN, last, now);
        assert_eq!(board.after(RUN, 0, now).held, Some((11, last)));
        assert_eq!(replay(&board, RUN, 0, now).len(), LINES_KEPT);
    }

    #[test]
    fn a_full_board_lets_the_quietest_run_go_and_says_it_did() {
        let (board, start) = (board(), Instant::now());
        for n in 0..RUNS_KEPT as u64 {
            let at = start + Duration::from_secs(n);
            board
                .post(Uuid::from_u128(n.into()), lines(1..=1), at)
                .unwrap();
        }
        // The first run speaks again, so the second is the quietest.
        let now = start + Duration::from_secs(60);
        board.post(Uuid::from_u128(0), lines(2..=2), now).unwrap();
        assert_eq!(
            board.after(RUN, 0, now).whole_since,
            DateTime::UNIX_EPOCH,
            "nothing dropped yet"
        );
        board.post(RUN, lines(1..=1), now).unwrap();
        assert_eq!(lock(&board.held).runs.len(), RUNS_KEPT);
        let gone = board.after(Uuid::from_u128(1), 0, now);
        assert_eq!(gone.held, None);
        assert!(gone.whole_since > DateTime::UNIX_EPOCH);
        assert!(board.after(Uuid::from_u128(0), 0, now).held.is_some());
    }

    #[test]
    fn a_run_long_quiet_is_let_go_whoever_looks_first() {
        let (board, start) = (board(), Instant::now());
        board.post(RUN, lines(1..=2), start).unwrap();
        let almost = start + KEPT_FOR - Duration::from_secs(1);
        assert!(board.after(RUN, 0, almost).held.is_some());
        let late = start + KEPT_FOR;
        // Another run's reader is enough to let it go.
        board.after(Uuid::from_u128(9), 0, late);
        assert!(lock(&board.held).runs.is_empty());
        let gone = board.after(RUN, 0, late);
        assert_eq!(gone.held, None);
        assert!(gone.whole_since > DateTime::UNIX_EPOCH);
        // A run that is only quiet is asked for its lines again.
        assert_eq!(
            board.post(RUN, lines(3..=3), late),
            Err(Refused::Gap { held: 0 })
        );
    }

    #[test]
    fn a_reader_that_never_reads_holds_no_post_back() {
        let (board, now) = (board(), Instant::now());
        let mut stuck = board.news();
        let _gone = board.news();
        fill(&board, RUN, LINES_KEPT as u64 * 3, now);
        // It wakes once, and finds the newest lines the board keeps.
        assert!(stuck.has_changed().unwrap());
        stuck.borrow_and_update();
        assert!(!stuck.has_changed().unwrap());
        let newest = LINES_KEPT as u64 * 3;
        assert_eq!(replay(&board, RUN, 0, now).last(), Some(&newest));
        // A retried post is no news.
        board.post(RUN, lines(newest..=newest), now).unwrap();
        assert!(!stuck.has_changed().unwrap());
    }

    #[test]
    fn streams_are_counted_and_a_closed_one_gives_its_place_back() {
        let board = board();
        let mut seats: Vec<Seat> = (0..READERS_EACH)
            .map(|_| board.sit("one").expect("a place"))
            .collect();
        assert!(board.sit("one").is_none(), "one reader holds its share");
        seats.pop();
        seats.push(board.sit("one").expect("the place it gave back"));
        for n in 0..READERS_MAX - READERS_EACH {
            seats.push(board.sit(&format!("reader-{n}")).expect("a place"));
        }
        assert!(board.sit("late").is_none(), "the board is full");
        seats.clear();
        assert!(lock(&board.held).readers.is_empty(), "nothing is kept");
        assert!(board.sit("late").is_some());
    }
}
