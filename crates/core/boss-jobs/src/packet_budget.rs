//! A packet's budget under the event bound (backlog 4f8783fb, design
//! 6ab85352 car 1, decided 2026-11-13).
//!
//! Every Job or Step write stages ONE state event carrying the whole
//! row (`events.rs`), and the outbox refuses any event that encodes
//! over [`BOUND`] — NATS's 1 MiB payload less a 64 KiB margin. So the
//! cost of a write is the size of the packet, not of the change, and a
//! packet that grows to the bound can take no further write of any kind:
//! no annotation, no step move, no close. Measured 2026-10-15 on
//! 6cd6c935 (a short note refused at 983,662 bytes, answered 500) and
//! 2026-11-13 on 044b189b, whose last staged event sits about 26 bytes
//! under the bound, too close for its own close.
//!
//! The bound stays (the item forbids raising it). Under it each packet
//! keeps a budget, judged on the encoded state event a write is about to
//! stage — measured by the outbox's own [`encoded_len`], so the budget
//! and the bound cannot disagree about a size:
//!
//! - at [`WARN_AT`] (half the bound) a write lands and its answer carries
//!   a [`SizeWarning`], so nobody learns of the wall by hitting it;
//! - at [`BUDGET`] (three quarters) a write that GROWS the row is
//!   refused, naming the size, the budget, the bound and the recovery dependency;
//! - a write that holds or shrinks the row, and a close or a status move,
//!   is never refused by the budget. The 25% reserve (245,760 bytes) is
//!   far more than any close adds (a date, an instant, an outcome: under
//!   a hundred bytes), so closure is guaranteed by construction for every
//!   packet that stayed under its budget;
//! - over the bound itself no write that carries the row can be staged —
//!   the bus could never carry it — and that refusal names the recovery
//!   dependency too, instead of reading as a storage outage;
//! - a conditional write also checks its receipt event against the bound.
//!   The state event alone is subject to the growth budget;
//! - EXCEPT THE CLOSE (backlog b96df4f8). A packet that grew past the
//!   bound before this budget existed had no reserve to spend, and its
//!   close was refused like any write: 044b189b (~984 KB, 762 keys, used
//!   as a mailbox) stood open from 2026-11-03 with every step terminal,
//!   misleading every liveness reader. A close whose whole-row event is
//!   over the bound stages [`close_event`]'s bounded fact instead — the
//!   close's own fields and the sha256 of the row it leaves — which the
//!   rebuild applies and checks against that digest. Closure no longer
//!   depends on the packet having stayed small.
//!
//! "Grows" is judged on `metadata`, the map every annotation writes:
//! its encoding after the write against its encoding as the write FOUND
//! it under the row lock. The fixed columns move by a few bytes on a
//! status or date change, and those writes are exactly the ones the
//! reserve exists to admit.

use boss_core::event::Event;
use boss_core::job::{Job, JobId, JobStatus};
use boss_core::publisher::EventStamp;
use boss_events::outbox::{MAX_STAGED_EVENT_BYTES, encoded_len};
use serde_json::{Map, Value};

/// The outbox's bound, read from the outbox — never a copy of it.
pub const BOUND: usize = MAX_STAGED_EVENT_BYTES;
/// Half the bound: a write at or past it lands and says so (491,520).
pub const WARN_AT: usize = BOUND / 2;
/// Three quarters of the bound: a write at or past it that grows the
/// packet is refused (737,280).
pub const BUDGET: usize = BOUND / 4 * 3;
/// The inclusive lower edge of the cohort within 10% below the budget.
pub(crate) const NEAR_BUDGET: usize = BUDGET - BUDGET / 10;
/// Existing values need the migration in design 6ab85352, car 4.
const RECOVERY: &str =
    "Externalising existing values requires the reviewed migration tracked in backlog 4f8783fb.";
/// The response header a write past [`WARN_AT`] carries: a
/// [`SizeWarning`] as JSON. A header, not a body, because the merge
/// doors answer 204, which carries no body.
pub const WARNING_HEADER: &str = "boss-size-warning";
/// Every refusal's text starts with this, so a door that only sees the
/// error's words still answers 413 rather than 500.
pub const REFUSAL_PREFIX: &str = "packet event budget refused:";

/// A write the budget or the bound refused. Nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The packet (Job id) the event is about — a step event names its
    /// Job, because recovery works on the packet.
    pub packet: String,
    /// The event kind, including a conditional receipt marker.
    pub kind: String,
    /// What the event would have encoded to.
    pub event_bytes: usize,
    /// True when the event is over the bound itself; false when it is
    /// under the bound and refused only because it grows a packet at or
    /// past its budget.
    pub over_bound: bool,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (packet, kind, bytes) = (&self.packet, &self.kind, self.event_bytes);
        if self.over_bound {
            write!(
                f,
                "{REFUSAL_PREFIX} job {packet}: its {kind} event would encode to {bytes} bytes, \
                 over the {BOUND}-byte event bound, which the bus (NATS max_payload, 1 MiB) \
                 could never carry; the packet budget is {BUDGET} bytes."
            )?;
        } else {
            write!(
                f,
                "{REFUSAL_PREFIX} this write grows job {packet}, and its {kind} event would \
                 encode to {bytes} bytes, at or over the packet budget of {BUDGET} bytes (three \
                 quarters of the {BOUND}-byte event bound)."
            )?;
        }
        f.write_str(" Nothing was written. Existing packet data was retained.")?;
        if !self.over_bound {
            f.write_str(
                " Within the event bound, this budget permits writes that hold or shrink the \
                 packet, step transitions and closure.",
            )?;
        }
        write!(f, " {RECOVERY}")
    }
}

/// What a write past [`WARN_AT`] answers beside its success.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SizeWarning {
    pub event_bytes: usize,
    pub warn_at: usize,
    pub budget: usize,
    pub bound: usize,
    /// Recovery guidance in the legacy string field.
    pub door: String,
}

/// The packet a state event is about: a step's names its Job
/// (`job_id`), a Job's is its own `id`.
fn packet_of(event: &Event) -> String {
    ["job_id", "id"]
        .iter()
        .find_map(|key| event.payload.get(key).and_then(Value::as_str))
        .unwrap_or("?")
        .to_string()
}

fn bytes_of(event: &Event) -> usize {
    // An event the outbox cannot encode it cannot stage either, so it
    // measures as over everything rather than as nothing.
    encoded_len(event).unwrap_or(usize::MAX)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct JobUpdateBudgetCounts {
    pub(crate) warning_band: usize,
    pub(crate) near_budget: usize,
    pub(crate) at_or_over_budget: usize,
}

/// Count disjoint budget bands on a bounded page of current job updates
/// the caller has already authorized. The stamp describes
/// this measurement's envelope, since a future write may change it.
pub(crate) fn count_current_job_updates(
    jobs: impl IntoIterator<Item = Job>,
    stamp: &EventStamp,
) -> Result<JobUpdateBudgetCounts, String> {
    let mut counts = JobUpdateBudgetCounts::default();
    for job in jobs {
        let row = serde_json::to_value(&job).map_err(|error| error.to_string())?;
        let event = stamp
            .clone()
            .with_partition(job.partition)
            .event(crate::events::JOB_UPDATED, row);
        let bytes = encoded_len(&event)?;
        if bytes >= BUDGET {
            counts.at_or_over_budget += 1;
        } else if bytes >= NEAR_BUDGET {
            counts.near_budget += 1;
        } else if bytes >= WARN_AT {
            counts.warning_band += 1;
        }
    }
    Ok(counts)
}

pub(crate) fn metadata_bytes(metadata: &Value) -> usize {
    serde_json::to_vec(metadata).map_or(usize::MAX, |b| b.len())
}

/// Judge one state event before it is staged. `grows` says whether the
/// write makes the row larger; a close, a status move or any write that
/// holds or shrinks the row passes `false` and meets only the bound.
pub fn admit(event: &Event, grows: bool) -> Result<(), Refusal> {
    let event_bytes = bytes_of(event);
    let over_bound = event_bytes > BOUND;
    if over_bound || (grows && event_bytes >= BUDGET) {
        return Err(Refusal {
            packet: packet_of(event),
            kind: event.kind.clone(),
            event_bytes,
            over_bound,
        });
    }
    Ok(())
}

/// Judge a write's state event against the metadata the write FOUND on
/// the row (read under its lock): it grows the packet when the
/// `metadata` it stages encodes larger than that.
pub fn admit_against(event: &Event, found: &Value) -> Result<(), Refusal> {
    let staged = event.payload.get("metadata").unwrap_or(&Value::Null);
    admit(event, metadata_bytes(staged) > metadata_bytes(found))
}

/// Judge a whole-row write's `jobs.job.updated` (the job PUT: its
/// events are built by the door and handed to the adapter). A write that
/// MOVES the status — a hand close, a cancel — meets only the bound, the
/// same as every other close: a finished status does not move again, so
/// that admission is spent once per packet. Any other whole-row write is
/// judged against the metadata the adapter found under its lock.
pub fn admit_whole_row(events: &[Event], moves_status: bool, found: &Value) -> Result<(), Refusal> {
    events
        .iter()
        .filter(|event| event.kind == crate::events::JOB_UPDATED)
        .try_for_each(|event| {
            if moves_status {
                admit(event, false)
            } else {
                admit_against(event, found)
            }
        })
}

/// What a close stages for a packet whose whole row is over the bound:
/// the payload of [`crate::events::JOB_CLOSED_OVER_BOUND`] (backlog
/// b96df4f8). The close's own fields, which the rebuild applies to the
/// row the log has already built, and the digest of the row the close
/// leaves, so the record proves the post-close row without carrying it:
/// a rebuild that does not reproduce the digest counts the close
/// (`bounded_closes_unreproduced`) and goes on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BoundedClose {
    /// The packet closed.
    pub id: JobId,
    /// The status the close moved it to.
    pub status: JobStatus,
    pub closed_on: Option<chrono::NaiveDate>,
    /// The metadata keys the close owns (`closed_at`, `outcome`),
    /// merged over the row as it stood — the same merge the close's one
    /// UPDATE made.
    pub merged: Map<String, Value>,
    /// The scratch keys the close purged from the row
    /// ([`crate::scratch`]), which the rebuild removes after the merge.
    /// Absent on a close that purged none, so every delta recorded before
    /// the scratch area existed reads as one that purged nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub purged: Vec<String>,
    /// [`row_digest`] of the post-close row.
    pub row_sha256: String,
    pub row_bytes: usize,
    /// What the whole-row event would have encoded to: why this one was
    /// staged instead.
    pub whole_row_event_bytes: usize,
    pub bound: usize,
}

/// The digest and size of a Job row as its whole-row state event
/// carries it — `serde_json::to_vec` of the row's JSON value, without
/// the stamp's `_actor` / `_partition`, which describe the write and
/// not the row — with its priority spelt as [`digest_of`] says. One
/// function, so the close that records a digest and the rebuild that
/// checks it cannot spell the encoding two ways.
pub fn row_digest(job: &Job) -> (String, usize) {
    digest_of(serde_json::to_value(job).unwrap_or_default())
}

/// A priority with a stored word is digested AS that word, however the
/// row serves it (backlog 9ca42fe5, design 67f17da0 D5, readers first).
/// The log keeps each digest as it was taken, over a row that spelt the
/// word, and since 2026-12-13 the row serves the number, so the same row
/// hashed as served is something else. Measured 2026-12-12 on the one bounded close in the
/// log, 044b189b: its served row hashes to the recorded 0ff7cca5 (982,886
/// bytes) with `"standard"` and not with `200` (982,879). The rebuild
/// would count that close unreproduced at every run, and a translation's
/// replay, which refuses on this digest, would end the rebuild.
fn digest_of(mut row: Value) -> (String, usize) {
    let stored = row
        .get("priority")
        .and_then(boss_core::priority::on_wire)
        .and_then(boss_core::priority::word);
    if let Some(word) = stored {
        row["priority"] = word.into();
    }
    let bytes = serde_json::to_vec(&row).unwrap_or_default();
    (boss_core::evidence::sha256_hex(&bytes), bytes.len())
}

/// The state event a close stages for the post-close row `closed`.
///
/// The whole row ([`crate::events::JOB_UPDATED`]) whenever it fits under
/// the bound — every close of a packet that kept its reserve, which is
/// every packet since the budget landed. Over the bound, the
/// [`BoundedClose`] delta instead, never the refusal: that refusal left
/// 044b189b open with every step terminal, and no write could ever have
/// repaired it, because every repair write carried the same row (backlog
/// b96df4f8). Still judged against the bound itself, so it can only be
/// refused if the close's own `merged` keys were somehow over it.
pub fn close_event(
    stamp: &EventStamp,
    closed: &Job,
    merged: &Map<String, Value>,
) -> Result<Event, Refusal> {
    close_event_purging(stamp, closed, merged, &[])
}

/// [`close_event`] for a close that purged `purged`, the scratch keys
/// ([`crate::scratch`]) it dropped from the row: `closed` is the row
/// without them, and a bounded delta names them so the rebuild reaches
/// the row its digest names.
pub fn close_event_purging(
    stamp: &EventStamp,
    closed: &Job,
    merged: &Map<String, Value>,
    purged: &[String],
) -> Result<Event, Refusal> {
    let row = serde_json::to_value(closed).unwrap_or_default();
    let whole = stamp.event(crate::events::JOB_UPDATED, row.clone());
    let whole_row_event_bytes = match admit(&whole, false) {
        Ok(()) => return Ok(whole),
        Err(refusal) => refusal.event_bytes,
    };
    let (row_sha256, row_bytes) = digest_of(row);
    let delta = BoundedClose {
        id: closed.id,
        status: closed.status,
        closed_on: closed.closed_on,
        merged: merged.clone(),
        purged: purged.to_vec(),
        row_sha256,
        row_bytes,
        whole_row_event_bytes,
        bound: BOUND,
    };
    let bounded = stamp.event(
        crate::events::JOB_CLOSED_OVER_BOUND,
        serde_json::to_value(&delta).unwrap_or_default(),
    );
    admit(&bounded, false).map(|()| bounded)
}

/// The warning a landed write's state event earns, if it is past
/// [`WARN_AT`].
pub fn warning(event: &Event) -> Option<SizeWarning> {
    let event_bytes = bytes_of(event);
    (event_bytes >= WARN_AT).then(|| SizeWarning {
        event_bytes,
        warn_at: WARN_AT,
        budget: BUDGET,
        bound: BOUND,
        door: format!("Job {}. {RECOVERY}", packet_of(event)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(kind: &str, payload: Value) -> Event {
        Event::new("jobs", kind, payload, chrono::Utc::now())
    }

    /// A job event whose metadata holds one value of `n` bytes.
    fn job_event(n: usize) -> Event {
        event(
            "jobs.job.updated",
            json!({"id": "job-1", "metadata": {"evidence": "e".repeat(n)}}),
        )
    }

    #[test]
    fn the_budget_is_derived_from_the_outbox_bound_and_nothing_else() {
        assert_eq!(BOUND, 983_040);
        assert_eq!(WARN_AT, 491_520);
        assert_eq!(BUDGET, 737_280);
        assert_eq!(BOUND - BUDGET, 245_760, "the reserve a close draws on");
    }

    #[test]
    fn current_job_update_count_classifies_inclusive_byte_thresholds() {
        use boss_core::actor::ActorId;
        use boss_core::job::{Priority, Subject};

        let stamp = EventStamp::new("jobs", ActorId::Human("emp-operator".into()));
        let row_at = |target: usize| {
            let mut job = Job::new(
                "fixture",
                Subject::new("asset", "fixture"),
                "synthetic packet",
                "emp-operator",
                Priority::Standard,
                stamp.timestamp.date_naive(),
            );
            job.metadata = json!({"padding": ""});
            let empty = stamp.clone().with_partition(job.partition).event(
                crate::events::JOB_UPDATED,
                serde_json::to_value(&job).unwrap(),
            );
            job.metadata["padding"] = json!("a".repeat(target - encoded_len(&empty).unwrap()));
            job
        };

        for (size, (warning_band, near_budget, at_or_over_budget)) in [
            (WARN_AT - 1, (0, 0, 0)),
            (WARN_AT, (1, 0, 0)),
            (NEAR_BUDGET - 1, (1, 0, 0)),
            (NEAR_BUDGET, (0, 1, 0)),
            (BUDGET - 1, (0, 1, 0)),
            (BUDGET, (0, 0, 1)),
            (BOUND + 1, (0, 0, 1)),
        ] {
            assert_eq!(
                count_current_job_updates([row_at(size)], &stamp),
                Ok(JobUpdateBudgetCounts {
                    warning_band,
                    near_budget,
                    at_or_over_budget,
                }),
                "{size}-byte event"
            );
        }
    }

    /// The digest in a close already logged was taken over a row that
    /// spelt its priority as a word (backlog 9ca42fe5). The same row with
    /// the number that word migrates to must hash to it, or every rebuild
    /// after the number is served counts that close as unreproduced. A
    /// number between the words never had one and hashes as itself.
    #[test]
    fn a_recorded_row_digest_holds_when_the_priority_is_served_as_its_number() {
        use boss_core::job::{Priority, Subject};

        let hashed = |row: &Value| {
            let bytes = serde_json::to_vec(row).unwrap();
            (boss_core::evidence::sha256_hex(&bytes), bytes.len())
        };
        let bands = boss_core::priority::bands().unwrap();
        let mut words = 0;
        for (word, &number) in bands.all().iter().flat_map(|band| &band.migrates_from) {
            words += 1;
            let job = Job::new(
                "fixture",
                Subject::new("asset", "fixture"),
                "closed over the bound",
                "emp-operator",
                Priority::try_from(number).unwrap(),
                chrono::NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
            );
            let mut recorded = serde_json::to_value(&job).unwrap();
            recorded["priority"] = json!(word);
            let mut served = recorded.clone();
            served["priority"] = json!(number);
            let digest = hashed(&recorded);
            assert_eq!(digest_of(recorded), digest, "as recorded, {word}");
            assert_eq!(digest_of(served), digest, "served as {number}, {word}");
            assert_eq!(row_digest(&job), digest, "the row itself, {word}");
        }
        assert_eq!(words, 4, "every word a row was ever digested under");

        let between = json!({"priority": 650});
        let digest = hashed(&between);
        assert_eq!(digest_of(between), digest);
    }

    #[test]
    fn a_growing_event_at_the_budget_is_refused_and_under_it_admitted() {
        let at = job_event(BUDGET);
        assert!(bytes_of(&at) >= BUDGET);
        let refusal = admit(&at, true).expect_err("refused at the budget");
        assert!(!refusal.over_bound);
        assert_eq!(refusal.packet, "job-1");
        assert!(admit(&job_event(BUDGET - 1_000), true).is_ok());
    }

    #[test]
    fn a_write_that_does_not_grow_is_admitted_up_to_the_bound() {
        assert!(admit(&job_event(BOUND - 1_000), false).is_ok());
        let over = admit(&job_event(BOUND), false).expect_err("over the bound");
        assert!(over.over_bound, "only the bound refuses a close: {over}");
    }

    #[test]
    fn growth_is_judged_against_the_metadata_the_write_found() {
        let staged = job_event(BUDGET);
        let same = json!({"evidence": "e".repeat(BUDGET)});
        let smaller = json!({"evidence": "e".repeat(BUDGET - 10)});
        let larger = json!({"evidence": "e".repeat(BUDGET + 10)});
        assert!(admit_against(&staged, &same).is_ok(), "a write that holds");
        assert!(
            admit_against(&staged, &larger).is_ok(),
            "a write that shrinks"
        );
        assert!(
            admit_against(&staged, &smaller).is_err(),
            "a write that grows"
        );
    }

    #[test]
    fn a_step_event_names_the_packet_its_step_belongs_to() {
        let step = event(
            "jobs.step.updated",
            json!({"id": "step-1", "job_id": "job-1", "metadata": {"t": "t".repeat(BUDGET)}}),
        );
        let refusal = admit(&step, true).expect_err("refused");
        assert_eq!(refusal.packet, "job-1");
        assert!(refusal.to_string().contains("job job-1"));
    }

    #[test]
    fn a_refusal_names_its_size_the_budget_the_bound_and_recovery() {
        for (n, grows) in [(BUDGET, true), (BOUND, false)] {
            let refusal = admit(&job_event(n), grows).expect_err("refused");
            let text = refusal.to_string();
            for needle in [
                REFUSAL_PREFIX.to_string(),
                refusal.event_bytes.to_string(),
                BUDGET.to_string(),
                BOUND.to_string(),
                RECOVERY.to_string(),
                "Nothing was written".to_string(),
                "Existing packet data was retained".to_string(),
            ] {
                assert!(text.starts_with(REFUSAL_PREFIX), "{text}");
                assert!(text.contains(&needle), "names {needle}: {text}");
            }
        }
    }

    #[test]
    fn a_warning_starts_at_half_the_bound() {
        assert!(warning(&job_event(WARN_AT - 1_000)).is_none());
        let w = warning(&job_event(WARN_AT)).expect("a warning at half");
        assert_eq!((w.warn_at, w.budget, w.bound), (WARN_AT, BUDGET, BOUND));
        assert_eq!(w.door, format!("Job job-1. {RECOVERY}"));
        assert!(w.event_bytes >= WARN_AT);
    }
}
