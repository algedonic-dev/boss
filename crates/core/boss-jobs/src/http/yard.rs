//! `GET /api/yard/status` — the yard status read-model.
//!
//! "What is the yard doing, and why?" answered from the system of record
//! in one payload: in-flight trains and exactly where each sits (with the
//! block reason surfaced when one is stuck — the fact that used to live
//! buried in a step's metadata), the loading dock, the boarding predicate
//! rendered from the LIVE cadence rows, recent arrivals, and the cheap
//! stranded-green signal. The aggregation is [`crate::yard::build_status`],
//! pure and unit-tested; this handler is the adapter that reads the rows.
//!
//! WHY SERVER-SIDE. The `/api/cadence/*` and `/api/delivery/policy/*`
//! doors are operator-only (a browser session is neither guest nor
//! operator, so a client read gets 403). This process holds those
//! repositories already, so it reads them directly — no auth barrier, no
//! second round trip — and composes a browser-safe payload behind the
//! ordinary `job` read scope, exactly as `queue_age` and `stations_load`
//! do. The boarding predicate's numbers therefore come from the live
//! registry, never a constant baked into the page.
//!
//! THE FIRINGS ARE THE EXCEPTION (backlog d0058c92). The cadence rows
//! are configuration, but the board rules' last firings and the
//! conductor's heartbeat are a RECORD — when the track last boarded and
//! when the conductor last ran — that is not scoped by packet. They are
//! read only for a caller whose scope reads every packet ([`Firings`]),
//! the rule the IT map keeps for every such record; anyone narrower is
//! told they were withheld.

use super::regions::Lap;
use super::*;

use crate::yard;

// Gate-runs have a recency read and a separate held read. The car
// cross-reference below reads every scoped car, including closed ones.
use yard::GATE_RUN_WINDOW;
/// Keep closed trains from the last two weeks in the "recent" window —
/// "recently arrived/cancelled", the tail the surface shows beside the
/// in-flight trains.
const RECENT_TRAIN_DAYS: i64 = 14;

/// What a caller may ask of the status beyond the live yard.
#[derive(Deserialize)]
pub(super) struct YardStatusQuery {
    /// Carry every history row the supervision reading was judged from.
    /// Off by default (backlog e150d1aa): measured 2026-12-01 those rows
    /// were all but 31 KB of a 996 KB answer, and nothing that polls it
    /// reads one. They are the reconcile's evidence, kept whole for
    /// whoever asks.
    #[serde(default)]
    supervision_reads: bool,
}

pub(super) async fn yard_status<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Query(query): axum::extract::Query<YardStatusQuery>,
) -> Response {
    // The same job read gate the other lenses use: an unreadable caller
    // gets an empty yard, not a 403; a scoped one sees exactly their
    // slice. The registry reads (cadence, policy) are describing the
    // pipeline's configuration, not packet content, so they ride the
    // same gate rather than a second one.
    //
    // THE TRANSLATED SCOPE DECIDES (backlog d0058c92), not the policy's
    // own answer: a department grant held outside its department is a
    // predicate, not `Predicate::None`, and translates to an empty scope
    // — it read no packets here, but had the cadence record read in
    // beside them. `Predicate::None` translates to the same empty scope.
    let predicate = match state.policy.scope_of(&user, controls::READ_JOB).await {
        Ok(p) => p,
        Err(e) => {
            return e.into_response();
        }
    };
    let scope = JobScope::from_predicate(&user, &predicate);
    if matches!(scope, crate::port::JobScope::None) {
        return Json(empty_status()).into_response();
    }
    // THE FIRINGS ONLY FOR A CALLER WHO READS EVERY PACKET (backlog
    // d0058c92, from review b987dbc2). The board rule's last firing and
    // the conductor's heartbeat are the cadence record, which is not
    // scoped by packet: when the track last boarded and when the
    // conductor last ran, whoever's packets they moved. The IT map
    // withholds both below a full scope (the borders' machine firings,
    // 0964ba80); this read handed them to the same caller one door over.
    let whole = matches!(scope, crate::port::JobScope::All);
    let firings = if whole {
        Firings::Read
    } else {
        Firings::Withheld
    };
    let now = boss_clock_client::now_from(&state.clock).await;
    let YardRead {
        mut status,
        dock_reading,
        health,
        gate_runs_truncated,
        rules,
        cadence_reading,
        mut lap,
        ..
    } = match read_yard(&state, &user, scope, firings, now).await {
        Ok(read) => read,
        Err(resp) => return resp,
    };
    // The resident supervision, read HERE and not in `read_yard`: the map
    // and the mover share that pass and read none of it, and each paid
    // for these history pages on every tick (backlog e150d1aa).
    status.gate_queue_supervision = gate_supervision(
        &state,
        &rules,
        cadence_reading,
        firings,
        now,
        query.supervision_reads,
    )
    .await;
    lap.mark("supervision");
    // The held cars carry what their release rests on, judged by the
    // release door's own rule (backlog ed8e5c85).
    let status = with_release_decisions(&state, &user, status).await;
    lap.mark("release_decisions");
    lap.report_if_slow();
    let mut answer = with_read_scope(
        with_gate_run_window(
            with_dock_source(with_conductor(with_now(status, now), health), dock_reading),
            gate_runs_truncated,
        ),
        whole,
    );
    // WHERE THE SECONDS WENT, on the answer itself (backlog e150d1aa):
    // the read took 15-41 s on 2026-12-01 and its split was a guess,
    // because the only account was a log line on the map's pass.
    if let Some(obj) = answer.as_object_mut() {
        obj.insert("read_ms".to_string(), lap.phases_ms());
    }
    Json(answer).into_response()
}

/// The resident's latest supervision and its last qualified success, as
/// one value. Judged only from a cadence that was READ for a caller the
/// firings are not withheld from; anything less is `unknown`.
async fn gate_supervision<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    rules: &[crate::cadence::CadenceRuleRow],
    cadence_reading: yard::Reading,
    firings: Firings,
    now: chrono::DateTime<chrono::Utc>,
    reads: bool,
) -> serde_json::Value {
    let readable = cadence_reading == yard::Reading::Read && firings == Firings::Read;
    let Some(repo) = state.cadence.as_ref().filter(|_| readable) else {
        let mut unread = crate::gate_queue_observation::project(rules, &[], false, Some(now));
        unread["last_successful"] = serde_json::json!({"state":"unknown","reason":"cadence history is unreadable or withheld"});
        return unread;
    };
    let (latest, latest_readable) =
        crate::gate_queue_observation::latest(repo.as_ref(), rules).await;
    let mut supervision =
        crate::gate_queue_observation::project(rules, &latest, latest_readable, Some(now));
    let history = crate::gate_queue_observation::history(repo.as_ref(), rules, now, 50, 20).await;
    supervision["last_successful"] = if reads {
        history
    } else {
        crate::gate_queue_observation::without_rows(history)
    };
    supervision
}

/// Which slice of the record every lane above was read from, stated on
/// the payload (`yard::READ_SCOPE_KEY`; review ab677408 of car 7b37efdf).
/// `whole` is the SAME translated-scope decision that reads or withholds
/// the firings, so the two cannot disagree. A scoped caller's dock is
/// still `dock_source: station` — the row WAS read — and without this
/// marker its `held_cars` read as the yard's whole held pile to `boss
/// dispatch`'s urgent-first door, which judged the bound against a slice.
fn with_read_scope(mut v: serde_json::Value, whole: bool) -> serde_json::Value {
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            yard::READ_SCOPE_KEY.to_string(),
            serde_json::json!(if whole {
                yard::READ_SCOPE_ALL
            } else {
                yard::READ_SCOPE_SCOPED
            }),
        );
    }
    v
}

/// What one pass over the yard's rows read: the assembled status with
/// the readings that qualify it, and the rows themselves, so a second
/// read-model over the same pass — the regions map
/// (`http/regions.rs`, design 0524fc95) — is a function of the SAME
/// rows the status is, not a second set of queries free to disagree.
pub(super) struct YardRead {
    pub status: yard::YardStatus,
    pub dock_reading: yard::Reading,
    pub health: yard::ConductorHealth,
    pub gate_runs_truncated: bool,
    /// Open pr-trains with their steps — the train-gate wait
    /// (`regions::train_gate_unfiled`) is a fact on the job's metadata
    /// that the status does not carry.
    pub open_trains: Vec<(boss_core::job::Job, Vec<boss_core::job::Step>)>,
    /// The cadence rows this pass read and whether it read them, so the
    /// supervision reading is judged over the SAME rows the status is.
    pub rules: Vec<crate::cadence::CadenceRuleRow>,
    pub cadence_reading: yard::Reading,
    /// Where this pass's time went, read by read.
    pub lap: Lap,
}

/// Whether [`read_yard`] reads the cadence record's FIRINGS — the board
/// rules' last firings and the conductor's heartbeat — for its caller
/// (backlog d0058c92). An enum rather than a `bool` because the call
/// site reads as the fact it states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Firings {
    /// Read them: a caller whose scope reads every packet, and the map's
    /// own pass (see `regions::read_map_as`, which decides its own).
    Read,
    /// Do not read them: the record is not scoped by packet, and this
    /// caller's scope does not read every packet. The boarding block
    /// carries [`yard::Reading::Withheld`] and the conductor block
    /// [`yard::conductor_withheld`] — never a failure, never "never".
    Withheld,
}

/// The yard status handler's read sequence, as a function. Every read
/// that used to `return` a response returns it as `Err` here; the
/// posture of each read (fail the request, or degrade to an admitted
/// `None`) is unchanged and documented at each site.
pub(super) async fn read_yard<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: crate::port::JobScope,
    firings: Firings,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<YardRead, Response> {
    let mut lap = Lap::start();
    // TWO LANES SIDE BY SIDE (backlog aad6c5db): one after another these
    // reads were most of a 1.7 s answer on 2026-12-28. Only the held runs
    // need another read's answer, the cars', and those two are more than
    // half of the time, so one lane reads them and the other everything
    // that needs neither. A third lane would wait on the first and answer
    // no sooner. Each lane attaches the steps of the gate-runs it read:
    // done after both lanes, that was 0.2 to 1.1 s more on 2026-12-29.
    // Each lane has one statement out at a time, save the two
    // board firings, so a pass holds three of the pool's connections at
    // most, fewer than the four its caller's supervision reading takes.
    //
    // `join!` and not spawned tasks: a caller who goes away drops this
    // future and both lanes with it. And both are waited for: a read that
    // failed is answered in the order below, the one these reads always
    // had, never by whichever lane was first to fail.
    let (cars_lane, rest_lane) = tokio::join!(
        read_cars_and_held_runs(state, &scope),
        read_beside_the_cars(state, user, &scope, firings, now),
    );
    let RestLane {
        open_trains,
        closed_trains,
        dock_read,
        dock_reading,
        cadence:
            CadenceRead {
                rules,
                cadence_reading,
                last_firing,
                depth_firing,
                clock_firing,
                last_board_reading,
                policy,
                gate_bays,
            },
        gate_runs,
        gate_runs_truncated,
        arrived_trains,
        converges,
        lap: rest_lap,
    } = rest_lane?;
    let CarsLane {
        cars,
        car_branches,
        settled_car_branches,
        held_ids,
        held_runs,
        lap: cars_lap,
    } = cars_lane?;
    // The recency page first, so `held_greens`' first-seen-wins de-dup
    // keeps the order the page already had; a held run the page holds
    // already is not drawn twice.
    let mut gate_runs = gate_runs?;
    let mut seen: std::collections::HashSet<_> = gate_runs.iter().map(|(job, _)| job.id).collect();
    let held_runs = match held_runs {
        // Every one of them was read with its steps by the other lane, so
        // what failed is nothing this answer needs (backlog e9342314).
        Err(_) if held_ids.iter().all(|id| seen.contains(id)) => Vec::new(),
        read => read.map_err(steps_unread)?,
    };
    gate_runs.extend(held_runs.into_iter().filter(|(job, _)| seen.insert(job.id)));
    lap.take_lanes([cars_lap, rest_lap]);

    // The items the garage's reds were built for (backlog 730c3985): a
    // red whose item has closed is settled by that close and drawn apart
    // (`yard::garage_and_settled`). One batch read, and every row judged
    // with this caller's scope, since a by-id read is not scoped. A read
    // that fails settles nothing — every red stays rework, which is what
    // the garage said before it read items at all — and says so in the
    // log rather than hiding a red on a guess.
    let red_items = {
        let ids: Vec<boss_core::job::JobId> =
            yard::garage_item_ids(&gate_runs, &settled_car_branches)
                .iter()
                .filter_map(|id| uuid::Uuid::parse_str(id).ok())
                .map(boss_core::job::JobId::from_uuid)
                .collect();
        if ids.is_empty() {
            Vec::new()
        } else {
            match state.jobs.get_jobs(&ids).await {
                Ok(items) => items.into_iter().filter(|j| scope.admits(j)).collect(),
                Err(e) => {
                    tracing::warn!(error = %e, "yard: the garage reds' items could not be read");
                    Vec::new()
                }
            }
        }
    };
    lap.mark("red_items");

    let mut gate_acceptances = Vec::new();
    for (job, submission) in acceptances_read(&gate_runs) {
        if let Ok(Some(receipt)) = state
            .jobs
            .conditional_job_metadata_receipt(&job, &submission.submitted_by, submission.command)
            .await
        {
            gate_acceptances.push(receipt);
        }
    }
    lap.mark("acceptances");

    // Every read that can fail QUIETLY states whether it answered: the
    // dock from the `Option` `dock_cars` already returns, the cadence
    // rows from theirs, the firing from its own `Result`. The trains and
    // the gate-runs are not here because a train read failing returns
    // 500 rather than an empty board (above) — the posture this seam
    // exists to extend to the rest.
    let mut status = yard::build_status_for(
        yard::YardInputs {
            open_trains: &open_trains,
            closed_trains: &closed_trains,
            dock_cars: dock_read
                .as_ref()
                .map_or(&[], |dock| dock.members.as_slice()),
            rules: &rules,
            board_firings: yard::BoardFirings {
                depth: depth_firing.as_ref(),
                clock: clock_firing.as_ref(),
            },
            policy: policy.as_ref(),
            gate_bays,
            gate_runs: &gate_runs,
            gate_acceptances: &gate_acceptances,
            car_branches: &car_branches,
            settled_car_branches: &settled_car_branches,
            red_items: &red_items,
            arrived_trains: &arrived_trains,
            now: Some(now),
            cars: &cars,
            converges: &converges,
        },
        dock_reading,
        yard::BoardingReadings {
            cadence: cadence_reading,
            last_board: last_board_reading,
        },
    );
    if let Some(dock) = dock_read {
        status.release_phase = dock.release_phase;
    }
    lap.mark("build");
    // The VERB the heartbeat rule runs (`reconcile`), read from its row.
    // This used to pass the rule's NAME, so `last_verb` said
    // `train-reconcile` — a label that was not the fact it named.
    let heartbeat_rule = rules.iter().find(|r| r.name == HEARTBEAT_RULE);
    let heartbeat_minutes = heartbeat_rule.and_then(|r| r.every_minutes).map(i64::from);
    let health = match firings {
        Firings::Read => yard::conductor_health(
            last_firing.as_ref().map(|f| f.fired_at),
            heartbeat_rule.map(|r| r.verb.as_str()),
            last_firing.as_ref().and_then(|f| f.rc),
            heartbeat_minutes,
            Some(now),
        ),
        Firings::Withheld => yard::conductor_withheld(heartbeat_minutes),
    };
    Ok(YardRead {
        status,
        dock_reading,
        health,
        gate_runs_truncated,
        open_trains,
        rules,
        cadence_reading,
        lap,
    })
}

/// The conductor's heartbeat rule, whose last firing is its liveness.
const HEARTBEAT_RULE: &str = "train-reconcile";

fn gate_run(scope: &crate::port::JobScope, metadata_has: Option<&str>) -> JobFilter {
    JobFilter {
        kind: Some("gate-run".to_string()),
        metadata_has: metadata_has.map(str::to_string),
        scope: scope.clone(),
        ..Default::default()
    }
}

/// A failed steps read FAILS the request, as it does for the trains and for
/// the same reason: a gate-run's steps ARE its verdict. Read as empty, a
/// green run had no green, and its stranded car fell out of the stranded
/// lane with a 200 (backlog f6c97006).
fn steps_unread(e: crate::JobsError) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("yard: gate-run step batch could not be read: {e}"),
    )
        .into_response()
}

/// What [`read_yard`]'s first lane read: the cars, and the held runs that
/// are asked for by the cars' branches.
struct CarsLane {
    cars: Vec<Job>,
    car_branches: Vec<String>,
    settled_car_branches: Vec<String>,
    /// Every held run found, whether or not its steps were read.
    held_ids: Vec<boss_core::job::JobId>,
    /// With their steps, and handed on unjudged: a failed read of the other
    /// lane's gate-runs is answered before this one.
    held_runs: Result<Vec<(Job, Vec<Step>)>, crate::JobsError>,
    lap: Lap,
}

async fn read_cars_and_held_runs<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    scope: &crate::port::JobScope,
) -> Result<CarsLane, Response> {
    let mut lap = Lap::start();
    // Every scoped car, including closed ones: absence from this set
    // means a gate never became a car, not that its car fell out of a
    // recency window. The former 400-row read called nine merged cars
    // stranded once their rows aged past it (d59c4a37). A failed page
    // cannot prove absence, so it refuses the request like train reads.
    // The dock's membership still comes from its station queue below.
    // Of each car's metadata it asks for the three keys the yard reads
    // (backlog aad6c5db): whole, these were 136 MB on 2026-12-27.
    let cars = {
        let filter = JobFilter {
            kind: Some("ship-a-change".to_string()),
            scope: scope.clone(),
            ..Default::default()
        };
        crate::list_every::list_every_keeping(
            state.jobs.as_ref(),
            &filter,
            Some(&yard::CAR_KEYS),
            yard::CARS_AT_ONCE,
        )
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())?
    };
    let branch_of = |c: &Job| {
        c.metadata
            .get("branch")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let car_branches: Vec<String> = cars.iter().filter_map(branch_of).collect();
    // Branches no car awaits: a closed car's own, and every name a car
    // was re-railed off (its `rerail_origins`). The garage and limbo drop
    // these: work that settled or moved is not work awaiting rework, and
    // its last gate-run under that branch name stays red forever. Derived
    // from the read we already did rather than a second query.
    let settled_car_branches: Vec<String> = yard::settled_car_branches(&cars);
    lap.mark("cars");

    // EVERY held run, through the one paged-read door, and a page that
    // fails fails the yard (backlog 4e918604). This read used to turn at
    // most five pages of 400 and then warn and go on with what it held:
    // measured 2026-10-19, 2214 held runs on record, the warning fired
    // once per map read, and every region, border and the mover judged
    // held runs from 2000 of them — and a failed page was a `break` that
    // answered 200 from the rows already read. A read that cannot finish
    // is not an empty one. Reading all of it costs fewer queries than
    // the five 400-row pages did (three of 1000 for 2358 holds on
    // 2026-10-20); the set's growth is the retire door's to bound
    // (1fb357f4), not a cap's to hide.
    //
    // It asks for the runs still owed, not for the whole history (backlog
    // aad6c5db). Every run ever gated on hold keeps the key, so on
    // 2026-12-27 this was six pages, 5909 rows of about 17 KB, to keep 182.
    // The query leaves out only what a row settles by itself
    // (`yard::unawaited_on_its_row`), and the two whole rules below still
    // judge every row it returns, so the kept set is the one they name.
    //
    // A TRAIN's own gate-run carries a hold too (128b5496) and is excluded
    // from every lane this set feeds, so its steps are not fetched: measured
    // 2026-09-15, 43 of the 44 held runs on record were train gates. Nor are
    // those of a run whose car settled (`yard::awaits_nothing`).
    let claimed = car_branches.iter().map(String::as_str).collect();
    let settled = settled_car_branches.iter().map(String::as_str).collect();
    let held = JobFilter {
        unawaited_gate_runs: Some(yard::spent_branches(&claimed, &settled)),
        ..gate_run(scope, Some("hold"))
    };
    let mut held_runs = crate::list_every::list_every(state.jobs.as_ref(), &held, MAX_LIMIT)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("yard: the held gate-run read could not finish: {e}"),
            )
                .into_response()
        })?;
    held_runs.retain(|j| {
        !crate::stranded::is_train_gate(&j.metadata) && !yard::awaits_nothing(j, &claimed, &settled)
    });
    lap.mark("held_runs");
    let held_ids = held_runs.iter().map(|run| run.id).collect();
    let held_runs = rows_with_steps(state.jobs.as_ref(), held_runs).await;
    lap.mark("held_run_steps");
    Ok(CarsLane {
        cars,
        car_branches,
        settled_car_branches,
        held_ids,
        held_runs,
        lap,
    })
}

/// What [`read_yard`]'s other lane read: everything that needs no car.
struct RestLane {
    open_trains: Vec<(Job, Vec<Step>)>,
    closed_trains: Vec<(Job, Vec<Step>)>,
    dock_read: Option<DockRead>,
    dock_reading: yard::Reading,
    cadence: CadenceRead,
    /// The recent runs, then the open ones, each once and with its steps.
    /// Handed on unjudged: a failed read of the cars or of the held runs
    /// is answered before this one.
    gate_runs: Result<Vec<(Job, Vec<Step>)>, Response>,
    gate_runs_truncated: bool,
    arrived_trains: Vec<Job>,
    converges: Vec<(Job, Vec<Step>)>,
    lap: Lap,
}

/// Fails only on the trains, the first read whose failure is answered.
async fn read_beside_the_cars<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &crate::port::JobScope,
    firings: Firings,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<RestLane, Response> {
    let mut lap = Lap::start();
    // Trains: two reads, because one cannot hold both. The in-flight
    // trains are read whole — `status=open`, a handful at most — and the
    // recent tail through the retention window. They used to be ONE
    // "open OR closed since" read, cut at TRAIN_WINDOW and ordered by
    // `opened_on`, a DATE: on 2026-09-07 the yard opened 82 trains in a
    // day, the window sliced that same-day tie wherever Postgres chose,
    // the one open train fell out, and the board drew `trains: []` while
    // `/api/jobs?kind=pr-train&status=open` showed it. A day of arrivals
    // is the tail's problem now, never the open list's (pinned by
    // `a_day_of_arrivals_does_not_push_the_open_train_off_the_board`).
    let pr_train = |status, closed_since| JobFilter {
        kind: Some("pr-train".to_string()),
        status,
        closed_since,
        scope: scope.clone(),
        ..Default::default()
    };
    let in_flight = pr_train(Some(JobStatus::Open), None);
    let recent = pr_train(
        None,
        Some((now - chrono::Duration::days(RECENT_TRAIN_DAYS)).date_naive()),
    );
    // "Read whole" is the paged read to the total, not one page of it:
    // until 5d96c12d this was `list_jobs(&in_flight, TRAIN_WINDOW, 0)`
    // with the total dropped, so past TRAIN_WINDOW open trains the rest
    // left `trains` with nothing saying the population was cut (pinned
    // by `every_open_train_is_on_the_board_past_one_window`). A failed
    // page still fails the request, as the single read did.
    let open_rows = match crate::list_every::list_every(state.jobs.as_ref(), &in_flight, MAX_LIMIT)
        .await
    {
        Ok(rows) => rows,
        Err(e) => return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
    };
    let recent_rows = match state.jobs.list_jobs(&recent, yard::TRAIN_WINDOW, 0).await {
        Ok((rows, _)) => rows,
        Err(e) => return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
    };

    // Attach each train's steps — the phase and the block reason are facts
    // about the steps, so a status without them could only list. The
    // windowed read keeps live trains too (that is the window's contract);
    // the open read owns those, so only its terminal rows become the
    // recent list — `opened_on desc` from the adapter is already the
    // order that list wants.
    //
    // A failed steps read FAILS the request, like the two train reads
    // above it. `unwrap_or_default()` made it a train with no steps
    // instead: no phase, no block reason, and — because `holds_the_track`
    // is a fact about the steps — not holding the track, so a read
    // failure reported the track CLEAR (31783deb). The steps are not a
    // garnish on a train row; they are what the row means.
    let recent_rows: Vec<_> = recent_rows
        .into_iter()
        .filter(|j| j.status != JobStatus::Open)
        .collect();
    // The selected recent tail can hold sixty trains (d9b39685). Attach
    // their steps in one storage read, preserving both lists' own order;
    // more round trips must not be the price of retaining every phase.
    let ids: Vec<_> = open_rows.iter().chain(&recent_rows).map(|j| j.id).collect();
    let mut occurrences = std::collections::HashMap::<_, usize>::new();
    for id in &ids {
        *occurrences.entry(*id).or_default() += 1;
    }
    let steps = if ids.is_empty() {
        Vec::new()
    } else {
        match state.jobs.list_steps_for_jobs(&ids).await {
            Ok(steps) => steps,
            Err(e) => {
                return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response());
            }
        }
    };
    let mut by_train = std::collections::HashMap::<_, Vec<_>>::new();
    for step in steps {
        by_train.entry(step.job_id).or_default().push(step);
    }
    // A train may close between the separate lists and occur in both.
    // Clone only repeated associations; the last use owns the original.
    let mut attach = |job: boss_core::job::Job| {
        let repeated = occurrences.get_mut(&job.id).is_some_and(|left| {
            *left -= 1;
            *left > 0
        });
        let steps = if repeated {
            by_train.get(&job.id).cloned().unwrap_or_default()
        } else {
            by_train.remove(&job.id).unwrap_or_default()
        };
        (job, steps)
    };
    let open_trains: Vec<_> = open_rows.into_iter().map(&mut attach).collect();
    let closed_trains: Vec<_> = recent_rows.into_iter().map(attach).collect();
    lap.mark("trains");

    // The dock, via the station registry — the one authoritative path,
    // the same one the departure board uses. `None` when the row cannot
    // be read: the dock is then UNREAD, which the payload says rather
    // than drawing an empty lane (see [`dock_cars`]).
    let dock_read = dock_cars(state, scope.clone(), user).await;
    // Derived ONCE, because two consumers answer with it: the boarding
    // block's depth, verdict and sentences, and `dock_source` beside the
    // dock lane. They were two reads of this same `Option` — honest, but
    // free to drift, and the two halves landed hours apart precisely
    // because each lived in the file the other change held (backlog
    // 2cb91534). One value cannot disagree with itself (CLAUDE.md §9a).
    let dock_reading = yard::Reading::of(&dock_read);
    lap.mark("dock");
    let cadence = read_cadence(state, firings).await;
    lap.mark("cadence");

    // The stranded cross-ref: recent gate-runs (open and closed), each
    // with its steps so the green verdict can be read.
    //
    // TWO READS, because one cannot hold both. The recency read is the
    // newest GATE_RUN_WINDOW runs — the slots, the garage, limbo and the
    // stranded lane are about what gated lately. A HELD green is not: it
    // is the one state that exists to be SEEN until a person releases
    // it, and it stays exactly as long as the hold does. On 2026-09-15
    // the dev-pod car (gate-run 3164b0d5, green on `--hold` since 17:56Z
    // the day before) had 80 gate-runs open behind it, fell out of the
    // window, and the lane said none held (backlog 2fa96d34). A limit is
    // not a filter: the held read narrows on the hold itself
    // (`metadata_has = "hold"`, the `metadata ? $n` shape) and is merged
    // in by id, so a held green is named whatever gated after it. The
    // `total` of the recency read rides the payload as
    // `gate_runs_truncated`, so the page can say the recency lanes were
    // cut rather than let an empty stranded lane read as a fact.
    let (recent_runs, gate_runs_total) = state
        .jobs
        .list_jobs(&gate_run(scope, None), GATE_RUN_WINDOW, 0)
        .await
        .unwrap_or_default();
    let gate_runs_truncated = gate_runs_total > GATE_RUN_WINDOW;
    // Resident requests do not expire with a client heartbeat or recency window.
    let open_runs = crate::list_every::list_every(
        state.jobs.as_ref(),
        &JobFilter {
            status: Some(JobStatus::Open),
            ..gate_run(scope, None)
        },
        MAX_LIMIT,
    )
    .await;
    lap.mark("gate_run_lists");
    let gate_runs = match open_runs {
        Ok(open_runs) => {
            let mut seen = std::collections::HashSet::new();
            let rows = recent_runs
                .into_iter()
                .chain(open_runs)
                .filter(|job| seen.insert(job.id))
                .collect();
            rows_with_steps(state.jobs.as_ref(), rows)
                .await
                .map_err(steps_unread)
        }
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
    };
    lap.mark("gate_run_steps");
    // The arrived population the in-flight ETA is measured against — a
    // read of its OWN, narrowed in SQL on `metadata.outcome`.
    //
    // WHY IT CANNOT REUSE `closed_trains`. A board the consist check
    // refuses still opens a pr-train Job and cancels it, so the recent
    // tail is almost entirely zero-length cancellations: measured
    // 2026-09-10, 696 of 1,014 pr-trains are `cancelled`, and of the 40
    // most recent exactly ONE had arrived. Reaching 10 measurable
    // arrivals from the newest end takes a window 583 trains deep, so no
    // recency window a page can afford holds enough of them — the filter
    // has to be in the query, which is the same lesson `closed_since`
    // carries in its own doc comment on `JobFilter`. No steps are
    // fetched: every timing the estimate needs is in the Job's metadata,
    // so this costs one list read and no N+1.
    let arrived_trains = {
        let filter = JobFilter {
            kind: Some("pr-train".to_string()),
            metadata_contains: Some(serde_json::json!({ "outcome": "arrived" })),
            scope: scope.clone(),
            ..Default::default()
        };
        state
            .jobs
            .list_jobs(&filter, yard::TRAIN_WINDOW, 0)
            .await
            .map(|(rows, _)| rows)
            .unwrap_or_default()
    };

    // The converge packets each siding's landing is read from (design
    // c6bd173e, car 3; `crate::landing`): the newest CONVERGE_WINDOW of
    // the cluster converge and of each host converge, WITH their steps
    // — the evidence (`build_head`, `unchanged`, `converge_sha`) is on
    // the `run` step, which is why the web's converge card fetches these
    // packets with steps too. A read that fails leaves the window empty,
    // and every row it would have decided says `unread` rather than
    // "converging" (a limit is not a filter, and an empty read is not a
    // reading of "not yet"). See [`converge_window`] for why the window
    // is read whole or not at all.
    let converges = converge_window(state, scope).await.unwrap_or_default();
    lap.mark("arrived_and_converges");
    Ok(RestLane {
        open_trains,
        closed_trains,
        dock_read,
        dock_reading,
        cadence,
        gate_runs,
        gate_runs_truncated,
        arrived_trains,
        converges,
        lap,
    })
}

/// The cadence rows, their firings, the delivery policy and the gate bays.
struct CadenceRead {
    rules: Vec<crate::cadence::CadenceRuleRow>,
    cadence_reading: yard::Reading,
    last_firing: Option<crate::cadence::LastFiring>,
    depth_firing: Option<crate::cadence::LastFiring>,
    clock_firing: Option<crate::cadence::LastFiring>,
    last_board_reading: yard::Reading,
    policy: Option<crate::delivery::DeliveryPolicyRow>,
    gate_bays: Option<i32>,
}

async fn read_cadence<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    firings: Firings,
) -> CadenceRead {
    // The cadence rows and the delivery policy — read straight from the
    // repositories this process holds. A read failure degrades to
    // "unknown cadence / no policy" rather than failing the whole yard:
    // the trains and the dock are the thing the operator came for, and a
    // cadence blip must not black out the board.
    //
    // `None` is "could not be read" — the read failed, or no cadence
    // repository is wired at all, exactly the two cases the dock's
    // `None` already covers. The rows then degrade to an empty list for
    // everything that walks them, and the READING rides beside them so
    // the payload says "unknown cadence" rather than the "No boarding
    // cadence is configured" it used to say here (31783deb). The
    // reading is derived from this same `Option`, never written by hand
    // beside it (CLAUDE.md §9a).
    let rules_read = match state.cadence.as_ref() {
        Some(repo) => repo.active_rules().await.ok(),
        None => None,
    };
    let cadence_reading = yard::Reading::of(&rules_read);
    let rules = rules_read.unwrap_or_default();
    // The conductor's liveness, from the record IT writes. The reconcile
    // rule is the heartbeat: it is the pass that keeps every train's
    // truth current, so its last firing is what "have we heard from the
    // conductor" means. Read straight from the repository this process
    // holds, like the rules and the policy above — and degraded to
    // "unknown" on any failure, never to "fine".
    //
    // Not READ at all for a caller the firings are withheld from
    // ([`Firings::Withheld`]) — so nothing derived from it can reach that
    // caller either, `silent_for_minutes` (the instant, beside `now`)
    // among them.
    let last_firing = match (state.cadence.as_ref(), firings) {
        (Some(repo), Firings::Read) => repo.last_firing(HEARTBEAT_RULE).await.ok().flatten(),
        _ => None,
    };
    // The board rules' last firings — the depth rule's, which the
    // cooldown hold is read from, and the clock rule's, so the last board
    // is the newest of ANY rule that departs a train. Read the way the
    // conductor reads them, one `last_firing(&rule.name)` per row; each
    // rule is found by SHAPE (`min_dock_depth`, `at_times` + a departing
    // verb), the same way the predicate finds its threshold and its
    // windows, so a renamed row moves both together. Until 43fb424f only
    // the depth rule was read, and a clock-window board never appeared
    // in `last_board_at` — two trains 16 min apart under a stated 45.
    //
    // Three outcomes, not two: a firing, no firing (the rule has never
    // boarded, or there is no such rule — an ANSWER), and a read that did
    // not answer. `.ok()` collapsed the third into the second, and the
    // three nulls that follow from it — `last_board_at`,
    // `cooldown_remaining_minutes`, `held_because` — read together as "no
    // cooldown in force, boards on the next tick", which is the
    // permissive answer (31783deb). One reading covers both rows: they
    // are one table on one connection, and a cooldown stated beside an
    // unknown last board would be half an answer wearing a whole one's
    // shape.
    //
    // Withheld from a caller whose scope does not read every packet
    // (backlog d0058c92): neither firing is read, so the last board, the
    // cooldown's minutes and the board's refusal line — each a function
    // of a firing — are not derivable for it, and the block says
    // WITHHELD where they would stand. Only when the rows were read:
    // with them unread there is no rule to withhold a firing of, and the
    // cadence reading already says so.
    let (depth_firing, clock_firing, last_board_reading) = match state.cadence.as_ref() {
        Some(_) if cadence_reading == yard::Reading::Read && firings == Firings::Withheld => {
            (None, None, yard::Reading::Withheld)
        }
        Some(repo) if cadence_reading == yard::Reading::Read => {
            let (depth, clock) = tokio::join!(
                firing_of(repo.as_ref(), yard::depth_rule(&rules)),
                firing_of(repo.as_ref(), yard::clock_rule(&rules)),
            );
            match (depth, clock) {
                (Ok(depth), Ok(clock)) => (depth, clock, yard::Reading::Read),
                _ => (None, None, yard::Reading::Unread),
            }
        }
        // With the rows unread there is nothing to read a firing under,
        // and the cadence reading is exactly the fact that says so.
        _ => (None, None, cadence_reading),
    };
    let policy = match state.delivery.as_ref() {
        Some(repo) => repo.active_policy("train-conductor").await.ok().flatten(),
        None => None,
    };
    // The gate capacity: the `gates` equipment station's bays (item
    // 0a78f8f8). Unread, the yard draws the compiled fallback — the
    // bound `boss gate` obeys against the same dark registry.
    let gate_bays = match state.stations.as_ref() {
        Some(reg) => reg
            .get_active(crate::stations::GATES_STATION)
            .await
            .ok()
            .and_then(|row| row.bays),
        None => None,
    };
    CadenceRead {
        rules,
        cadence_reading,
        last_firing,
        depth_firing,
        clock_firing,
        last_board_reading,
        policy,
        gate_bays,
    }
}

/// The gate-runs whose acceptance receipt this pass reads: the OPEN ones
/// carrying a readable submission. The line for a bay is the receipts'
/// one reader (`yard::gates_with_acceptances`, whose queue is open runs
/// with no verdict), and each is a storage read of its own. Until backlog
/// e150d1aa it was every run in hand: measured 2026-12-01, 1331 of the
/// 2768 non-train held runs carry a submission, so one status read asked
/// for 1331 receipts in turn to place a line of two.
fn acceptances_read(
    gate_runs: &[(boss_core::job::Job, Vec<boss_core::job::Step>)],
) -> Vec<(boss_core::job::JobId, crate::gate_reservation::Submission)> {
    gate_runs
        .iter()
        .filter(|(job, _)| job.status == JobStatus::Open)
        .filter_map(|(job, _)| {
            crate::gate_reservation::submission(&job.metadata)
                .ok()
                .flatten()
                .map(|submission| (job.id, submission))
        })
        .collect()
}

/// Whether the recency lanes were cut, stated on the payload beside the
/// window they read: `gate_runs_truncated` is "the record holds more
/// gate-runs than `gate_run_window`", so the page can say "the slots,
/// garage, limbo and stranded lanes read the newest N runs; held greens
/// are read from the record" instead of letting an empty lane read as a
/// fact about everything. Injected the way [`with_dock_source`] is, so
/// the marker composes without widening [`yard::build_status`].
fn with_gate_run_window(mut v: serde_json::Value, truncated: bool) -> serde_json::Value {
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            "gate_runs_truncated".to_string(),
            serde_json::json!(truncated),
        );
        obj.insert(
            "gate_run_window".to_string(),
            serde_json::json!(GATE_RUN_WINDOW),
        );
    }
    v
}

/// The converge packets the sidings lane judges landings on, WITH their
/// steps — or `None` when any read of them failed, which the caller
/// hands on as an empty window and every row it would decide reads
/// `unread`.
///
/// WHOLE OR NOT AT ALL (backlog f6c97006). A converge's evidence is on
/// its `run` step, so the steps read is the reading. It used to answer
/// `unwrap_or_default()`: a landed converge read as a packet with no
/// run, inside a window that reaches the merge — so the row said
/// "converging", a confident not-yet in place of an unread. Dropping
/// only the one packet, or only its kind, is no better: the infra row
/// judges every host the window shows, and a host missing from it is
/// the estate observer's finding, not a failed read, so the remaining
/// hosts would land the car without it. A list read that fails is the
/// same case and is answered the same way.
async fn converge_window<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    scope: &crate::port::JobScope,
) -> Option<Vec<(boss_core::job::Job, Vec<boss_core::job::Step>)>> {
    let mut selected = Vec::new();
    for kind in
        std::iter::once(crate::landing::CLUSTER_CONVERGE).chain(crate::landing::HOST_CONVERGES)
    {
        let filter = JobFilter {
            kind: Some(kind.to_string()),
            scope: scope.clone(),
            ..Default::default()
        };
        let (rows, _) = state
            .jobs
            .list_jobs(&filter, crate::landing::CONVERGE_WINDOW, 0)
            .await
            .ok()?;
        selected.extend(rows);
    }
    // One failure still withholds the entire multi-host window. A partial
    // successful host list must never read as complete converge evidence.
    rows_with_steps(state.jobs.as_ref(), selected).await.ok()
}

/// Attach all original ordered steps to an already selected population.
/// Selection, scope and page bounds belong to the callers; the batch port
/// only replaces their per-packet storage round trips (d9b39685).
pub(super) async fn rows_with_steps<R: JobsRepository>(
    jobs: &R,
    rows: Vec<boss_core::job::Job>,
) -> Result<Vec<(boss_core::job::Job, Vec<boss_core::job::Step>)>, crate::JobsError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = rows.iter().map(|job| job.id).collect();
    let mut by_job = std::collections::HashMap::<_, Vec<_>>::new();
    for step in jobs.list_steps_for_jobs(&ids).await? {
        by_job.entry(step.job_id).or_default().push(step);
    }
    Ok(rows
        .into_iter()
        .map(|job| {
            let steps = by_job.remove(&job.id).unwrap_or_default();
            (job, steps)
        })
        .collect())
}

/// One board rule's newest firing, by the read the conductor makes
/// (`last_firing(&rule.name)`). `Ok(None)` both for no such rule and for
/// a rule that has never fired — each an ANSWER; `Err` only when the read
/// did not answer, which the caller turns into [`yard::Reading::Unread`].
async fn firing_of(
    repo: &dyn crate::cadence::CadenceRepository,
    rule: Option<&crate::cadence::CadenceRuleRow>,
) -> Result<Option<crate::cadence::LastFiring>, crate::cadence::CadenceError> {
    match rule {
        Some(rule) => repo.last_firing(&rule.name).await,
        None => Ok(None),
    }
}

#[derive(Default)]
struct DockRead {
    members: Vec<(boss_core::job::Job, Vec<boss_core::job::Step>)>,
    release_phase: Vec<yard::DockReleaseRow>,
}

/// The cars standing ON the dock, with their steps, read from the
/// `loading-dock` station row — the ONE place the dock's membership rule
/// lives. The steps ride along because the HOLD — the fact that decides
/// whether a car can board — is written on the review step, so
/// [`yard::dock_lanes`] cannot split the dock without them; the station
/// read fetches them already, to evaluate the predicate.
///
/// Membership asks [`yard::on_the_dock`], which is the row's predicate
/// with the HOLD disregarded — a held car is on the dock and must be
/// listed there, even once the row stops admitting it for boarding.
///
/// `None` when the row cannot be read — no station registry wired (the
/// in-memory spike path), or the read failed. This used to hand-roll the
/// predicate instead and return the cars it matched, which made it the
/// THIRD copy of a rule the row defines (backlog 52fed017, after the
/// client's in c0708d66) and, worse, answered where it should have
/// erred: the hand-rolled rule carried no review-step term, so an
/// unreadable dock came back populated under a LAXER rule — or empty,
/// and "empty" is a claim an operator reads as a fact.
async fn dock_cars<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    scope: crate::port::JobScope,
    user: &boss_policy_client::User,
) -> Option<DockRead> {
    if let Some(reg) = state.stations.as_ref()
        && let Ok(row) = reg.get_active("loading-dock").await
        && let Some(spec) = row.bind_self(self_id(user))
    {
        let filter = JobFilter {
            kind: spec.predicate.kind.clone(),
            status: Some(JobStatus::Open),
            scope,
            ..Default::default()
        };
        // Every open car of the kind, never one page: the dock is a
        // station read like the two in stations.rs, and dropped its
        // total the same way (backlog f71d1e81).
        if let Ok(jobs) =
            crate::list_every::list_every(state.jobs.as_ref(), &filter, MAX_LIMIT).await
        {
            let mut dock = DockRead::default();
            for (job, steps) in rows_with_steps(state.jobs.as_ref(), jobs).await.ok()? {
                // A failed steps read makes the dock UNREAD, which is
                // what this `Option` is for. Defaulted to no steps it
                // made a HELD car look unheld — boardable — which is the
                // permissive answer and the one lane this read exists to
                // get right.
                if let Some(row) = yard::dock_release_row_for(&spec.predicate, &job, &steps) {
                    dock.release_phase.push(row);
                }
                if yard::on_the_dock(&spec.predicate, &job, &steps) {
                    dock.members.push((job, steps));
                }
            }
            return Some(dock);
        }
    }
    None
}

/// Where the dock's rows came from, stated on the payload: the station
/// row served (`station`), or it could not be read (`unavailable`).
/// Injected beside the read-model the way [`with_conductor`] is, so the
/// marker composes without widening [`yard::build_status`].
///
/// The same two cases the web lens settled on when its own copy of the
/// predicate was deleted (c0708d66). There is no third case: a dock read
/// from the row is a reading, and anything else is an admission — never
/// an empty lane that reads as a fact.
///
/// Takes the [`yard::Reading`] the boarding block is built from, not a
/// `bool` of its own: this marker and that block are two renderings of
/// one fact, and a `bool` here let the caller derive it twice (backlog
/// 2cb91534). Matching exhaustively also makes a third `Reading` variant
/// a compile error here rather than a silent `unavailable`.
fn with_dock_source(mut v: serde_json::Value, reading: yard::Reading) -> serde_json::Value {
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            "dock_source".to_string(),
            serde_json::json!(match reading {
                yard::Reading::Read => "station",
                yard::Reading::Unread => "unavailable",
                yard::Reading::Withheld => "withheld",
            }),
        );
    }
    v
}

/// The status with the clock instant attached — the same `now` field
/// `queue-age` returns, so a client renders elapsed times against the
/// server's clock rather than its own.
/// The conductor's liveness, attached to the payload. Injected here
/// rather than threaded through `build_status` so it composes with the
/// read-model instead of widening it — the same shape `with_now` uses.
fn with_conductor(mut v: serde_json::Value, health: yard::ConductorHealth) -> serde_json::Value {
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            "conductor".to_string(),
            serde_json::to_value(health).unwrap_or_else(|_| serde_json::json!({})),
        );
    }
    v
}

fn with_now(status: yard::YardStatus, now: chrono::DateTime<chrono::Utc>) -> serde_json::Value {
    let mut v = serde_json::to_value(status).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert("now".to_string(), serde_json::json!(now));
    }
    v
}

/// The empty yard a denied caller gets — well-formed, so the page renders
/// "nothing to show" rather than an error or a false-empty.
fn empty_status() -> serde_json::Value {
    let status = yard::build_status(yard::YardInputs::default());
    serde_json::to_value(status).unwrap_or_else(|_| serde_json::json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conditional_metadata::{Command, Expected};
    use crate::gate_reservation::{LaunchIntent, SUBMISSION, Submission};
    use serde_json::{Value, json};

    fn submitted(status: JobStatus) -> boss_core::job::Job {
        let mut row = boss_core::job::Job::new(
            "gate-run",
            boss_core::job::Subject::new("custom", "fixture"),
            "A gate",
            "agent-test",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
        );
        row.status = status;
        row.metadata = json!({"branch":"feat/a","sha":"0123456789abcdef0123456789abcdef01234567"});
        let command = uuid::Uuid::new_v4();
        let source = Submission {
            contract_version: 1,
            command,
            submitted_by: "agent-test".into(),
            supervisor: "automation:train-conductor".into(),
            intent: LaunchIntent {
                contract_version: 1,
                packet: row.id.to_string(),
                namespace: "fixture".into(),
                name: "fixture".into(),
                head: "0123456789abcdef0123456789abcdef01234567".into(),
                mode: "full".into(),
                transition_generation: None,
                file_id: "request".into(),
                sha256: "a".repeat(64),
                size_bytes: 1,
            },
            source: row.metadata.as_object().unwrap().clone(),
        };
        Command {
            contract_version: 2,
            idempotency_key: command,
            expected: std::collections::BTreeMap::from([(
                SUBMISSION.into(),
                Expected {
                    present: false,
                    value: Value::Null,
                },
            )]),
            patch: serde_json::Map::from_iter([(
                SUBMISSION.into(),
                serde_json::to_value(source).unwrap(),
            )]),
            immutable_keys: vec![SUBMISSION.into()],
            expected_step: None,
            guarded_keys: vec![],
        }
        .apply(&row)
        .unwrap()
    }

    /// A receipt is one storage read, and the line for a bay is made of
    /// open runs (backlog e150d1aa: 1331 settled runs were asked for).
    #[test]
    fn only_an_open_run_with_a_submission_has_its_receipt_read() {
        let open = submitted(JobStatus::Open);
        let mut legacy = submitted(JobStatus::Open);
        legacy.metadata = json!({"branch":"feat/b","queued_at":"2026-12-01T00:00:00Z"});
        let runs = [
            (submitted(JobStatus::Closed), vec![]),
            (open.clone(), vec![]),
            (submitted(JobStatus::Cancelled), vec![]),
            (legacy, vec![]),
        ];
        let read: Vec<_> = acceptances_read(&runs)
            .into_iter()
            .map(|(id, submission)| (id, submission.submitted_by))
            .collect();
        assert_eq!(read, [(open.id, "agent-test".to_string())]);
    }
}
