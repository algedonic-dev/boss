//! WHAT URGENT WORK NEEDS IS WORKED AT ITS RANK (backlog 95c4b516;
//! David, 2026-12-29: "urgent jobs should be getting worked at priority
//! regardless of the step they are at").
//!
//! An item that waits is passed over by every pull, and what it waits on
//! was ranked by its own priority, so urgent work stood still behind
//! about 1,600 standard packets while the queue looked correct. So a
//! packet LENDS its rank along two edges:
//!
//! - to the packet it waits on (`metadata.waiting_on`), whatever step of
//!   it the wait names;
//! - to each open car that delivers it, as its item, in part or among the
//!   others it answers, so a car's review and its items rank alike.
//!
//! Work someone put off lends along neither: it needs nothing now.
//!
//! Loans follow chains. Nothing is written: the loan is derived from the
//! open packets at each read, so it ends when the lender closes or stops
//! waiting, and the borrower's own priority never moves. The queue
//! reader, both station pulls, the urgent-first guard and `boss
//! dispatch`'s door all take it from here, so none of them can rank one
//! packet two ways (CLAUDE.md 9a).

use std::collections::BTreeMap;

use boss_core::job::{Job, JobStatus, Priority};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where the loans in the caller's scope are served. The router spells
/// this path as a literal, for the pin that reads its source.
pub const LENT_RANKS_PATH: &str = "/api/stations/lent-ranks";

/// The shortest id prefix a `waiting_on` edge may name, as the
/// `?waiting_on=` filter reads it.
const PREFIX_MIN: usize = 8;

/// The metadata [`LentRanks::over`] reads of a packet: its waits, its
/// deferral, and the items a car delivers.
const KEYS: [&str; 5] = [
    crate::block::WAITING_ON,
    crate::block::WAITING_UNTIL,
    crate::car::BACKLOG_ITEM,
    crate::car::PARTIAL_ITEM,
    crate::car::ALSO_ANSWERS,
];

/// The page one read takes of the open packets at a time.
const PAGE: i64 = 1000;

/// One raise: the rank, and the packet whose own priority it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loan {
    pub priority: Priority,
    pub lent_by: String,
}

impl Loan {
    /// "urgent because 5dd77f43 needs it".
    pub fn said(&self) -> String {
        let lender: String = self.lent_by.chars().take(8).collect();
        format!("{} because {lender} needs it", self.priority)
    }
}

/// Every packet lent a rank above its own, by id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LentRanks(BTreeMap<String, Loan>);

impl LentRanks {
    /// The loans among the open packets `scope` admits, for a reader that
    /// holds none of them: no steps, and of each packet only [`KEYS`].
    pub async fn read<R: crate::JobsRepository + ?Sized>(
        jobs: &R,
        scope: &crate::port::JobScope,
    ) -> Result<Self, crate::JobsError> {
        let open = crate::port::JobFilter {
            status: Some(JobStatus::Open),
            scope: scope.clone(),
            ..Default::default()
        };
        let packets = crate::list_every::list_every_keeping(jobs, &open, Some(&KEYS), PAGE).await?;
        Ok(Self::over(&packets))
    }

    /// PURE: the loans among `jobs`, the open packets one read holds.
    ///
    /// Lenders are taken highest first (then oldest, then by id), and a
    /// packet already at or above a rank is not walked again for it: the
    /// first loan to reach a packet is its highest, a cycle ends where it
    /// began, and the answer does not depend on the read's order.
    pub fn over<'a>(jobs: impl IntoIterator<Item = &'a Job>) -> Self {
        let open: BTreeMap<String, &Job> = jobs
            .into_iter()
            .filter(|job| job.status == JobStatus::Open)
            .map(|job| (job.id.to_string(), job))
            .collect();
        let mut lends: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (id, job) in &open {
            if let Some(blocker) = crate::block::waits_on(&job.metadata)
                && let Some(blocker) = named(&open, blocker)
            {
                lends.entry(id).or_default().push(blocker);
            }
            for item in delivers(job).filter_map(|item| named(&open, item)) {
                lends.entry(item).or_default().push(id);
            }
        }
        // Work someone put off needs nothing now, whichever edge it is on.
        lends.retain(|id, _| {
            !open.get(*id).is_some_and(|job| {
                matches!(
                    crate::block::withheld(job),
                    crate::block::Withheld::Deferred(_)
                )
            })
        });
        let mut lenders: Vec<(&str, &Job)> = lends
            .keys()
            .filter_map(|id| open.get(*id).map(|job| (*id, *job)))
            .collect();
        lenders.sort_by_key(|(id, job)| {
            (
                std::cmp::Reverse(job.priority.number()),
                job.opened_on,
                id.to_string(),
            )
        });
        let mut loans: BTreeMap<String, Loan> = BTreeMap::new();
        for (lender, job) in lenders {
            let mut from = vec![lender];
            while let Some(at) = from.pop() {
                for borrower in lends.get(at).into_iter().flatten() {
                    let above = open
                        .get(*borrower)
                        .is_some_and(|own| job.priority.number() > own.priority.number());
                    if above && !loans.contains_key(*borrower) {
                        loans.insert(
                            borrower.to_string(),
                            Loan {
                                priority: job.priority,
                                lent_by: lender.to_string(),
                            },
                        );
                        from.push(borrower);
                    }
                }
            }
        }
        Self(loans)
    }

    /// The loan `id` holds, when it holds one.
    pub fn of(&self, id: &str) -> Option<&Loan> {
        self.0.get(id)
    }

    /// The rank `job` is worked at: its own, or the one it is lent.
    pub fn rank(&self, job: &Job) -> Priority {
        self.above(&job.id.to_string(), job.priority)
    }

    /// The rank of packet `id`, whose rank without a loan is `own`.
    pub fn above(&self, id: &str, own: Priority) -> Priority {
        crate::urgent_first::rank(own, self.of(id).map(|loan| loan.priority))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Only the loans of the packets `keep` names.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.0.retain(|id, _| keep(id));
    }
}

/// The open packet an edge names by full id, or by a prefix that names
/// one packet only.
fn named<'a>(open: &'a BTreeMap<String, &Job>, edge: &str) -> Option<&'a str> {
    if let Some((id, _)) = open.get_key_value(edge) {
        return Some(id);
    }
    if edge.len() < PREFIX_MIN {
        return None;
    }
    let mut hits = open
        .range(edge.to_string()..)
        .map(|(id, _)| id.as_str())
        .take_while(|id| id.starts_with(edge));
    match (hits.next(), hits.next()) {
        (Some(id), None) => Some(id),
        _ => None,
    }
}

/// The item a car carries whole or in part, when `job` is a car naming one.
pub(crate) fn car_item(job: &Job) -> Option<&str> {
    (job.kind == crate::regions::CAR_KIND)
        .then(|| {
            [crate::car::BACKLOG_ITEM, crate::car::PARTIAL_ITEM]
                .iter()
                .filter_map(|key| job.metadata.get(*key).and_then(Value::as_str))
                .find(|id| !id.is_empty())
        })
        .flatten()
}

/// Every item a car delivers: its own, and the others it answers.
fn delivers(job: &Job) -> impl Iterator<Item = &str> {
    let answered = (job.kind == crate::regions::CAR_KIND)
        .then(|| crate::car::answered_beside(&job.metadata))
        .into_iter()
        .flatten();
    car_item(job).into_iter().chain(answered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JobsRepository;
    use boss_core::job::Subject;
    use serde_json::json;

    fn job(kind: &str, priority: Priority, metadata: Value) -> Job {
        let mut job = Job::new(
            kind,
            Subject::new("custom", "x"),
            "t",
            "emp-1",
            priority,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
        );
        job.status = JobStatus::Open;
        job.metadata = metadata;
        job
    }

    fn item(priority: Priority, waits_on: Option<&Job>) -> Job {
        let edge = waits_on.map_or(json!({}), |on| json!({"waiting_on": on.id.to_string()}));
        job("backlog-item", priority, edge)
    }

    fn lent<'a>(ranks: &'a LentRanks, job: &Job) -> Option<(Priority, &'a str)> {
        ranks
            .of(&job.id.to_string())
            .map(|loan| (loan.priority, loan.lent_by.as_str()))
    }

    /// 631e65d8 stood two steps behind urgent 5dd77f43, so a loan follows
    /// the chain, and it names the packet whose urgency it is.
    #[test]
    fn a_blocker_is_lent_the_rank_of_what_waits_on_it_through_a_chain() {
        let last = item(Priority::Standard, None);
        let middle = item(Priority::Standard, Some(&last));
        let urgent = item(Priority::Urgent, Some(&middle));
        let other = item(Priority::Standard, None);
        let from = urgent.id.to_string();
        let ranks = LentRanks::over([&last, &middle, &urgent, &other]);
        for borrower in [&middle, &last] {
            assert_eq!(
                lent(&ranks, borrower),
                Some((Priority::Urgent, from.as_str()))
            );
            assert_eq!(ranks.rank(borrower), Priority::Urgent);
            assert_eq!(
                borrower.priority,
                Priority::Standard,
                "its own is not moved"
            );
        }
        assert_eq!(lent(&ranks, &urgent), None);
        assert_eq!(ranks.rank(&other), Priority::Standard);
        assert_eq!(
            ranks.of(&last.id.to_string()).unwrap().said(),
            format!("urgent because {} needs it", &from[..8])
        );
    }

    #[test]
    fn a_cycle_ends_and_the_highest_lender_wins_in_any_order() {
        let mut a = item(Priority::Standard, None);
        let b = item(Priority::Urgent, Some(&a));
        a.metadata = json!({"waiting_on": b.id.to_string()});
        let emergency = item(Priority::Emergency, Some(&a));
        let from = emergency.id.to_string();
        let forward = LentRanks::over([&a, &b, &emergency]);
        assert_eq!(
            lent(&forward, &a),
            Some((Priority::Emergency, from.as_str()))
        );
        assert_eq!(
            lent(&forward, &b),
            Some((Priority::Emergency, from.as_str()))
        );
        assert_eq!(forward, LentRanks::over([&emergency, &b, &a]));
    }

    /// The raise is derived, so it ends with its cause.
    #[test]
    fn a_loan_ends_when_the_lender_closes_stops_waiting_or_is_put_off() {
        let blocker = item(Priority::Standard, None);
        let waiting = item(Priority::try_from(500).unwrap(), Some(&blocker));
        assert!(!LentRanks::over([&blocker, &waiting]).is_empty());

        let mut closed = waiting.clone();
        closed.status = JobStatus::Closed;
        let mut freed = waiting.clone();
        freed.metadata = json!({"waiting_on": ""});
        let mut put_off = waiting.clone();
        put_off.metadata[crate::block::WAITING_UNTIL] = json!({
            "until": "January", "why": "w", "decided_by": "emp-1",
            "by": "emp-1", "at": "2026-12-01T00:00:00Z",
        });
        for ended in [&closed, &freed, &put_off] {
            assert!(LentRanks::over([&blocker, ended]).is_empty(), "{ended:?}");
        }
    }

    /// Car f68c20ad stood at 200 while it built part of urgent 4d416279,
    /// and its ready review was passed over.
    #[test]
    fn a_car_is_lent_its_items_rank_and_what_its_item_is_lent() {
        for key in [crate::car::BACKLOG_ITEM, crate::car::PARTIAL_ITEM] {
            let own = item(Priority::Urgent, None);
            let needed = item(Priority::Standard, None);
            let waiting = item(Priority::Emergency, Some(&needed));
            let car = |of: &Job| {
                job(
                    crate::regions::CAR_KIND,
                    Priority::Standard,
                    json!({key: of.id.to_string()}),
                )
            };
            let (direct, chained) = (car(&own), car(&needed));
            let ranks = LentRanks::over([&own, &needed, &waiting, &direct, &chained]);
            assert_eq!(ranks.rank(&direct), Priority::Urgent, "{key}");
            assert_eq!(ranks.rank(&chained), Priority::Emergency, "{key}");
        }
    }

    /// Review 2bf455e9 F1: a car delivers its [`crate::car::ALSO_ANSWERS`]
    /// too, so an urgent one of them lends as the car's own item does.
    #[test]
    fn a_car_is_lent_the_rank_of_every_item_it_delivers() {
        let own = item(Priority::Standard, None);
        let also = item(Priority::Standard, None);
        let urgent = item(Priority::Urgent, None);
        let car = job(
            crate::regions::CAR_KIND,
            Priority::Standard,
            json!({
                (crate::car::BACKLOG_ITEM): own.id.to_string(),
                (crate::car::ALSO_ANSWERS): [also.id.to_string(), urgent.id.to_string()],
            }),
        );
        let ranks = LentRanks::over([&own, &also, &urgent, &car]);
        let from = urgent.id.to_string();
        assert_eq!(lent(&ranks, &car), Some((Priority::Urgent, from.as_str())));
        assert_eq!(lent(&ranks, &own), None, "the car lends its items nothing");
    }

    /// Review 2bf455e9 F2: an item someone put off lends its cars nothing,
    /// whichever key names it, and lends again once the deferral is off.
    #[test]
    fn a_put_off_item_lends_its_cars_nothing() {
        let high = item(Priority::try_from(500).unwrap(), None);
        let mut put_off = high.clone();
        put_off.metadata[crate::block::WAITING_UNTIL] = json!({
            "until": "January", "why": "w", "decided_by": "emp-1",
            "by": "emp-1", "at": "2026-12-01T00:00:00Z",
        });
        let id = high.id.to_string();
        for edge in [
            json!({(crate::car::BACKLOG_ITEM): id}),
            json!({(crate::car::PARTIAL_ITEM): id}),
            json!({(crate::car::ALSO_ANSWERS): [id]}),
        ] {
            let car = job(crate::regions::CAR_KIND, Priority::Standard, edge);
            assert!(LentRanks::over([&put_off, &car]).is_empty(), "{car:?}");
            assert!(!LentRanks::over([&high, &car]).is_empty(), "{car:?}");
        }
    }

    #[test]
    fn a_wait_named_by_prefix_lends_and_an_ambiguous_or_short_one_does_not() {
        let blocker = item(Priority::Standard, None);
        let id = blocker.id.to_string();
        for (edge, raised) in [
            (&id[..8], true),
            (&id[..7], false),
            ("ffffffff-none", false),
        ] {
            let waiting = job(
                "backlog-item",
                Priority::Urgent,
                json!({"waiting_on": edge}),
            );
            let ranks = LentRanks::over([&blocker, &waiting]);
            assert_eq!(!ranks.is_empty(), raised, "{edge}");
        }
        let mut twin = blocker.clone();
        let flipped = if id.ends_with('0') { "1" } else { "0" };
        let beside = format!("{}{flipped}", &id[..id.len() - 1]);
        twin.id = boss_core::job::JobId::from_uuid(beside.parse().unwrap());
        let waiting = job(
            "backlog-item",
            Priority::Urgent,
            json!({"waiting_on": &id[..8]}),
        );
        assert!(LentRanks::over([&blocker, &twin, &waiting]).is_empty());
    }

    /// A read of [`KEYS`] alone lends what the whole packets lend: a wait, a
    /// deferral that lends nothing, and a car's item under each key.
    #[tokio::test]
    async fn the_keys_read_alone_lend_what_whole_packets_lend() {
        let high = Priority::try_from(500).unwrap();
        let needed = item(Priority::Standard, None);
        let waiting = item(Priority::Urgent, Some(&needed));
        let kept = item(Priority::Standard, None);
        let put_off = item(high, Some(&kept));
        let mut packets = vec![needed, waiting, kept, put_off.clone()];
        for key in [crate::car::BACKLOG_ITEM, crate::car::PARTIAL_ITEM] {
            let built = item(high, None);
            let edge = json!({key: built.id.to_string(), "summary": "not read"});
            packets.push(job(crate::regions::CAR_KIND, Priority::Standard, edge));
            packets.push(built);
        }
        let (own, answered) = (item(Priority::Standard, None), item(high, None));
        let edge = json!({
            (crate::car::BACKLOG_ITEM): own.id.to_string(),
            (crate::car::ALSO_ANSWERS): [answered.id.to_string()],
        });
        packets.push(job(crate::regions::CAR_KIND, Priority::Standard, edge));
        packets.extend([own, answered]);
        let repo = crate::InMemoryJobs::new();
        for packet in &packets {
            repo.create_job(packet).await.unwrap();
        }
        // A deferral is written only by its recorded door.
        let at = "2026-12-29T13:00:00Z";
        let deferral =
            crate::block::defer_patch("2027-01-05", "w", "emp-david", None, "emp-david", at);
        let deferral =
            crate::block::guarded_deferral(&put_off.metadata, deferral, uuid::Uuid::new_v4());
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::Human("emp-david".into()),
        );
        let deferred = repo
            .conditional_job_metadata_at(&put_off.id, &deferral, None, &stamp)
            .await
            .unwrap();
        packets[3] = deferred.job;
        let read = LentRanks::read(&repo, &crate::port::JobScope::All)
            .await
            .unwrap();
        assert_eq!(read, LentRanks::over(&packets));
        assert_eq!(read.0.len(), 4, "{read:?}");
    }
}
