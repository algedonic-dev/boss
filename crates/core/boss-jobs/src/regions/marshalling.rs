//! MARSHALLING: packets standing at a station other than the dock,
//! counted once each and never a packet another region holds.

use super::*;

pub(super) fn unread_station_flow(station: &StationReading) -> Option<String> {
    (!station.members.is_empty() && station.served.is_none()).then(|| {
        let unread = format!(
            "station {}: {} standing — {}",
            station.name,
            station.members.len(),
            station
                .flow_unread
                .as_deref()
                .unwrap_or("flow reading unavailable"),
        );
        // A cold flow reading cannot establish whether a station drained,
        // but it must not hide an independently failed onset read.
        let failures = station
            .standing
            .iter()
            .filter_map(|step| {
                step.since.as_ref().err().map(|why| {
                    format!(
                        "{}: the queue-age read failed ({why}), so its ready instant is unread",
                        named(step)
                    )
                })
            })
            .collect::<Vec<_>>();
        if failures.is_empty() {
            unread
        } else {
            format!("{unread}; {}", capped(&failures))
        }
    })
}

/// The members something is still owed for. One whose every matching step
/// is finished stands there as a record (backlog 065e41fe); one with no step
/// read stays in, and is judged.
pub(super) fn waiting_members(station: &StationReading) -> impl Iterator<Item = &String> {
    station.members.iter().filter(|member| {
        let mut steps = station
            .standing
            .iter()
            .filter(|s| &s.packet == *member)
            .peekable();
        steps.peek().is_none() || steps.any(|s| !s.finished)
    })
}

/// A station holding work that nothing left in the window: the case the
/// owner-and-bound judgement below decides.
pub(super) fn not_draining(station: &StationReading) -> bool {
    station.served == Some(0) && waiting_members(station).next().is_some()
}

/// ONE QUALIFIED WAIT: a step standing at a station, waiting on its
/// named owner, inside the bound its packet's pinned protocol declares —
/// or a packet whose recorded block names a packet still open (backlog
/// 59dfc67e).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwnedWait {
    /// `design-doc “title” step answer`, the packet by protocol + title.
    pub what: String,
    /// The assignee, else `role <code>`; for a block, the open packet it
    /// is blocked by, with the block's why.
    pub owner: String,
    /// When the declared bound runs out: the next check this wait owes.
    /// `None` for a block: no bound of this station's ends it — the
    /// blocker's close (or step) does, and `jobs.clear_waiting` clears
    /// it then — and the blocker is judged at its own station.
    pub due: Option<Instant>,
}

/// How a step names its packet in a sentence: protocol, title, step.
fn named(step: &StandingStep) -> String {
    format!(
        "{} “{}” step {}",
        step.kind,
        step.title,
        step.step.as_deref().unwrap_or("(no slug)")
    )
}

/// The bound the packet's PINNED protocol declares for the step, in
/// hours — `wall_clock_hours`, else `duration_hours`, the order the
/// executors pace by (`registry::StepSpec`). Never the StepType kind's
/// typical duration, which paces the simulator and records nothing about
/// this protocol, and never today's active row: a missing bound is
/// refused, not invented (design 5da17ace: no unbounded exemption).
fn declared_bound(step: &StandingStep, protocols: Option<&PinnedProtocols>) -> Result<f64, String> {
    let binding = format!("{}@{}", step.kind, step.version);
    let spec = match protocols
        .ok_or("the pinned protocols could not be read")?
        .get(&(step.kind.clone(), step.version))
    {
        Some(Ok(spec)) if spec.kind == step.kind && spec.version == step.version => spec,
        Some(Ok(_)) => {
            return Err(format!(
                "{binding}: the registry returned a different binding"
            ));
        }
        Some(Err(reason)) => return Err(reason.clone()),
        None => return Err(format!("{binding}: pinned protocol version is unread")),
    };
    // A rejected row was never published either (backlog 50ded63d).
    if !spec.status.was_published() {
        return Err(format!("{binding} was never published"));
    }
    let slug = step
        .step
        .as_deref()
        .ok_or_else(|| format!("{binding}: the step names no protocol slug"))?;
    spec.steps
        .iter()
        .find(|s| s.title == slug)
        .and_then(|s| s.wall_clock_hours.or(s.duration_hours))
        .filter(|hours| hours.is_finite() && *hours > 0.0)
        .ok_or_else(|| format!("{binding} declares no bound for step {slug}"))
}

/// IS THIS ONE STEP A QUALIFIED WAIT (backlog 6254e602)? Owned — an
/// assignee, else its audience role — dated from its recorded ready
/// flip, and inside its declared bound. Every other answer is the reason
/// it is not, in a sentence that names the packet.
fn owned_wait(
    step: &StandingStep,
    protocols: Option<&PinnedProtocols>,
    now: Instant,
) -> Result<OwnedWait, String> {
    let what = named(step);
    let nonblank = |v: &Option<String>| v.clone().filter(|v| !v.trim().is_empty());
    let owner = nonblank(&step.assignee)
        .or_else(|| nonblank(&step.role).map(|role| format!("role {role}")))
        .ok_or_else(|| format!("{what}: no owner — no assignee and no audience role"))?;
    let hours = declared_bound(step, protocols).map_err(|why| format!("{what}: {why}"))?;
    let since = match &step.since {
        Ok(Some(since)) => *since,
        Ok(None) => {
            return Err(format!(
                "{what}, owner {owner}: its ready instant is not on the record, so its bound cannot be dated"
            ));
        }
        // The read failed, not the record (backlog 35d29890): the
        // sentence names the read and its error.
        Err(why) => {
            return Err(format!(
                "{what}, owner {owner}: the queue-age read failed ({why}), so its ready instant is unread and its bound cannot be dated"
            ));
        }
    };
    #[allow(clippy::cast_possible_truncation)]
    let bound = chrono::Duration::try_seconds((hours * 3600.0).ceil() as i64)
        .ok_or_else(|| format!("{what}: its {hours}h bound is out of range"))?;
    let due = since + bound;
    if due <= now {
        return Err(format!(
            "{what}: waiting on {owner} {}, past its {hours}h bound",
            bands::duration_text((now - since).num_minutes().max(0))
        ));
    }
    Ok(OwnedWait {
        what,
        owner,
        due: Some(due),
    })
}

/// The longest piece of a block's why a station's sentence carries: a
/// why may run to [`crate::block::WHY_MAX_CHARS`], and a header naming
/// three packets must stay readable. The packet holds the whole of it.
const WHY_SHOWN: usize = 160;

/// THE BLOCK `job` CARRIES, AS THIS READ FINDS IT (backlog 59dfc67e):
/// `None` when it waits on nothing. `open` is the caller's own read of
/// every open packet, with steps — the read the stations were built from
/// — so the blocker is open exactly when that read holds it. A blocker it
/// does not hold (closed, never a packet, outside the caller's scope) is
/// not found open, and the block is no wait: nothing is concluded from an
/// absence but that the wait is unproven, which stays red.
pub(crate) fn packet_block(job: &Job, open: &[(Job, Vec<Step>)]) -> Option<PacketBlock> {
    let what = format!("{} “{}”", job.kind, job.title);
    let Some(edge) = crate::block::waits_on(&job.metadata) else {
        return deferral_block(job, what);
    };
    let on = crate::block::describe(&job.metadata).unwrap_or_else(|| edge.to_string());
    let why = job
        .metadata
        .get(crate::block::WAITING_ON_WHY)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|why| !why.is_empty())
        .map(str::to_string);
    // The edge is a full id, or the 8+ character prefix a hand-writer
    // used (crate::block::WAITING_ON); a shorter one names nothing.
    let found: Vec<&(Job, Vec<Step>)> = if edge.chars().count() < 8 {
        Vec::new()
    } else {
        open.iter()
            .filter(|(blocker, _)| blocker.id.to_string().starts_with(edge))
            .collect()
    };
    let blocker = match found.as_slice() {
        [(blocker, steps)] => {
            let name = format!("open packet {} “{}”", blocker.kind, blocker.title);
            match crate::block::waits_on_step(&job.metadata) {
                Some(slug)
                    if steps.iter().any(|s| {
                        s.spec_slug.as_deref() == Some(slug)
                            && matches!(s.status, StepStatus::Completed | StepStatus::Skipped)
                    }) =>
                {
                    Err(format!(
                        "blocked by {on}, whose step {slug} is done, so the block holds nothing and still stops dispatch"
                    ))
                }
                _ => Ok(name),
            }
        }
        [] => Err(format!(
            "blocked by {on}, which is not an open packet this read holds — closed or unknown — so the block holds nothing and still stops dispatch"
        )),
        _ => Err(format!(
            "blocked by {on}, which names {} open packets, so it names none",
            found.len()
        )),
    };
    Some(PacketBlock {
        what,
        on,
        why,
        blocker,
    })
}

/// A DEFERRED ITEM IS A WAIT TOO (backlog f1e06d91): the pulls pass over
/// it until its decider ends it, so nobody at the station owes it an act.
/// A record nobody can read holds the item back and names nothing, so it
/// is no wait.
fn deferral_block(job: &Job, what: String) -> Option<PacketBlock> {
    let on = crate::block::deferred(&job.kind, crate::block::hurries(job), &job.metadata)?;
    let (why, blocker) = match crate::block::deferral_wait(job)? {
        Ok((decided_by, why)) => (Some(why), Ok(format!("{decided_by}'s decision"))),
        Err(unread) => (None, Err(unread)),
    };
    Some(PacketBlock {
        what,
        on,
        why,
        blocker,
    })
}

/// IS THIS MEMBER A QUALIFIED WAIT? A member carrying a recorded block is
/// judged on the block alone (backlog 59dfc67e); otherwise every step
/// that put it at the station must be one, and a member none of whose
/// steps was read is not — nothing names who it waits on.
pub(super) fn member_wait(
    station: &StationReading,
    member: &str,
    protocols: Option<&PinnedProtocols>,
    now: Instant,
) -> Result<Vec<OwnedWait>, Vec<String>> {
    // A RECORDED BLOCK IS READ FIRST (backlog 59dfc67e): dispatch passes
    // over a blocked packet, so its steps' owners owe it nothing while the
    // block stands. A block on a packet still open is the wait, naming
    // it; a block that holds nothing still stops dispatch, so it is the
    // reason this member is not draining, whatever its steps say.
    if let Some(block) = station.blocked.get(member) {
        return match &block.blocker {
            Ok(blocker) => Ok(vec![OwnedWait {
                what: block.what.clone(),
                owner: match &block.why {
                    Some(why) => format!("{blocker} ({}): {}", block.on, shown(why)),
                    None => format!("{blocker} ({})", block.on),
                },
                due: None,
            }]),
            Err(why) => Err(vec![format!("{}: {why}", block.what)]),
        };
    }
    let steps: Vec<&StandingStep> = station
        .standing
        .iter()
        .filter(|s| s.packet == member && !s.finished)
        .collect();
    if steps.is_empty() {
        return Err(vec![format!(
            "{member}: no standing step read, so nothing names who it waits on"
        )]);
    }
    let (ok, err): (Vec<_>, Vec<_>) = steps
        .into_iter()
        .map(|s| owned_wait(s, protocols, now))
        .partition(Result::is_ok);
    if err.is_empty() {
        Ok(ok.into_iter().filter_map(Result::ok).collect())
    } else {
        Err(err.into_iter().filter_map(Result::err).collect())
    }
}

/// A STATION THAT SERVED NOTHING, JUDGED: `Ok` with its waits when every
/// member is a qualified wait, else `Err` with the reason for each one
/// that is not — the worst genuine finding kept (design 5da17ace).
pub(super) fn station_wait(
    station: &StationReading,
    protocols: Option<&PinnedProtocols>,
    now: Instant,
) -> Result<Vec<OwnedWait>, Vec<String>> {
    let (ok, err): (Vec<_>, Vec<_>) = waiting_members(station)
        .map(|m| member_wait(station, m, protocols, now))
        .partition(Result::is_ok);
    if err.is_empty() {
        Ok(ok.into_iter().filter_map(Result::ok).flatten().collect())
    } else {
        Err(err.into_iter().filter_map(Result::err).flatten().collect())
    }
}

/// How many packets a sentence names before it says how many more: a
/// station can hold hundreds, and a header naming each is unreadable.
const NAMED: usize = 3;

/// `items`, the first [`NAMED`] of them, then how many more.
pub(super) fn capped(items: &[String]) -> String {
    let mut out = items.iter().take(NAMED).cloned().collect::<Vec<_>>();
    if items.len() > NAMED {
        out.push(format!("and {} more", items.len() - NAMED));
    }
    out.join("; ")
}

/// A block's why as a station's sentence carries it: the first
/// [`WHY_SHOWN`] characters, and an ellipsis when there is more.
fn shown(why: &str) -> String {
    if why.chars().count() > WHY_SHOWN {
        format!("{}…", why.chars().take(WHY_SHOWN).collect::<String>())
    } else {
        why.to_string()
    }
}

/// The waits, as a sentence: who each is on and when its bound runs out,
/// the soonest first — that is the next check the station owes — then
/// the blocks, which no bound of this station's ends (backlog 59dfc67e).
pub(super) fn waits_text(waits: &[OwnedWait]) -> String {
    let mut waits = waits.to_vec();
    waits.sort_by_key(|w| (w.due.is_none(), w.due));
    capped(
        &waits
            .iter()
            .map(|w| match w.due {
                Some(due) => format!(
                    "{}, owner {}, inside its bound until {}",
                    w.what,
                    w.owner,
                    due.format("%Y-%m-%d %H:%M UTC")
                ),
                None => format!("{}, blocked by {}", w.what, w.owner),
            })
            .collect::<Vec<_>>(),
    )
}

/// A SUM ACROSS STATIONS IS UNKNOWN WHEN ONE OF ITS STATIONS IS (backlog
/// 55477878, landed review 3e0b04d7 of 6bc062b1 fix 7). Since fix 7 a
/// station the reader folded can read `None` beside known stations — its
/// window holds an unknown span — and a sum without it is an
/// exact-looking rate missing a station. `Err` names every such station;
/// one the reader did not fold (no publication history, a refused or
/// unasked flow) contributes nothing, as before.
fn served_sum(
    stations: &[StationReading],
    count: impl Fn(&StationReading) -> Option<i64>,
) -> Result<Option<i64>, Vec<String>> {
    let omitted = stations
        .iter()
        .filter(|s| s.flow_folded && count(s).is_none())
        .map(|s| s.name.clone())
        .collect::<Vec<_>>();
    if !omitted.is_empty() {
        return Err(omitted);
    }
    Ok(stations.iter().filter_map(count).reduce(|a, b| a + b))
}

/// MARSHALLING: packets standing at a station other than the dock,
/// counted once each. The marshalling yard's grammar decides the
/// state: a station holding work that nothing left in the window (not
/// draining) is troubled — unless every step
/// standing there waits on its named owner inside its declared bound, or
/// its packet on the open packet it is blocked by, which is attention
/// ([`station_wait`], backlogs 6254e602 and 59dfc67e); any station
/// holding work that drains is clear. The trend is packets served per day, summed over the
/// stations whose flow the reader folded, and unknown — naming the
/// stations — when one of those is unknown ([`served_sum`]).
pub(super) fn marshalling(inputs: &RegionInputs<'_>, w: &Windows) -> Region {
    const UNIT: &str = "packets at stations";
    // THE PARTITION (design 62de32ae decision 4): each station holding
    // only what is marshalling's — never a packet still in receiving or
    // held by a region of its own.
    let stations = match marshalling_view(inputs) {
        Ok(view) => view,
        Err(why) => {
            return region(
                "marshalling",
                None,
                None,
                UNIT,
                unread_settled(why, inputs.now),
                Trend {
                    metric: "served".to_string(),
                    unit: "per day".to_string(),
                    current: None,
                    previous: None,
                    samples: 0,
                    previous_samples: 0,
                },
                vec![measure("oldest at a station", None, "hours")],
            );
        }
    };
    let distinct: std::collections::BTreeSet<&str> = stations
        .iter()
        .flat_map(|s| s.members.iter().map(String::as_str))
        .collect();
    let served = served_sum(&stations, |s| s.served);
    let previous = served_sum(&stations, |s| s.previous_served);
    let omitted = [("this window", &served), ("the previous window", &previous)]
        .into_iter()
        .filter_map(|(window, sum)| {
            sum.as_ref().err().map(|names| {
                format!(
                    "served per day in {window} is unknown: not counted at {}",
                    capped(names)
                )
            })
        })
        .collect::<Vec<_>>();
    let (served, previous) = (served.ok().flatten(), previous.ok().flatten());
    let to_rate = |n: Option<i64>| {
        n.and_then(|n| usize::try_from(n).ok())
            .map(|n| w.per_day(n))
    };
    let trend = Trend {
        metric: "served".to_string(),
        unit: "per day".to_string(),
        current: to_rate(served),
        previous: to_rate(previous),
        samples: served.and_then(|n| usize::try_from(n).ok()).unwrap_or(0),
        previous_samples: previous.and_then(|n| usize::try_from(n).ok()).unwrap_or(0),
    };
    // A STATION THAT SERVED NOTHING IS JUDGED ON WHAT STANDS THERE
    // (backlog 6254e602): every step waiting on its named owner inside
    // its declared bound is a qualified wait, attention; anything else is
    // not draining, troubled, and says which packet and why.
    let (mut stuck, mut owned): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for s in stations.iter().filter(|s| not_draining(s)) {
        match station_wait(s, inputs.internal_protocols, inputs.now) {
            Ok(waits) => owned.push(format!("{}: {}", s.name, waits_text(&waits))),
            Err(why) => stuck.push(format!("{} ({})", s.name, capped(&why))),
        }
    }
    let holding = stations.iter().filter(|s| !s.members.is_empty()).count();
    let n = distinct.len();
    let mut findings = Vec::new();
    let unread = stations
        .iter()
        .filter_map(unread_station_flow)
        .collect::<Vec<_>>();
    if !stuck.is_empty() {
        findings.push(Finding::new(
            bands::MARSHALLING_NOT_DRAINING,
            None,
            String::new(),
            format!(
                "not draining — nothing left in {}h: {}",
                w.hours,
                stuck.join(", ")
            ),
        ));
    }
    if !owned.is_empty() {
        findings.push(Finding::new(
            bands::MARSHALLING_OWNED_WAIT,
            None,
            String::new(),
            format!(
                "nothing left in {}h, every packet there waiting on its named owner inside its declared bound or on the open packet it is blocked by — {}",
                w.hours,
                owned.join(" · ")
            ),
        ));
    }
    if !unread.is_empty() {
        findings.push(Finding::new(
            bands::UNREAD,
            None,
            String::new(),
            unread.join("; "),
        ));
    }
    // Packets standing at stations that drain is the yard working —
    // clear (decision 1).
    let clear_why = if holding > 0 {
        format!(
            "{} standing at {}",
            plural(n, "packet", "packets"),
            plural(holding, "station", "stations")
        )
    } else {
        "nothing waiting at any station".to_string()
    };
    let mut settled = settle(findings, clear_why, inputs.now);
    if !unread.is_empty()
        && settled
            .band
            .as_ref()
            .is_some_and(|band| band.id != bands::UNREAD.id)
    {
        settled.why = format!("{}; {}", settled.why, unread.join("; "));
    }
    if !omitted.is_empty() {
        settled.why = format!("{}; {}", settled.why, omitted.join("; "));
    }
    // THE KPI (decision 9): the oldest packet standing at a station, in
    // hours from its opening — of the members the partition left here.
    let oldest = stations
        .iter()
        .flat_map(|s| s.members.iter().filter_map(|m| s.opened.get(m)))
        .min()
        .map(|t| (inputs.now - t).num_hours().max(0));
    #[allow(clippy::cast_precision_loss)]
    let mut kpi = vec![match oldest {
        Some(h) => measure("oldest at a station", Some(h as f64), "hours"),
        None if n == 0 => measure_said(
            "oldest at a station",
            None,
            "hours",
            "nothing standing".to_string(),
        ),
        None => measure("oldest at a station", None, "hours"),
    }];
    // BLINDNESS COUNTED (decision 11): the stations whose flow nobody
    // can count are drawn `?`, and the header says how many — a zero
    // is stated too, because it is a reading.
    let blind = stations.iter().filter(|s| unjudged(s)).count();
    kpi.push(measure_said(
        "stations unjudged",
        count_value(blind),
        "stations",
        if blind == 0 {
            "every station judged".to_string()
        } else {
            format!("{} unjudged", plural(blind, "station", "stations"))
        },
    ));
    // EACH STATION AT MARSHALLING'S OWN MEMBERS (the rest of decision
    // 5): the partition, per place, so the interior can draw the head's
    // count instead of each station's full depth.
    let places = stations
        .iter()
        .map(|s| Place {
            name: s.name.clone(),
            count: s.members.len(),
        })
        .collect();
    Region {
        places,
        ..region("marshalling", Some(n), None, UNIT, settled, trend, kpi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regions::fixtures::*;

    #[test]
    fn unread_required_station_flow_requires_action_with_its_exact_reason() {
        let status = empty_status();
        for reason in [
            None,
            Some("native membership starting state exceeds row bound"),
        ] {
            let mut station = holding("q.platform-admin.task", &["packet"]);
            station.served = None;
            station.flow_unread = reason.map(str::to_string);
            let stations = [station];
            let out = regions(&inputs(
                &status,
                &[],
                &[],
                &[],
                &[],
                Some(&[]),
                Some(&stations),
            ));
            let reading = by_name(&out, "marshalling");
            assert_eq!(
                reading.state,
                RegionState::Troubled,
                "required flow cannot be read as healthy: {reason:?}"
            );
            assert_eq!(
                reading.count,
                Some(1),
                "the observed membership remains known"
            );
            assert!(reading.why.contains("q.platform-admin.task"));
            assert!(reading.why.contains(reason.unwrap_or("unavailable")));
            let input = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&stations));
            let summary = stuck(&input)
                .into_iter()
                .find(|third| third.third == "queue-management")
                .unwrap();
            assert_eq!(summary.unknown, vec![reading.why.clone()]);
        }
    }

    /// Marshalling: packets counted once across stations; a station
    /// nothing leaves is trouble; served per day sums the countable
    /// stations.
    #[test]
    fn marshalling_counts_packets_once_and_a_station_not_draining_is_trouble() {
        let stations = vec![
            StationReading {
                name: "q.platform-admin.task".into(),
                members: vec!["p1".into(), "p2".into()],
                served: Some(4),
                flow_unread: None,
                flow_stale_since: None,
                previous_served: Some(2),
                flow_folded: false,
                opened: [("p1".to_string(), t("2026-09-18T12:00:00Z"))].into(),
                standing: Vec::new(),
                blocked: Default::default(),
            },
            StationReading {
                name: "design-review".into(),
                members: vec!["p2".into()],
                served: Some(1),
                flow_unread: None,
                flow_stale_since: None,
                previous_served: Some(0),
                flow_folded: false,
                opened: [("p2".to_string(), t("2026-09-19T06:00:00Z"))].into(),
                standing: Vec::new(),
                blocked: Default::default(),
            },
            StationReading {
                name: "my-watchlist".into(),
                members: vec![],
                served: None,
                flow_unread: None,
                flow_stale_since: None,
                previous_served: None,
                flow_folded: false,
                opened: Default::default(),
                standing: Vec::new(),
                blocked: Default::default(),
            },
        ];
        let status = empty_status();
        let out = regions(&inputs(
            &status,
            &[],
            &[],
            &[],
            &[],
            Some(&[]),
            Some(&stations),
        ));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.count, Some(2), "p2 stands at two stations, counted once");
        // Standing at stations that drain is the yard working.
        assert_eq!(m.state, RegionState::Clear, "{}", m.why);
        assert_eq!(m.kpi[0].text, "oldest at a station 24 hours");
        assert_eq!(m.trend.current, Some(5.0));
        assert_eq!(m.trend.previous, Some(2.0));

        let mut stuck = stations.clone();
        stuck[1].served = Some(0);
        let out = regions(&inputs(
            &status,
            &[],
            &[],
            &[],
            &[],
            Some(&[]),
            Some(&stuck),
        ));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled);
        assert!(m.why.contains("design-review"), "{}", m.why);
    }

    /// A SUM ACROSS STATIONS IS UNKNOWN WHEN ONE OF ITS STATIONS IS
    /// (backlog 55477878, landed review 3e0b04d7 of 6bc062b1 fix 7). A
    /// station the reader folded whose window holds an unknown span reads
    /// `served` None beside known stations. Summed without it, the region
    /// showed an exact-looking rate missing that station, and nothing
    /// named the omission: the station held no marshalling members, so
    /// `unread_station_flow` passed it by. The rate is unknown and the
    /// station named; a span in the previous window alone does the same
    /// to the previous rate. A station the history holds no publication
    /// for is still left out, as the my-watchlist fixture above pins.
    #[test]
    fn the_served_trend_is_unknown_when_a_folded_station_is() {
        let known = StationReading {
            name: "q.platform-admin.task".into(),
            members: vec!["p1".into()],
            served: Some(4),
            previous_served: Some(2),
            flow_folded: true,
            ..Default::default()
        };
        let spanned = StationReading {
            name: "design-decided".into(),
            served: None,
            previous_served: None,
            flow_unread: Some(boss_clock_client::mapping_history::ACTIVATION_UNCERTAINTY.into()),
            flow_folded: true,
            ..Default::default()
        };
        let unfolded = StationReading {
            name: "my-watchlist".into(),
            ..Default::default()
        };
        let status = empty_status();
        let read = |stations: &[StationReading]| {
            let out = regions(&inputs(
                &status,
                &[],
                &[],
                &[],
                &[],
                Some(&[]),
                Some(stations),
            ));
            by_name(&out, "marshalling").clone()
        };

        let m = read(&[known.clone(), spanned.clone(), unfolded.clone()]);
        assert_eq!(
            (m.trend.current, m.trend.previous),
            (None, None),
            "a sum missing a station is unknown, never a smaller exact rate: {:?}",
            m.trend
        );
        assert_eq!((m.trend.samples, m.trend.previous_samples), (0, 0));
        assert!(m.why.contains("design-decided"), "{}", m.why);
        assert!(!m.why.contains("my-watchlist"), "{}", m.why);

        // A span in the previous window alone: this rate stays exact.
        let previous_only = StationReading {
            served: Some(1),
            previous_served: None,
            flow_unread: None,
            ..spanned
        };
        let m = read(&[known.clone(), previous_only, unfolded.clone()]);
        assert_eq!(m.trend.current, Some(5.0), "{:?}", m.trend);
        assert_eq!(m.trend.previous, None, "{:?}", m.trend);
        assert!(m.why.contains("design-decided"), "{}", m.why);

        // Every folded station counted: the sum is exact.
        let m = read(&[known, unfolded]);
        assert_eq!((m.trend.current, m.trend.previous), (Some(4.0), Some(2.0)));
        assert!(!m.why.contains("trend"), "{}", m.why);
    }

    // --- a station that served nothing: who owns what stands there ------
    //
    // Backlog 6254e602 (split from df8fe965, design 5da17ace): live on
    // 2026-10-17 the region read TROUBLED (not-draining) on
    // q.platform-admin.answer-question, which held five steps owned by
    // emp-david — waiting on David read red, though red means an
    // immediate action. The not-draining judgement now reads each
    // standing step's owner and the bound its pinned protocol declares.

    /// The protocol the answer-question packets are pinned to, its
    /// `answer` step declaring `hours` (or nothing).
    fn pinned(hours: Option<f64>) -> PinnedProtocols {
        [WorkflowSpec::platform_seed(
            "design-doc",
            "Design",
            "platform",
            vec!["custom".into()],
            vec![crate::registry::StepSpec {
                title: "answer".into(),
                duration_hours: hours,
                ..Default::default()
            }],
        )]
        .into_iter()
        .map(|spec| ((spec.kind.clone(), spec.version), Ok(spec)))
        .collect()
    }

    fn waiting(
        packet: &str,
        assignee: Option<&str>,
        role: Option<&str>,
        since: &str,
    ) -> StandingStep {
        StandingStep {
            packet: packet.into(),
            kind: "design-doc".into(),
            version: 1,
            title: format!("question {packet}"),
            step: Some("answer".into()),
            finished: false,
            assignee: assignee.map(str::to_string),
            role: role.map(str::to_string),
            since: Ok(Some(t(since))),
        }
    }

    /// A station holding `steps`, nothing served in the window.
    fn quiet(name: &str, steps: Vec<StandingStep>) -> StationReading {
        let mut members: Vec<String> = steps.iter().map(|s| s.packet.clone()).collect();
        members.dedup();
        StationReading {
            name: name.into(),
            members,
            served: Some(0),
            previous_served: Some(0),
            standing: steps,
            ..Default::default()
        }
    }

    fn judged(stations: &[StationReading], protocols: &PinnedProtocols) -> Regions {
        let status = empty_status();
        let mut input = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(stations));
        input.internal_protocols = Some(protocols);
        regions(&input)
    }

    fn third_of(out: &Regions) -> ThirdStuck {
        out.stuck
            .iter()
            .find(|third| third.third == "queue-management")
            .cloned()
            .unwrap()
    }

    /// OWNED, INSIDE ITS BOUND: steps waiting on their named owner, an
    /// hour into the 24h their protocol declares, are an understood wait
    /// — attention naming the owner and when the bound runs out, never
    /// red; the station glyph is not a failed machine, and the stuck
    /// summary counts them waiting, not stuck.
    #[test]
    fn a_station_whose_steps_wait_on_their_named_owner_inside_the_bound_is_attention() {
        let station = quiet(
            "q.platform-admin.answer-question",
            vec![
                waiting(
                    "q1",
                    Some("emp-david"),
                    Some("platform-admin"),
                    "2026-09-19T11:00:00Z",
                ),
                waiting(
                    "q2",
                    Some("emp-david"),
                    Some("platform-admin"),
                    "2026-09-19T10:00:00Z",
                ),
            ],
        );
        let out = judged(&[station], &pinned(Some(24.0)));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Attention, "{}", m.why);
        assert_eq!(
            m.band.as_ref().unwrap().id,
            bands::MARSHALLING_OWNED_WAIT.id
        );
        assert!(
            m.why.contains("q.platform-admin.answer-question")
                && m.why.contains("emp-david")
                && m.why.contains("2026-09-20 10:00"),
            "names the station, the owner and when the bound runs out: {}",
            m.why
        );
        assert_ne!(
            machine_state(
                &out,
                "marshalling",
                "station:q.platform-admin.answer-question"
            ),
            MachineState::Failed
        );
        let q = third_of(&out);
        assert_eq!((q.stuck, q.waiting), (0, 2), "{q:?}");
    }

    /// A FINISHED STEP IS A RECORD, NOT WAITING WORK (backlog 065e41fe).
    /// `design-decided` matches a completed review, so its members owe the
    /// station nothing and nothing departs from it: live on 2026-12-25 it
    /// read failed on one decided design. It is quiet, and a step still open
    /// beside the record is judged as before, the record in neither count.
    #[test]
    fn a_finished_step_kept_at_a_station_is_no_failure_and_hides_none() {
        let done = StandingStep {
            finished: true,
            ..waiting("d1", None, None, "2026-09-01T11:00:00Z")
        };
        let glyph = "station:design-decided";
        let out = judged(
            &[quiet("design-decided", vec![done.clone()])],
            &pinned(None),
        );
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Clear, "{}", m.why);
        assert_eq!(
            machine_state(&out, "marshalling", glyph),
            MachineState::Idle
        );
        let q = third_of(&out);
        assert_eq!((q.stuck, q.waiting), (0, 0), "{q:?}");

        let open = waiting("q1", None, None, "2026-09-19T11:00:00Z");
        let out = judged(
            &[quiet("design-decided", vec![done, open])],
            &pinned(Some(24.0)),
        );
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert!(
            m.why.contains("question q1") && !m.why.contains("question d1"),
            "{}",
            m.why
        );
        assert_eq!(
            machine_state(&out, "marshalling", glyph),
            MachineState::Failed
        );
        let q = third_of(&out);
        assert_eq!((q.stuck, q.waiting), (1, 0), "{q:?}");
    }

    /// The owner may be the role the step's audience names, when nobody
    /// has been assigned it: still a named owner.
    #[test]
    fn a_step_owned_by_its_audience_role_inside_its_bound_is_attention_naming_the_role() {
        let station = quiet(
            "q.platform-admin.answer-question",
            vec![waiting(
                "q1",
                None,
                Some("platform-admin"),
                "2026-09-19T11:00:00Z",
            )],
        );
        let out = judged(&[station], &pinned(Some(24.0)));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Attention, "{}", m.why);
        assert!(m.why.contains("platform-admin"), "{}", m.why);
    }

    /// UNOWNED: no assignee and no audience role — nobody is waited on,
    /// so the station is not draining and stays red.
    #[test]
    fn a_station_whose_step_names_no_owner_stays_troubled() {
        let station = quiet(
            "q.platform-admin.answer-question",
            vec![waiting("q1", None, None, "2026-09-19T11:00:00Z")],
        );
        let out = judged(&[station], &pinned(Some(24.0)));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert_eq!(
            m.band.as_ref().unwrap().id,
            bands::MARSHALLING_NOT_DRAINING.id
        );
        assert!(m.why.contains("no owner"), "{}", m.why);
        assert_eq!(
            machine_state(
                &out,
                "marshalling",
                "station:q.platform-admin.answer-question"
            ),
            MachineState::Failed
        );
        assert_eq!(third_of(&out).stuck, 1);
    }

    /// OVERDUE: the same owner, past the bound — red, and it says by how
    /// much and whose it is.
    #[test]
    fn a_step_waiting_on_its_owner_past_the_bound_stays_troubled() {
        let station = quiet(
            "q.platform-admin.answer-question",
            vec![waiting(
                "q1",
                Some("emp-david"),
                Some("platform-admin"),
                "2026-09-17T12:00:00Z",
            )],
        );
        let out = judged(&[station], &pinned(Some(24.0)));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert_eq!(
            m.band.as_ref().unwrap().id,
            bands::MARSHALLING_NOT_DRAINING.id
        );
        assert!(
            m.why.contains("emp-david") && m.why.contains("past its 24h bound"),
            "{}",
            m.why
        );
        assert_eq!(third_of(&out).stuck, 1);
    }

    /// No bound declared, no recorded onset, no pinned protocol read:
    /// a wait nobody can prove is inside its bound is not qualified —
    /// red, saying which fact is missing (design 5da17ace: never an
    /// unbounded exemption).
    #[test]
    fn a_wait_whose_bound_or_onset_is_not_on_the_record_stays_troubled() {
        let owned = || waiting("q1", Some("emp-david"), None, "2026-09-19T11:00:00Z");
        let no_bound = judged(&[quiet("s", vec![owned()])], &pinned(None));
        let m = by_name(&no_bound, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert!(m.why.contains("declares no bound"), "{}", m.why);

        let mut unrecorded = owned();
        unrecorded.since = Ok(None);
        let out = judged(&[quiet("s", vec![unrecorded])], &pinned(Some(24.0)));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert!(m.why.contains("ready instant"), "{}", m.why);

        // The onset read FAILED (backlog 35d29890): still troubled, and
        // the sentence names the read and its error, never the record.
        let mut unread = owned();
        unread.since = Err("pool timed out".into());
        let out = judged(&[quiet("s", vec![unread])], &pinned(Some(24.0)));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert!(
            m.why.contains("the queue-age read failed (pool timed out)"),
            "{}",
            m.why
        );
        assert!(!m.why.contains("not on the record"), "{}", m.why);

        let mut other = owned();
        other.version = 7;
        let out = judged(&[quiet("s", vec![other])], &pinned(Some(24.0)));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert!(m.why.contains("design-doc@7"), "{}", m.why);

        // A member with no standing step read at all.
        let mut bare = quiet("s", vec![]);
        bare.members = vec!["q9".into()];
        let out = judged(&[bare], &pinned(Some(24.0)));
        assert_eq!(by_name(&out, "marshalling").state, RegionState::Troubled);
    }

    /// MIXED: the worst genuine finding is kept — one owned wait inside
    /// its bound beside one overdue step, at one station or across two,
    /// is red, and the qualified packet is still counted waiting.
    #[test]
    fn a_qualified_wait_beside_an_overdue_one_is_troubled() {
        let inside = waiting("q1", Some("emp-david"), None, "2026-09-19T11:00:00Z");
        let overdue = waiting("q2", Some("emp-david"), None, "2026-09-17T11:00:00Z");
        let one = judged(
            &[quiet(
                "q.platform-admin.answer-question",
                vec![inside.clone(), overdue.clone()],
            )],
            &pinned(Some(24.0)),
        );
        let two = judged(
            &[quiet("a", vec![inside]), quiet("b", vec![overdue])],
            &pinned(Some(24.0)),
        );
        for out in [one, two] {
            let m = by_name(&out, "marshalling");
            assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
            assert_eq!(
                m.band.as_ref().unwrap().id,
                bands::MARSHALLING_NOT_DRAINING.id
            );
            let q = third_of(&out);
            assert_eq!((q.stuck, q.waiting), (1, 1), "{q:?}");
        }
    }

    /// A packet carrying a recorded block on `on`, standing at a
    /// station on a ready step with no declared bound — red by the
    /// owner-and-bound arm alone.
    fn blocked_member(title: &str, on: &Job, step: Option<&str>) -> (Job, StandingStep) {
        let waiter = job(
            "backlog-item",
            title,
            JobStatus::Open,
            crate::block::block_patch(
                &on.id.to_string(),
                step,
                "seats become registry rows first",
                "agent-claude",
                NOW,
            ),
        );
        let standing = waiting(
            &waiter.id.to_string(),
            None,
            Some("platform-admin"),
            "2026-09-13T23:33:00Z",
        );
        (waiter, standing)
    }

    /// A station holding `members`, each judged against the `open` read.
    fn quiet_blocked(
        name: &str,
        members: &[(Job, StandingStep)],
        open: &[(Job, Vec<Step>)],
    ) -> StationReading {
        let mut station = quiet(name, members.iter().map(|(_, s)| s.clone()).collect());
        station.blocked = members
            .iter()
            .filter_map(|(j, _)| Some((j.id.to_string(), packet_block(j, open)?)))
            .collect();
        station
    }

    /// BLOCKED BY AN OPEN PACKET IS A WAIT (backlog 59dfc67e). Measured
    /// 2026-12-17: station:drafting read failed for days over its one
    /// packet, 62f5c5ae, which carried a recorded block on 37e71bb1 —
    /// and dispatch passes over a blocked packet, so nothing could have
    /// served it and nobody owed it an act. Its step declares no bound, so
    /// the owner-and-bound arm alone says red; a block on a packet still
    /// open makes it a wait, the sentence names the blocker and the why,
    /// and the station machine is idle, never failed.
    #[test]
    fn a_station_whose_only_packet_is_blocked_by_an_open_packet_reads_waiting_naming_it() {
        let blocker = job(
            "design-doc",
            "Seats become registry rows",
            JobStatus::Open,
            json!({}),
        );
        let member = blocked_member("Rename the claude seat", &blocker, None);
        let open = vec![
            (blocker.clone(), Vec::new()),
            (member.0.clone(), Vec::new()),
        ];
        let station = quiet_blocked("drafting", &[member], &open);
        let out = judged(&[station], &pinned(None));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Attention, "{}", m.why);
        assert_eq!(
            m.band.as_ref().unwrap().id,
            bands::MARSHALLING_OWNED_WAIT.id
        );
        let id8: String = blocker.id.to_string().chars().take(8).collect();
        for named in [
            "drafting",
            "Rename the claude seat",
            "Seats become registry rows",
            id8.as_str(),
            "seats become registry rows first",
        ] {
            assert!(m.why.contains(named), "names {named:?}: {}", m.why);
        }
        let machine = machines_in(&out, "marshalling")
            .iter()
            .find(|machine| machine.id == "station:drafting")
            .unwrap();
        assert_eq!(machine.state, MachineState::Idle, "{}", machine.why);
        assert!(
            machine.why.contains("Seats become registry rows"),
            "the machine names what it waits on: {}",
            machine.why
        );
        let q = third_of(&out);
        assert_eq!((q.stuck, q.waiting), (0, 1), "{q:?}");
    }

    /// A BLOCK THAT HOLDS NOTHING IS NO WAIT: on a packet the open read
    /// does not hold (closed, or never one), or on a step of an open one
    /// that is already done. It still stops dispatch, so the station is
    /// red, saying so — and a step-level block whose step is not done
    /// holds.
    #[test]
    fn a_block_on_a_closed_packet_or_a_done_step_stays_troubled() {
        let blocker = job("design-doc", "Seats", JobStatus::Open, json!({}));
        let gone = blocked_member("on a closed packet", &blocker, None);
        let out = judged(&[quiet_blocked("drafting", &[gone], &[])], &pinned(None));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert!(
            m.why.contains("not an open packet this read holds"),
            "{}",
            m.why
        );
        assert_eq!(
            machine_state(&out, "marshalling", "station:drafting"),
            MachineState::Failed
        );
        assert_eq!(third_of(&out).stuck, 1);

        let on_step = blocked_member("on a step", &blocker, Some("merged"));
        let done = vec![(
            blocker.clone(),
            vec![step(&blocker, "merged", StepStatus::Completed, Some(NOW))],
        )];
        let out = judged(
            &[quiet_blocked(
                "drafting",
                std::slice::from_ref(&on_step),
                &done,
            )],
            &pinned(None),
        );
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert!(m.why.contains("whose step merged is done"), "{}", m.why);

        let pending = vec![(
            blocker.clone(),
            vec![step(&blocker, "merged", StepStatus::Ready, None)],
        )];
        let out = judged(
            &[quiet_blocked("drafting", &[on_step], &pending)],
            &pinned(None),
        );
        assert_eq!(by_name(&out, "marshalling").state, RegionState::Attention);
    }

    /// THE OTHER HALF OF THE FINISH LINE: one eligible packet — no block,
    /// nothing proving its wait — beside a blocked one, and nothing
    /// served: the station still reads failed, naming the eligible one.
    #[test]
    fn an_eligible_packet_beside_a_blocked_one_still_reads_failed() {
        let blocker = job("design-doc", "Seats", JobStatus::Open, json!({}));
        let member = blocked_member("blocked", &blocker, None);
        let eligible = waiting("e1", None, Some("platform-admin"), "2026-09-13T23:33:00Z");
        let open = vec![(blocker.clone(), Vec::new())];
        let mut station = quiet_blocked("drafting", &[member], &open);
        station.members.push("e1".into());
        station.standing.push(eligible);
        let out = judged(&[station], &pinned(None));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.state, RegionState::Troubled, "{}", m.why);
        assert!(m.why.contains("question e1"), "{}", m.why);
        assert_eq!(
            machine_state(&out, "marshalling", "station:drafting"),
            MachineState::Failed
        );
        let q = third_of(&out);
        assert_eq!((q.stuck, q.waiting), (1, 1), "{q:?}");
    }

    /// A DEFERRED ITEM READS WAITING (backlog f1e06d91): the pulls pass
    /// over it, so its station is idle and says whose decision holds it.
    /// A record nobody can read is no wait, and urgent work is not held.
    #[test]
    fn a_station_whose_only_packet_is_deferred_reads_waiting_naming_the_decision() {
        let state = |record: Value, priority| {
            let mut item = job("backlog-item", "Read a week", JobStatus::Open, record);
            item.priority = priority;
            let member = waiting(
                &item.id.to_string(),
                None,
                Some("platform-admin"),
                "2026-09-13T23:33:00Z",
            );
            let open = vec![(item.clone(), Vec::new())];
            let station = quiet_blocked("task", &[(item, member)], &open);
            let out = judged(&[station], &pinned(None));
            let m = by_name(&out, "marshalling");
            (m.state, m.why.clone())
        };
        let deferral = || {
            let (why, at) = ("the sampler needs a week", NOW);
            crate::block::defer_patch("2027-01-05", why, "emp-owner", Some("said"), "a", at)
        };
        use boss_core::job::Priority;
        let (held, why) = state(deferral(), Priority::Standard);
        assert_eq!(held, RegionState::Attention, "{why}");
        for named in [
            "emp-owner's decision",
            "deferred until 2027-01-05",
            "needs a week",
        ] {
            assert!(why.contains(named), "names {named:?}: {why}");
        }
        let unread = json!({ "waiting_until": { "until": "soon" } });
        assert_eq!(state(unread, Priority::Standard).0, RegionState::Troubled);
        assert_eq!(state(deferral(), Priority::Urgent).0, RegionState::Troubled);
    }

    /// The block as the read finds it: none when the packet waits on
    /// nothing (or its block was cleared to `""`), the blocker resolved
    /// by its full id or the 8+ character prefix a hand-writer used, and
    /// a shorter prefix naming nothing.
    #[test]
    fn packet_block_resolves_the_edge_against_the_open_read() {
        let blocker = job("design-doc", "Seats", JobStatus::Open, json!({}));
        let open = vec![(blocker.clone(), Vec::new())];
        let plain = job("backlog-item", "free", JobStatus::Open, json!({}));
        assert_eq!(packet_block(&plain, &open), None);
        let cleared = job(
            "backlog-item",
            "cleared",
            JobStatus::Open,
            json!({ "waiting_on": "" }),
        );
        assert_eq!(packet_block(&cleared, &open), None);
        let id = blocker.id.to_string();
        let on = |edge: &str| {
            job(
                "backlog-item",
                "waits",
                JobStatus::Open,
                json!({ "waiting_on": edge }),
            )
        };
        let full = packet_block(&on(&id), &open).unwrap();
        assert_eq!(
            full.blocker,
            Ok("open packet design-doc “Seats”".to_string())
        );
        assert_eq!(full.why, None, "no why recorded, none supplied");
        assert_eq!(full.what, "backlog-item “waits”");
        assert_eq!(
            packet_block(&on(&id[..8]), &open).unwrap().blocker,
            full.blocker
        );
        assert!(packet_block(&on(&id[..7]), &open).unwrap().blocker.is_err());
    }

    /// An unread intake leaves marshalling unknown rather than counting
    /// packets that may still be receiving's — no evidence is not a pass.
    #[test]
    fn marshalling_without_the_inbound_read_is_unknown_not_a_double_count() {
        let stations = vec![holding("q.platform-admin.task", &["p1"])];
        let status = empty_status();
        let out = regions(&inputs(&status, &[], &[], &[], &[], None, Some(&stations)));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.count, None);
        assert_eq!(m.state, RegionState::Troubled);
        assert!(m.why.contains("still in receiving"), "{}", m.why);
        assert!(m.places.is_empty(), "an unread partition has no places");
    }

    /// EACH STATION AT ITS PARTITIONED COUNT. Live on 2026-09-24 the
    /// marshalling platforms drew 562 standings under a head of 236:
    /// each station drew its full depth, because the station reads carry
    /// no partition. The server holds it, so it says per station how many
    /// of MARSHALLING'S members stand there — an untriaged packet at the
    /// same station is receiving's and is not among them. A packet at
    /// two stations is at both, and the places sum past the head by
    /// exactly the packets that stand twice.
    #[test]
    fn marshalling_says_how_many_of_its_own_members_stand_at_each_station() {
        let untriaged = admitted(
            "backlog-item",
            "untriaged",
            &[("triage", "task", StepStatus::Ready)],
        );
        let triaged = admitted(
            "backlog-item",
            "triaged",
            &[
                ("triage", "task", StepStatus::Completed),
                ("build", "task", StepStatus::Ready),
            ],
        );
        let (u, tr) = (untriaged.0.id.to_string(), triaged.0.id.to_string());
        let inbound = vec![untriaged, triaged];
        let stations = vec![
            holding("q.platform-admin.task", &[&u, &tr, "other"]),
            holding("a.platform-admin.opus", &[&tr]),
            holding("design-review", &[]),
        ];
        let status = empty_status();
        let out = regions(&inputs(
            &status,
            &[],
            &[],
            &[],
            &[],
            Some(&inbound),
            Some(&stations),
        ));
        let m = by_name(&out, "marshalling");
        assert_eq!(m.count, Some(2), "{}", m.why);
        let places: Vec<(&str, usize)> = m
            .places
            .iter()
            .map(|p| (p.name.as_str(), p.count))
            .collect();
        assert_eq!(
            places,
            vec![
                ("q.platform-admin.task", 2),
                ("a.platform-admin.opus", 1),
                ("design-review", 0),
            ],
            "every station, in the registry's order, at marshalling's own members"
        );
        let drawn: usize = m.places.iter().map(|p| p.count).sum();
        assert_eq!(
            drawn - m.count.unwrap(),
            1,
            "the one packet at two stations"
        );
        // Nothing else has places it does not declare.
        assert!(by_name(&out, "receiving").places.is_empty());
    }

    /// STATIONS THE SERVER CANNOT JUDGE ARE COUNTED IN THE HEADER
    /// (decision 11): blindness is itself a KPI. A station is unjudged by
    /// the same predicate that draws its glyph `?`, so the header and the
    /// glyphs cannot disagree about how many there are.
    #[test]
    fn marshalling_counts_the_stations_it_cannot_judge_in_its_header() {
        let blind = |name: &str| StationReading {
            name: name.into(),
            served: None,
            previous_served: None,
            ..Default::default()
        };
        let stations = vec![
            blind("design-review"),
            blind("a.platform-admin.opus"),
            holding("q.platform-admin.task", &[]),
        ];
        let status = empty_status();
        let out = regions(&inputs(
            &status,
            &[],
            &[],
            &[],
            &[],
            Some(&[]),
            Some(&stations),
        ));
        let m = by_name(&out, "marshalling");
        let unjudged = m
            .kpi
            .iter()
            .find(|k| k.name == "stations unjudged")
            .expect("the header counts the stations it cannot judge");
        assert_eq!(unjudged.value, Some(2.0));
        assert_eq!(unjudged.text, "2 stations unjudged");
        let glyphs = m
            .machines
            .iter()
            .filter(|g| g.state == MachineState::Unknown)
            .count();
        assert_eq!(glyphs, 2, "the header's count is the glyphs' count");

        let judged = vec![holding("q.platform-admin.task", &[])];
        let out = regions(&inputs(
            &status,
            &[],
            &[],
            &[],
            &[],
            Some(&[]),
            Some(&judged),
        ));
        let k = by_name(&out, "marshalling")
            .kpi
            .iter()
            .find(|k| k.name == "stations unjudged")
            .cloned()
            .expect("a zero is a reading too");
        assert_eq!(
            (k.value, k.text.as_str()),
            (Some(0.0), "every station judged")
        );
    }
}
