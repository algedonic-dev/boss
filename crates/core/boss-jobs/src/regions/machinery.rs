//! The machinery (design d2154293, car 5): the gate bays, the
//! conductor, the stations, the runners and the crews, each judged here
//! and hung on the region it works in — and the hosts that SHOULD have a
//! runner (backlog 49ed87b4), drawn from the estate registry rather than
//! from what answered, which stand in the plant.

use super::*;

/// The role a node declares when it answers ops-request packets — a
/// Class of `node`, joined through `node_roles` (202609120300), the
/// same vocabulary `cluster-operator` lives in. The tree declares it
/// per machine in infra/estate/estate.toml and the launcher publishes
/// it on every start; this constant is how the map asks the registry
/// which hosts SHOULD have a runner.
pub const OPS_RUNNER_ROLE: &str = "ops-runner";

/// THE CREWS' PACKET KIND (design 511fa7d4 car 2b). One open
/// `work-session` is one crew standing on the shop floor: the
/// SessionStart hook files it and the prompt hook heartbeats it.
pub const SESSION_KIND: &str = "work-session";

/// Silent this long and a crew is drawn IDLE rather than at work. The
/// one copy since the Crew Board and its `IDLE_AFTER_MS` were deleted
/// (backlog 462fb22a). The session's own silence rule ends it at six
/// hours; this is only where the floor stops crediting it with work.
pub const CREW_IDLE_HOURS: i64 = 1;

/// A host the registry expects an ops-runner on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerHost {
    /// The estate node id — what an ops-request carries as
    /// `metadata.host` and what the runner presents as `HOST_ID`.
    pub id: String,
    pub label: String,
}

/// The hosts a runner is EXPECTED on, from the estate registry's rows.
/// A retired machine is not expected to answer; a node declaring no
/// roles is not a runner host. One definition, read by the handler
/// that fetches the evidence and by the drawing below (CLAUDE.md §9a).
pub fn runner_hosts_of(nodes: &[crate::port::EstateNode]) -> Vec<RunnerHost> {
    nodes
        .iter()
        .filter(|n| !n.retired)
        .filter(|n| n.roles.iter().any(|r| r == OPS_RUNNER_ROLE))
        .map(|n| RunnerHost {
            id: n.id.clone(),
            label: n.label.clone(),
        })
        .collect()
}

/// The runners the map draws, one per region: the verb whose
/// ops-requests are the only evidence there is, the region it works
/// in, and what to call it. `http/regions.rs` reads the verbs from
/// [`RUNNER_VERBS`], derived from this — one list, so the read and the
/// drawing cannot drift (CLAUDE.md §9a).
const RUNNERS: [(&str, &str, &str); 2] = [
    ("converge", "arrivals", "converge runner"),
    ("run-car-probe", "shed", "probe runner"),
];

/// The ops-request verbs the handler fetches the newest request of.
pub fn runner_verbs() -> Vec<&'static str> {
    RUNNERS.iter().map(|(verb, _, _)| *verb).collect()
}

fn machine(id: String, name: &str, state: MachineState, why: String) -> Machine {
    Machine {
        id,
        name: name.to_string(),
        state,
        why,
    }
}

/// THE GATE BAYS. The policy declares how many there are and this
/// process counts what occupies them, so a bay nothing is in is
/// OBSERVED empty — the one machine here that can honestly be idle. A
/// bay whose run is `stale` holds a corpse, which is the yard's own
/// judgement (`yard::GATE_MAX_ACTIVE_HOURS`), read rather than redone.
fn gate_bays(inputs: &RegionInputs<'_>) -> Vec<Machine> {
    let g = &inputs.status.gates;
    let capacity = usize::try_from(g.capacity).unwrap_or(0);
    // Never fewer bays than there are runs standing in them: a run the
    // policy has no slot for is still occupying something.
    (0..capacity.max(g.active.len()))
        .map(|i| {
            let id = format!("gate-bay-{}", i + 1);
            let name = format!("bay {}", i + 1);
            match g.active.get(i) {
                Some(a) if a.stale => machine(
                    id,
                    &name,
                    MachineState::Failed,
                    format!(
                        "{} has been active past the gate deadline — a corpse holding the bay",
                        a.branch
                    ),
                ),
                Some(a) => machine(
                    id,
                    &name,
                    MachineState::Running,
                    format!("gating {} since {}", a.branch, a.since),
                ),
                None => machine(id, &name, MachineState::Idle, "free".to_string()),
            }
        })
        .collect()
}

/// THE CONDUCTOR. It declares its heartbeat in the cadence registry,
/// so silence IS judgeable here — and only here. Without that declared
/// interval `silent` can never be true (`yard::conductor_health`), so
/// the machine says unknown rather than inheriting the permissive
/// answer.
fn conductor_machine(h: Option<&ConductorHealth>) -> Machine {
    let id = "conductor".to_string();
    let name = "conductor";
    let Some(h) = h else {
        return machine(
            id,
            name,
            MachineState::Unknown,
            "the conductor's firing record was not read".to_string(),
        );
    };
    // Withheld from this caller by scope (backlog d0058c92): no state
    // can be judged, and the reason is the refusal's, not a failure's.
    if let Some(why) = &h.withheld {
        return machine(id, name, MachineState::Withheld, format!("withheld: {why}"));
    }
    if h.silent {
        let since = match h.silent_for_minutes {
            Some(m) => format!("{m}m since it last fired"),
            None => "past its declared heartbeat".to_string(),
        };
        return machine(
            id,
            name,
            MachineState::Failed,
            format!("SILENT — {since}; every train's truth is last-known-good"),
        );
    }
    if let Some(rc) = h.last_rc.filter(|rc| *rc != 0) {
        let verb = h.last_verb.as_deref().unwrap_or("its last pass");
        return machine(
            id,
            name,
            MachineState::Failed,
            format!("{verb} exited {rc} on its last pass"),
        );
    }
    if h.expected_every_minutes.is_none() {
        return machine(
            id,
            name,
            MachineState::Unknown,
            "no heartbeat is declared in the cadence registry, so silence cannot be judged"
                .to_string(),
        );
    }
    match h.silent_for_minutes {
        Some(m) => machine(
            id,
            name,
            MachineState::Running,
            format!(
                "{} {m}m ago, within its declared heartbeat",
                h.last_verb.as_deref().unwrap_or("fired")
            ),
        ),
        None => machine(
            id,
            name,
            MachineState::Unknown,
            "no firing on record to read a tick from".to_string(),
        ),
    }
}

/// A STATION THE SERVER CANNOT JUDGE: flow the membership reader could
/// not count — the `None` arm below, which draws the
/// `?` glyph. Marshalling's header counts these ("2 stations
/// unjudged", design 62de32ae decision 11) so that blindness is itself
/// a number; the test
/// `marshalling_counts_the_stations_it_cannot_judge_in_its_header` holds
/// the header's count to the glyphs'.
pub(super) fn unjudged(s: &StationReading) -> bool {
    s.served.is_none()
}

/// THE STATIONS. Each is a registry row this process evaluated, so its
/// presence is a fact and an empty one is genuinely idle. Flow the reader
/// could not count is unknown, not zero: a station holding work whose
/// movement nobody can count is exactly the case an idle glyph would
/// lie about.
fn station_machines(inputs: &RegionInputs<'_>) -> Vec<Machine> {
    let Some(rows) = inputs.stations else {
        return vec![machine(
            "stations".to_string(),
            "the stations",
            MachineState::Unknown,
            "the station registry could not be read".to_string(),
        )];
    };
    rows.iter()
        .map(|s| {
            let held = s.members.len();
            let id = format!("station:{}", s.name);
            let (state, why) = match (s.served, s.flow_stale_since) {
                (None, Some(since)) => (
                    MachineState::Stale,
                    format!(
                        "{held} standing — stale since {}: {}",
                        since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                        s.flow_unread
                            .as_deref()
                            .unwrap_or("the membership projection stopped refreshing")
                    ),
                ),
                (None, None) => (
                    MachineState::Unknown,
                    format!(
                        "{held} standing — {}",
                        s.flow_unread.as_deref().unwrap_or(
                            "this station's flow was not read, so whether it moves cannot be told"
                        )
                    ),
                ),
                // Finished steps the station keeps on record: nothing there
                // waits, so nothing was due to leave (backlog 065e41fe).
                (Some(0), _) if held > 0 && !super::marshalling::not_draining(s) => (
                    MachineState::Idle,
                    format!("{held} standing on record, every step there finished — no work waits"),
                ),
                // Nothing served: judged on what stands there, by the
                // region's own rule (backlog 6254e602) — a station whose
                // every step waits on its named owner inside its declared
                // bound — or whose packet waits on the open packet it is
                // blocked by, which dispatch passes over (backlog
                // 59dfc67e) — is not a failed machine, only a quiet one.
                (Some(0), _) if held > 0 => match super::marshalling::station_wait(
                    s,
                    inputs.internal_protocols,
                    inputs.now,
                ) {
                    Ok(waits) => (
                        MachineState::Idle,
                        format!(
                            "{held} standing and nothing served in the window — waiting, each packet on a named owner inside its declared bound or on the open packet it is blocked by: {}",
                            super::marshalling::waits_text(&waits)
                        ),
                    ),
                    Err(why) => (
                        MachineState::Failed,
                        format!(
                            "{held} standing and nothing served in the window — not draining: {}",
                            super::marshalling::capped(&why)
                        ),
                    ),
                },
                (Some(n), _) if n > 0 => (
                    MachineState::Running,
                    format!("{n} served in the window, {held} standing"),
                ),
                (Some(_), _) => (
                    MachineState::Idle,
                    "nothing standing, nothing served in the window".to_string(),
                ),
            };
            machine(id, &s.name, state, why)
        })
        .collect()
}

/// A RUNNER, from its ops-requests — and ONLY from them. A runner
/// polls; it declares no heartbeat anywhere this process can read, so
/// silence says nothing and is never a failure here.
///
/// The machine reports the RUNNER, not the verb's verdict. A verb that
/// answered with a non-zero exit ran fine — `run-car-probe` answers 75
/// ("not yet") on most passes, and a probe judged false is the car's
/// business, which the shed region already reads. What IS the runner's
/// failure: a refusal, and a request closed with no answer recorded at
/// all.
fn runner_machine(inputs: &RegionInputs<'_>, verb: &str, name: &str) -> Machine {
    let id = format!("runner:{verb}");
    let Some(rows) = inputs.ops_requests else {
        return machine(
            id,
            name,
            MachineState::Unknown,
            "the ops-request rows could not be read".to_string(),
        );
    };
    let newest = rows
        .iter()
        .filter(|(j, _)| j.metadata.get("verb").and_then(Value::as_str) == Some(verb))
        .max_by_key(|(j, _)| opened_at(j));
    let Some((job, steps)) = newest else {
        return machine(
            id,
            name,
            MachineState::Unknown,
            format!(
                "no {verb} request in the window read — this runner declares no heartbeat, so its silence cannot be judged"
            ),
        );
    };
    judge_request(id, name, verb, job, steps)
}

/// What ONE ops-request says about the runner that took it — shared by
/// the verb runners above and the per-host runners below, so a
/// disposition means the same thing whichever glyph reads it.
fn judge_request(id: String, name: &str, verb: &str, job: &Job, steps: &[Step]) -> Machine {
    if job.status != boss_core::job::JobStatus::Closed {
        return machine(
            id,
            name,
            MachineState::Running,
            format!("a {verb} request is in flight"),
        );
    }
    let execute = find_step(steps, "execute", "Execute the verb");
    let at = match closed_at(job) {
        Some(at) => format!(" at {}", at.format("%H:%MZ")),
        None => String::new(),
    };
    // HOW THE VERB ENDED IS READ ONCE, by the one classifier (design
    // b7bb1625, backlog 50a1578f): this glyph said "answered exit 1" for
    // ops-request 02035ff0's failed move. A verb that ran and failed
    // leaves the RUNNER idle — that is the verb's business, and 75 is
    // most probe passes — but the words say FAILED. An answer recorded
    // with no trustworthy exit IS the runner's failure: it writes an
    // exit on every invocation it records.
    let Some(md) = execute
        .map(|s| &s.metadata)
        .filter(|md| !md_str(md, "disposition").is_empty())
    else {
        return machine(
            id,
            name,
            MachineState::Failed,
            format!("the last {verb} request closed with no answer recorded"),
        );
    };
    use crate::ops_execution::{Effect, Execution, NOT_YET_EXIT, classify};
    match classify(md) {
        // Exit 0 is execution success, never proof of the effect, so the
        // qualification rides beside the answer (review 6f984dc7 finding
        // 1: this arm read `Answered { .. }` and an unproven converge
        // said only "answered exit 0"). The runner stays idle, as it does
        // for a failed exit: the effect is the verb's business.
        Execution::Answered { effect } => machine(
            id,
            name,
            MachineState::Idle,
            format!(
                "last {verb} answered exit 0{at} — {}",
                match effect {
                    Effect::Unproven(why) => format!("EFFECT UNPROVEN: {why}"),
                    Effect::Shown(line) => format!("effect shown: {line}"),
                    Effect::Unread(why) => format!("effect unread: {why}"),
                    Effect::Undeclared => "no effect qualification recorded".to_string(),
                }
            ),
        ),
        Execution::Failed { exit, timed_out } => machine(
            id,
            name,
            MachineState::Idle,
            format!(
                "last {verb} FAILED exit {exit}{}{at}",
                if exit == NOT_YET_EXIT {
                    " (not yet)"
                } else if timed_out {
                    " (killed at its timeout)"
                } else {
                    ""
                },
            ),
        ),
        // A refusal keeps its own reason (review 6f984dc7 finding 2: this
        // arm printed "outside the allowlist" for every refusal, an
        // expired approval included). None recorded is said, not invented.
        Execution::Refused { reason } => machine(
            id,
            name,
            MachineState::Failed,
            format!(
                "the last {verb} request was refused — {}",
                reason.as_deref().unwrap_or("no reason recorded")
            ),
        ),
        Execution::Indeterminate { raw, cause } => machine(
            id,
            name,
            MachineState::Failed,
            format!(
                "the last {verb} request is INDETERMINATE — {cause}{}",
                raw.map(|r| format!(" (exit recorded as {r:?})"))
                    .unwrap_or_default()
            ),
        ),
    }
}

/// THE HOSTS THE REGISTRY EXPECTS A RUNNER ON (backlog 49ed87b4).
///
/// The verb runners above are named by the requests they HAPPEN to
/// have answered, which is exactly the reading that cannot see a dead
/// host: a machine that answers nothing is drawn nowhere, and an
/// absent glyph is indistinguishable from a runner that does not
/// exist. The estate registry is the independent statement of which
/// hosts SHOULD be answering, so every declared host stands on the map
/// whether or not it has said anything — the false-empty class closed
/// at its most consequential point.
///
/// They are THE PLANT ([`Regions::plant`]; design 62de32ae, decision
/// 11). They stood in receiving until 2026-09-24, on the reasoning that
/// an ops-request is an inbound platform kind; the review read that as
/// arbitrary — a host runner moves nothing into receiving, and it
/// answers the converge for arrivals and the probe for the shed alike.
/// Machinery that serves every region belongs to none of them.
///
/// A declared host with no request in the window is UNKNOWN, never
/// idle: a runner still declares no poll interval anywhere the system
/// of record can read, so its silence remains unjudgeable. That is the
/// heartbeat half of 49ed87b4 and it is deliberately not claimed here
/// — this half makes the silence VISIBLE, not readable.
pub(super) fn host_runner_machines(inputs: &RegionInputs<'_>) -> Vec<Machine> {
    let Some(hosts) = inputs.runner_hosts else {
        return vec![machine(
            "runner:hosts".to_string(),
            "the ops runners",
            MachineState::Unknown,
            "the estate registry could not be read, so which hosts should have a runner is unknown"
                .to_string(),
        )];
    };
    hosts
        .iter()
        .map(|host| {
            let id = format!("runner:host:{}", host.id);
            let name = format!("{} runner", host.label);
            let Some(rows) = inputs.ops_requests else {
                return machine(
                    id,
                    &name,
                    MachineState::Unknown,
                    "the ops-request rows could not be read".to_string(),
                );
            };
            // ANY verb it answered is evidence the runner polled — a
            // `df` answer proves the loop is alive exactly as a
            // `converge` does.
            let newest = rows
                .iter()
                .filter(|(j, _)| md_str(&j.metadata, "host") == host.id)
                .max_by_key(|(j, _)| opened_at(j));
            match newest {
                Some((job, steps)) => {
                    let verb = md_str(&job.metadata, "verb");
                    let verb = if verb.is_empty() { "ops" } else { verb };
                    judge_request(id, &name, verb, job, steps)
                }
                None => machine(
                    id,
                    &name,
                    MachineState::Unknown,
                    format!(
                        "the estate registry declares an ops-runner on {}, and no request it answered is in the window; a runner declares no poll interval the record can read, so its silence cannot be judged",
                        host.id
                    ),
                ),
            }
        })
        .collect()
}

/// The machinery of one region, by name. A region this answers nothing
/// for has no machine of ours in it — which is a fact, not a gap.
/// THE CREWS ON THE FLOOR — one machine per open session (design
/// 511fa7d4 car 2b, backlog 94c6ffd0). A crew is the only machinery on
/// the map that is mostly a HUMAN or an agent's own session rather than
/// a loop of ours, and it is read the same way: `running` while the
/// heartbeat is fresh, `idle` past [`CREW_IDLE_HOURS`] of silence, and
/// `unknown` where nothing measured it.
///
/// A session that has never prompted is UNKNOWN, not idle. Idle is a
/// reading — "it is here and it has no work" — and the only thing that
/// can take it is the heartbeat the prompt hook writes. Before the
/// first prompt there is no such reading, and a confident idle would
/// say the operator walked away when nothing asked.
fn crew_machines(inputs: &RegionInputs<'_>) -> Vec<Machine> {
    let Some(sessions) = inputs.sessions else {
        return vec![machine(
            "crews".to_string(),
            "crews",
            MachineState::Unknown,
            "the work-session packets could not be read".to_string(),
        )];
    };
    let runs_of = |id: &str| {
        inputs
            .agent_runs
            .unwrap_or(&[])
            .iter()
            .filter(|(j, _)| j.status == JobStatus::Open)
            .filter(|(j, _)| md_str(&j.metadata, "session") == id)
            .count()
    };
    sessions
        .iter()
        .map(|s| {
            let id = s.id.to_string();
            let name = {
                let actor = md_str(&s.metadata, "actor");
                if actor.is_empty() {
                    s.title.clone()
                } else {
                    actor.to_string()
                }
            };
            let working = plural(runs_of(&id), "run in flight", "runs in flight");
            let (state, why) = match meta_instant(&s.metadata, "last_active_at") {
                None => (
                    MachineState::Unknown,
                    format!(
                        "no heartbeat on the packet — nothing says whether anyone is here; {working}"
                    ),
                ),
                Some(beat) => {
                    let silent = (inputs.now - beat).num_minutes().max(0);
                    if silent > CREW_IDLE_HOURS * 60 {
                        (
                            MachineState::Idle,
                            format!("silent for {silent} min; {working}"),
                        )
                    } else {
                        (
                            MachineState::Running,
                            format!("last prompt {silent} min ago; {working}"),
                        )
                    }
                }
            };
            machine(format!("session:{id}"), &name, state, why)
        })
        .collect()
}

pub(super) fn machines_of(name: &str, inputs: &RegionInputs<'_>) -> Vec<Machine> {
    let mut out = match name {
        "shop-floor" => crew_machines(inputs),
        "gates" => gate_bays(inputs),
        "track" => vec![conductor_machine(inputs.conductor)],
        "marshalling" => station_machines(inputs),
        _ => Vec::new(),
    };
    out.extend(
        RUNNERS
            .iter()
            .filter(|(_, region, _)| *region == name)
            .map(|(verb, _, label)| runner_machine(inputs, verb, label)),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regions::fixtures::*;

    /// An ops-request as the runner leaves it: the packet plus the
    /// `execute` step the runner completes in one write.
    fn ops_request(
        verb: &str,
        status: JobStatus,
        disposition: Option<&str>,
        exit: Option<&str>,
    ) -> (Job, Vec<Step>) {
        let job = job(
            "ops-request",
            verb,
            status,
            json!({ "verb": verb, "opened_at": "2026-09-19T11:00:00Z", "closed_at": "2026-09-19T11:01:00Z" }),
        );
        let mut execute = step(&job, "execute", StepStatus::Completed, None);
        execute.metadata = json!({
            "disposition": disposition.unwrap_or(""),
            "exit_code": exit.unwrap_or(""),
        });
        (job, vec![execute])
    }

    /// A machine nobody can read is UNKNOWN, and unknown is its own
    /// reading — never the idle one. This is the whole point of the
    /// fourth state: a default of `idle` would have the world map draw
    /// a calm, confident machinery hall for a system nothing is
    /// measuring.
    #[test]
    fn an_unreadable_machine_is_unknown_and_never_idle() {
        let status = empty_status();
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), None);
        i.conductor = None;
        i.ops_requests = None;
        let out = regions(&i);
        assert_eq!(
            machine_state(&out, "track", "conductor"),
            MachineState::Unknown
        );
        assert_eq!(
            machine_state(&out, "shed", "runner:run-car-probe"),
            MachineState::Unknown
        );
        assert_eq!(
            machine_state(&out, "arrivals", "runner:converge"),
            MachineState::Unknown
        );
        assert_eq!(
            machine_state(&out, "marshalling", "stations"),
            MachineState::Unknown
        );
        // And nothing unknown is ever drawn as idle anywhere on the map.
        for r in &out.regions {
            for m in &r.machines {
                assert_ne!(
                    (m.state, m.why.contains("could not be read")),
                    (MachineState::Idle, true),
                    "{}/{}: {}",
                    r.name,
                    m.id,
                    m.why
                );
            }
        }
    }

    /// A conductor that declares no heartbeat cannot be judged silent —
    /// `yard::conductor_health` leaves `silent` false — so the machine
    /// says unknown rather than inheriting that permissive answer.
    #[test]
    fn the_conductor_is_running_idle_never_and_unknown_without_a_declared_heartbeat() {
        let status = empty_status();
        let heard = crate::yard::conductor_health(
            Some(t("2026-09-19T11:55:00Z")),
            Some("reconcile"),
            Some(0),
            Some(10),
            Some(t(NOW)),
        );
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[]));
        i.conductor = Some(&heard);
        assert_eq!(
            machine_state(&regions(&i), "track", "conductor"),
            MachineState::Running
        );

        let undeclared = crate::yard::conductor_health(
            Some(t("2026-09-19T01:00:00Z")),
            Some("reconcile"),
            Some(0),
            None,
            Some(t(NOW)),
        );
        i.conductor = Some(&undeclared);
        assert_eq!(
            machine_state(&regions(&i), "track", "conductor"),
            MachineState::Unknown
        );
    }

    /// A failed machine troubles its territory at WORLD scale: the
    /// region turns troubled and the machine's own sentence leads the
    /// `why`, so the map names the failure without a zoom.
    #[test]
    fn a_silent_conductor_fails_its_machine_and_troubles_the_track() {
        let status = empty_status();
        let silent = crate::yard::conductor_health(
            Some(t("2026-09-19T10:00:00Z")),
            Some("reconcile"),
            Some(0),
            Some(10),
            Some(t(NOW)),
        );
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[]));
        i.conductor = Some(&silent);
        let out = regions(&i);
        assert_eq!(
            machine_state(&out, "track", "conductor"),
            MachineState::Failed
        );
        let track = by_name(&out, "track");
        assert_eq!(track.state, RegionState::Troubled);
        assert!(track.why.starts_with("conductor: SILENT"), "{}", track.why);
        // The region's own reading is kept behind the machine's, not
        // overwritten — a verdict adds to the record, it does not
        // replace it.
        assert!(track.why.contains("no train on the track"), "{}", track.why);
    }

    /// THE GLYPH STILL REPORTS THE RUNNER, AND ITS WORDS NAME HOW THE
    /// VERB ENDED (design b7bb1625, backlog 50a1578f). Ops-request
    /// 02035ff0 exited 1 and this machine said "last converge answered
    /// exit 1" — the word a reader takes for success. A verb that ran
    /// and failed leaves the runner idle and says FAILED; an answer
    /// recorded with no exit is the runner's own defect (it writes one
    /// on every invocation), so the runner fails, naming the unknown.
    #[test]
    fn a_runner_names_a_failed_verb_and_an_unknown_result_fails_the_runner() {
        let status = empty_status();
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[]));
        let failed = [ops_request(
            "converge",
            JobStatus::Closed,
            Some("answered"),
            Some("1"),
        )];
        i.ops_requests = Some(&failed);
        let out = regions(&i);
        let m = machines_in(&out, "arrivals")
            .iter()
            .find(|m| m.id == "runner:converge")
            .expect("the converge runner");
        assert_eq!(m.state, MachineState::Idle);
        assert!(
            m.why.starts_with("last converge FAILED exit 1") && !m.why.contains("answered"),
            "{}",
            m.why
        );

        let unknown = [ops_request(
            "converge",
            JobStatus::Closed,
            Some("answered"),
            None,
        )];
        i.ops_requests = Some(&unknown);
        let out = regions(&i);
        let m = machines_in(&out, "arrivals")
            .iter()
            .find(|m| m.id == "runner:converge")
            .expect("the converge runner");
        assert_eq!(m.state, MachineState::Failed);
        assert!(
            m.why.contains("INDETERMINATE") && m.why.contains("no exit was recorded"),
            "{}",
            m.why
        );
    }

    /// The runner machine reports the RUNNER, not the verb's verdict:
    /// `run-car-probe` answers 75 ("not yet") on most passes and the
    /// runner is fine. A refusal is its failure.
    #[test]
    fn a_runner_that_answered_is_idle_whatever_the_verb_exited_and_a_refusal_fails_it() {
        let status = empty_status();
        let answered = [ops_request(
            "run-car-probe",
            JobStatus::Closed,
            Some("answered"),
            Some("75"),
        )];
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[]));
        i.ops_requests = Some(&answered);
        let out = regions(&i);
        assert_eq!(
            machine_state(&out, "shed", "runner:run-car-probe"),
            MachineState::Idle
        );
        assert_eq!(by_name(&out, "shed").state, RegionState::Clear);

        let refused = [ops_request(
            "converge",
            JobStatus::Closed,
            Some("refused"),
            None,
        )];
        i.ops_requests = Some(&refused);
        let out = regions(&i);
        assert_eq!(
            machine_state(&out, "arrivals", "runner:converge"),
            MachineState::Failed
        );
        assert_eq!(by_name(&out, "arrivals").state, RegionState::Troubled);
        // The probe runner has no request in these rows at all — which
        // is unknown, not idle: it declares no heartbeat.
        assert_eq!(
            machine_state(&out, "shed", "runner:run-car-probe"),
            MachineState::Unknown
        );

        let in_flight = [ops_request("converge", JobStatus::Open, None, None)];
        i.ops_requests = Some(&in_flight);
        assert_eq!(
            machine_state(&regions(&i), "arrivals", "runner:converge"),
            MachineState::Running
        );
    }

    /// An ops-request whose execute record carries more than the
    /// disposition and the exit: the effect qualification, a refusal's
    /// reason — the keys the runner writes beside them.
    fn ops_request_with(
        verb: &str,
        disposition: &str,
        exit: Option<&str>,
        extra: Value,
    ) -> (Job, Vec<Step>) {
        let (job, mut steps) = ops_request(verb, JobStatus::Closed, Some(disposition), exit);
        if let (Some(md), Some(add)) = (steps[0].metadata.as_object_mut(), extra.as_object()) {
            md.extend(add.clone());
        }
        (job, steps)
    }

    /// The converge runner's state and sentence over these rows alone.
    fn converge_why(rows: &[(Job, Vec<Step>)]) -> (MachineState, String) {
        let status = empty_status();
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[]));
        i.ops_requests = Some(rows);
        let out = regions(&i);
        let m = machines_in(&out, "arrivals")
            .iter()
            .find(|m| m.id == "runner:converge")
            .expect("the converge runner");
        (m.state, m.why.clone())
    }

    /// AN EXIT 0 IS EXECUTION SUCCESS, NEVER PROOF OF THE EFFECT, AND
    /// THE GLYPH SAYS WHICH (design b7bb1625; review 6f984dc7 finding
    /// 1). The classifier kept `effect_unproven` beside the answer and
    /// this reader dropped it through `Answered { .. }`, so a converge
    /// whose replicas were never observed read "answered exit 0" and
    /// nothing else. Each qualification rides beside the answer, and a
    /// record carrying none says so rather than reading as a clean one.
    /// The runner stays idle: the effect is the verb's business, as a
    /// failed exit is.
    #[test]
    fn an_exit_zero_keeps_its_effect_qualification_beside_the_answer() {
        for (key, text, word) in [
            (
                "effect_unproven",
                "expected replicas were not observed",
                "EFFECT UNPROVEN",
            ),
            ("effect_unread", "prints no re-list", "effect unread"),
            ("effect", "acts: OK — deleted 3", "effect shown"),
        ] {
            let rows = [ops_request_with(
                "converge",
                "answered",
                Some("0"),
                json!({ key: text }),
            )];
            let (state, why) = converge_why(&rows);
            assert_eq!(state, MachineState::Idle, "{key}: {why}");
            assert!(
                why.starts_with("last converge answered exit 0")
                    && why.contains(word)
                    && why.contains(text),
                "{key}: {why}"
            );
        }
        let rows = [ops_request_with(
            "converge",
            "answered",
            Some("0"),
            json!({}),
        )];
        let (_, why) = converge_why(&rows);
        assert!(why.contains("no effect qualification recorded"), "{why}");
    }

    /// A REFUSAL KEEPS ITS OWN REASON (design b7bb1625; review 6f984dc7
    /// finding 2). This reader printed "outside the allowlist" for every
    /// refusal, sending a reader of an expired approval to the wrong
    /// cause. The recorded reason is the sentence; a refusal recording
    /// none says that, and never invents one.
    #[test]
    fn a_refused_runner_names_the_reason_its_record_gives() {
        let rows = [ops_request_with(
            "converge",
            "refused",
            None,
            json!({ "reason": "approval expired before execution" }),
        )];
        let (state, why) = converge_why(&rows);
        assert_eq!(state, MachineState::Failed);
        assert!(
            why.contains("refused — approval expired before execution")
                && !why.contains("allowlist"),
            "{why}"
        );
        let rows = [ops_request_with("converge", "refused", None, json!({}))];
        let (state, why) = converge_why(&rows);
        assert_eq!(state, MachineState::Failed);
        assert!(
            why.contains("no reason recorded") && !why.contains("allowlist"),
            "{why}"
        );
    }

    /// A gate bay is the one machine that can honestly be idle: the
    /// policy declares how many bays there are and this process counts
    /// what stands in them, so an empty bay is OBSERVED empty.
    #[test]
    fn every_gate_bay_the_policy_declares_is_a_machine_and_a_corpse_fails_one() {
        let run = job(
            "gate-run",
            "gate feat/x",
            JobStatus::Open,
            json!({ "branch": "feat/x", "opened_at": "2026-09-17T00:00:00Z" }),
        );
        let runs = [run];
        let status = build_status_for(
            YardInputs {
                gate_runs: &runs
                    .iter()
                    .map(|j| (j.clone(), Vec::new()))
                    .collect::<Vec<_>>(),
                now: Some(t(NOW)),
                ..Default::default()
            },
            Reading::Read,
            BoardingReadings::default(),
        );
        let out = regions(&inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[])));
        let bays = machines_in(&out, "gates");
        assert_eq!(
            bays.len(),
            usize::try_from(status.gates.capacity).unwrap(),
            "one machine per declared bay"
        );
        // The run opened two days ago, so the yard calls it stale — a
        // corpse holding the bay, which fails that bay and troubles the
        // gates.
        assert_eq!(
            machine_state(&out, "gates", "gate-bay-1"),
            MachineState::Failed
        );
        assert_eq!(
            machine_state(&out, "gates", "gate-bay-2"),
            MachineState::Idle
        );
        assert_eq!(by_name(&out, "gates").state, RegionState::Troubled);
    }

    /// A station whose flow the cube cannot count is UNKNOWN even while
    /// it holds work — the reading an idle glyph would lie about.
    #[test]
    fn a_station_with_uncountable_flow_is_unknown_and_draining_is_clear() {
        let status = empty_status();
        let rows = [
            StationReading {
                name: "design-review".into(),
                members: vec!["a".into(), "b".into()],
                served: None,
                flow_unread: None,
                flow_stale_since: None,
                previous_served: None,
                flow_folded: false,
                opened: Default::default(),
                standing: Vec::new(),
                blocked: Default::default(),
            },
            StationReading {
                name: "backlog".into(),
                members: vec!["c".into()],
                served: Some(3),
                flow_unread: None,
                flow_stale_since: None,
                previous_served: Some(2),
                flow_folded: false,
                opened: Default::default(),
                standing: Vec::new(),
                blocked: Default::default(),
            },
            StationReading {
                name: "quiet".into(),
                members: vec![],
                served: Some(0),
                flow_unread: None,
                flow_stale_since: None,
                previous_served: Some(0),
                flow_folded: false,
                opened: Default::default(),
                standing: Vec::new(),
                blocked: Default::default(),
            },
        ];
        let out = regions(&inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&rows)));
        assert_eq!(
            machine_state(&out, "marshalling", "station:design-review"),
            MachineState::Unknown
        );
        assert_eq!(
            machine_state(&out, "marshalling", "station:backlog"),
            MachineState::Running
        );
        assert_eq!(
            machine_state(&out, "marshalling", "station:quiet"),
            MachineState::Idle
        );
    }

    #[test]
    fn each_original_flow_refusal_survives_machine_readings() {
        let status = empty_status();
        for why in [
            "native membership starting state exceeds row bound",
            "native membership starting state exceeds byte bound",
            "committed original membership or registry facts await audit relay",
        ] {
            let rows = [StationReading {
                name: "refused-flow".into(),
                flow_unread: Some(why.into()),
                ..Default::default()
            }];
            let out = regions(&inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&rows)));
            let machines = machines_in(&out, "marshalling");
            let station = machines
                .iter()
                .find(|m| m.id == "station:refused-flow")
                .unwrap();
            assert_eq!(station.state, MachineState::Unknown);
            assert!(station.why.contains(why), "{why:?}");
        }
    }

    /// Backlog 4db21aaf: a flow unread because the projection's last
    /// generation went stale draws the station STALE and names that
    /// generation's instant, where it drew `unknown` for eight days
    /// (orient: "UNKNOWN marshalling gates — 1 standing — membership
    /// projection is stale; ..."). An over-limit station still fails, and
    /// an unread flow with no generation behind it is still unknown.
    #[test]
    fn a_station_whose_projection_went_stale_is_drawn_stale_since_its_last_generation() {
        let status = empty_status();
        let since = parse_instant("2026-10-30T16:58:57Z").unwrap();
        let why = "membership projection is stale; latest refresh refused: 48-hour history: storage failure: complete native membership history exceeds row bound; last generation 2026-10-30 16:58:57.518989 UTC";
        let rows = [
            StationReading {
                name: "gates".into(),
                members: vec!["a".into()],
                flow_unread: Some(why.into()),
                flow_stale_since: Some(since),
                ..Default::default()
            },
            StationReading {
                name: "crowded".into(),
                members: vec!["b".into()],
                flow_unread: Some(why.into()),
                flow_stale_since: Some(since),
                ..Default::default()
            },
            StationReading {
                name: "never-read".into(),
                members: vec!["c".into()],
                flow_unread: Some("membership generation pending".into()),
                ..Default::default()
            },
        ];
        let out = regions(&inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&rows)));
        let machines = machines_in(&out, "marshalling");
        let gates = machines
            .iter()
            .find(|machine| machine.id == "station:gates")
            .unwrap();
        assert_eq!(gates.state, MachineState::Stale);
        assert!(
            gates
                .why
                .starts_with("1 standing — stale since 2026-10-30T16:58:57Z: "),
            "{}",
            gates.why
        );
        assert!(gates.why.contains(why), "{}", gates.why);
        assert_eq!(
            machine_state(&out, "marshalling", "station:crowded"),
            MachineState::Stale
        );
        assert_eq!(
            machine_state(&out, "marshalling", "station:never-read"),
            MachineState::Unknown
        );
    }

    /// The verbs the handler fetches are DERIVED from the runner table
    /// the map draws from, so the read and the drawing cannot drift
    /// (CLAUDE.md §9a).
    #[test]
    fn the_runner_verbs_the_handler_reads_are_the_runners_the_map_draws() {
        assert_eq!(runner_verbs(), vec!["converge", "run-car-probe"]);
    }

    /// The same ops-request, filed against a host — what a runner reads
    /// to decide a packet is its own (`ops-runner.sh`: metadata.host
    /// equals HOST_ID).
    fn on_host(mut r: (Job, Vec<Step>), host: &str) -> (Job, Vec<Step>) {
        r.0.metadata
            .as_object_mut()
            .expect("job metadata is an object")
            .insert("host".to_string(), json!(host));
        r
    }

    fn host(id: &str) -> RunnerHost {
        RunnerHost {
            id: id.to_string(),
            label: id.to_string(),
        }
    }

    /// THE DEAD HOST IS DRAWN. A runner named only by what it answered
    /// is invisible the moment it stops answering, and an absent glyph
    /// is indistinguishable from a runner that does not exist. The
    /// registry says which hosts SHOULD have one, so the host with
    /// nothing in the window is a machine on the map — unknown, because
    /// a runner still declares no poll interval, never idle.
    #[test]
    fn a_declared_runner_host_with_nothing_in_the_window_is_drawn_unknown_not_absent() {
        let status = empty_status();
        let hosts = [host("forge"), host("boss-gcp")];
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[]));
        i.runner_hosts = Some(&hosts);
        let out = regions(&i);
        let drawn: Vec<&str> = out.plant.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(drawn, vec!["runner:host:forge", "runner:host:boss-gcp"]);
        let m = out
            .plant
            .iter()
            .find(|m| m.id == "runner:host:boss-gcp")
            .expect("the declared host is drawn");
        assert_eq!(m.state, MachineState::Unknown);
        assert!(
            m.why.contains("declares an ops-runner"),
            "the why names the registry that expects it: {}",
            m.why
        );
    }

    /// A host's runner is judged from ANY verb it answered — the
    /// evidence is the runner polling, not what the verb decided. A
    /// refusal and an answerless close are the runner's own failures.
    #[test]
    fn a_runner_host_is_judged_from_any_verb_it_answered() {
        let status = empty_status();
        let hosts = [host("boss-gcp")];
        let rows = [on_host(
            ops_request("uptime", JobStatus::Closed, Some("answered"), Some("0")),
            "boss-gcp",
        )];
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[]));
        i.runner_hosts = Some(&hosts);
        i.ops_requests = Some(&rows);
        assert_eq!(
            plant_state(&regions(&i), "runner:host:boss-gcp"),
            MachineState::Idle
        );

        let refused = [on_host(
            ops_request("converge", JobStatus::Closed, Some("refused"), None),
            "boss-gcp",
        )];
        i.ops_requests = Some(&refused);
        let out = regions(&i);
        assert_eq!(
            plant_state(&out, "runner:host:boss-gcp"),
            MachineState::Failed
        );
        assert_eq!(by_name(&out, "receiving").state, RegionState::Clear);

        let in_flight = [on_host(
            ops_request("df", JobStatus::Open, None, None),
            "boss-gcp",
        )];
        i.ops_requests = Some(&in_flight);
        assert_eq!(
            plant_state(&regions(&i), "runner:host:boss-gcp"),
            MachineState::Running
        );

        // Another host's request is not this host's evidence.
        let elsewhere = [on_host(
            ops_request("uptime", JobStatus::Closed, Some("answered"), Some("0")),
            "forge",
        )];
        i.ops_requests = Some(&elsewhere);
        assert_eq!(
            plant_state(&regions(&i), "runner:host:boss-gcp"),
            MachineState::Unknown
        );
    }

    /// An unread estate registry is ONE unknown machine, never an
    /// estate with no runners in it — the false-empty class the whole
    /// machinery reading exists to refuse.
    #[test]
    fn an_unread_estate_registry_is_unknown_and_never_an_empty_estate() {
        let status = empty_status();
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[]));
        i.runner_hosts = None;
        let out = regions(&i);
        let m = out
            .plant
            .iter()
            .find(|m| m.id == "runner:hosts")
            .expect("an unread registry is still a machine");
        assert_eq!(m.state, MachineState::Unknown);
        assert!(
            m.why.contains("could not be read"),
            "the why names the read that failed: {}",
            m.why
        );
    }

    /// The hosts the handler reads are DERIVED from the same role the
    /// map draws on, and a retired machine is not expected to answer
    /// (CLAUDE.md §9a: one definition, not two lists).
    #[test]
    fn the_runner_hosts_are_the_nodes_declaring_the_role_and_never_a_retired_one() {
        let node = |id: &str, roles: &[&str], retired: bool| crate::port::EstateNode {
            id: id.to_string(),
            label: format!("{id} label"),
            address: "10.0.0.1".to_string(),
            role: "forge".to_string(),
            roles: roles.iter().map(|r| r.to_string()).collect(),
            cpu: None,
            memory_gb: None,
            disk_gb: None,
            notes: None,
            retired,
            disks: vec![],
        };
        let nodes = [
            node("forge", &[OPS_RUNNER_ROLE, "cluster-operator"], false),
            node("w-1", &[], false),
            node("old", &[OPS_RUNNER_ROLE], true),
        ];
        assert_eq!(
            runner_hosts_of(&nodes),
            vec![RunnerHost {
                id: "forge".to_string(),
                label: "forge label".to_string()
            }]
        );
    }

    /// THE HOST RUNNERS ARE THE PLANT (decision 11). They serve every
    /// region, so they stand in none: receiving carries no host runner,
    /// and a failed one troubles no region — it blinks on the plant
    /// strip, where the review asked for it.
    #[test]
    fn the_host_runners_stand_in_the_plant_and_in_no_region() {
        let status = empty_status();
        let hosts = [host("forge")];
        let refused = [on_host(
            ops_request("converge", JobStatus::Closed, Some("refused"), None),
            "forge",
        )];
        let mut i = inputs(&status, &[], &[], &[], &[], Some(&[]), Some(&[]));
        i.runner_hosts = Some(&hosts);
        i.ops_requests = Some(&refused);
        let out = regions(&i);
        assert!(
            out.regions
                .iter()
                .all(|r| r.machines.iter().all(|m| !m.id.starts_with("runner:host"))),
            "no region carries a host runner"
        );
        assert_eq!(
            out.plant.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["runner:host:forge"]
        );
        assert_eq!(out.plant[0].state, MachineState::Failed);
        assert_eq!(by_name(&out, "receiving").state, RegionState::Clear);
        // The HUD's machine cell (design 00774ca8 decision 3) still
        // counts it — ONCE, under the plant, neither dropped with its
        // move out of receiving nor counted in a region as well.
        let cell = out.machines.as_ref().expect("the cell is answered");
        let in_regions: usize = out.regions.iter().map(|r| r.machines.len()).sum();
        assert_eq!(cell.total, in_regions + out.plant.len());
        let named: Vec<(&str, &str)> = cell
            .failed_or_unknown
            .iter()
            .filter(|m| m.id.starts_with("runner:host"))
            .map(|m| (m.region.as_str(), m.id.as_str()))
            .collect();
        assert_eq!(named, vec![("plant", "runner:host:forge")]);
    }
}
