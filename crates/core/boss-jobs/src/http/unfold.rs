//! `POST /api/jobs/{id}/unfold` — undo a car's fold into its carrier, on
//! the record, leaving the car at the dock STILL HELD (backlog 6e6ab9ac,
//! design 2f75d67d Q1: "`boss car fold <car> --undo` (also a yard
//! control)"). This is the ONE door. The undo was two judged writes the
//! CLI sent itself, so a web control had nothing to call.
//!
//! Body: `{why, folded_into}`, both required — the reason, and the full id
//! of the carrier the asker read the car folded into. Answers 200 with
//! `{car, branch, carrier, unfolded, claim, hold}`; 409 with the refusal
//! as plain text; 422 for a body that is not one; 401 for an unnamed
//! caller; and the merge door's own answer when it refuses a write.
//!
//! WHO MAY. As the release door: a named caller, the packet read scope on
//! both cars, the merge door's `(Update, step)` gate on each write, and
//! the same judgement of the actor ([`crate::car_release::may_unfold_as`]).
//! The run that BUILT the car is not refused, as it is there: an undo
//! lifts no hold, and that run still cannot release the car.
//!
//! TWO WRITES, IN THE ORDER THAT KEEPS A FOLD SAFE (review c975bf9e P2):
//! the car's mark cleared, judged on the fold and the hold as read, then
//! the claim it rested on withdrawn from the carrier. The other order
//! would leave a folded car its carrier no longer claims. Stopped between
//! them, the answer says the claim stands, and the same request sent again
//! withdraws it from the record the first write left.

use super::release::{StoreReader, packet_value, release_actor, step_raced};
use super::*;

use axum::extract::Path;
use boss_core::job::JobId;
use serde_json::{Value, json};

use crate::car_fold;

/// How many times the claim's withdrawal is planned again when the
/// carrier's review step moved under it.
const ATTEMPTS: usize = 3;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UnfoldAsk {
    why: String,
    folded_into: String,
}

fn refused(why: impl AsRef<str>) -> Response {
    let why = why.as_ref().trim_end_matches('.');
    (
        StatusCode::CONFLICT,
        format!("boss car fold --undo: REFUSED — {why}. Nothing was written."),
    )
        .into_response()
}

fn short(id: &str) -> &str {
    &id[..8.min(id.len())]
}

/// The packet as it stands now, for a write this request was already
/// admitted to.
async fn packet<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    id: &JobId,
) -> Result<Value, String> {
    match state.jobs.get_job(id).await {
        Ok(Some(job)) => packet_value(state, job).await,
        Ok(None) => Err(format!("packet {id} is gone")),
        Err(e) => Err(format!("reading packet {id}: {e}")),
    }
}

/// One caller's judged write onto a car's review step, through the step
/// merge door with everything it checks.
struct Writer<'a, R: JobsRepository, B: EventBus> {
    state: &'a Arc<JobsApiState<R, B>>,
    user: &'a boss_policy_client::User,
    caller: &'a Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    headers: &'a axum::http::HeaderMap,
}

impl<R: JobsRepository + 'static, B: EventBus + 'static> Writer<'_, R, B> {
    /// `(the step race, the merge door's answer)`.
    async fn merge(&self, car: &JobId, w: car_fold::FoldWrites) -> (bool, Response) {
        let written = patch_step_metadata_expecting(
            State(self.state.clone()),
            Path((car.to_string(), w.review_step)),
            CurrentUser(self.user.clone()),
            self.caller.clone(),
            self.headers.clone(),
            Json(w.body),
            StepMetadataExpectation {
                metadata: Some(w.expect),
                ..StepMetadataExpectation::default()
            },
        )
        .await;
        step_raced(written).await
    }

    /// Withdraw `token`, laid for `car`, from `carrier` — judged on the
    /// claims as read, and confirmed by the read after the write. Answers
    /// what became of it: `Ok(None)` when no such claim was there. `Err`
    /// is the status and the reason the claim still stands.
    async fn withdraw(
        &self,
        carrier: &JobId,
        car: &str,
        token: &str,
    ) -> Result<Option<String>, (StatusCode, String)> {
        let fault = |e: String| (StatusCode::INTERNAL_SERVER_ERROR, e);
        let mut wrote = false;
        for attempt in 0..=ATTEMPTS {
            let read = packet(self.state, carrier).await.map_err(fault)?;
            let Some(w) = car_fold::withdraw_claim(&read, car, token).map_err(fault)? else {
                return Ok(wrote.then(|| "withdrawn".to_string()));
            };
            if let Some(spent) = car_fold::claim_is_spent(&read) {
                return Ok(Some(format!(
                    "left standing: {spent}, so it bars nothing and cannot be written"
                )));
            }
            if attempt == ATTEMPTS {
                break;
            }
            let (raced, answer) = self.merge(carrier, w).await;
            if answer.status().is_success() {
                wrote = true;
            } else if !raced {
                let status = answer.status();
                let said = axum::body::to_bytes(answer.into_body(), 64 * 1024)
                    .await
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_else(|e| format!("its refusal could not be read: {e}"));
                return Err((status, said));
            }
        }
        Err((
            StatusCode::CONFLICT,
            format!("its review step moved under each of {ATTEMPTS} withdrawals"),
        ))
    }
}

pub(super) async fn unfold_car<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let ask = match serde_json::from_value::<UnfoldAsk>(body) {
        Ok(ask) if !ask.why.trim().is_empty() => ask,
        bad => {
            let why = bad.map_or_else(|e| e.to_string(), |_| "why is blank".into());
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "an unfold body is {{why, folded_into}} — why the two changes no longer land \
                     together, and the full id of the carrier the asker read: {why}"
                ),
            )
                .into_response();
        }
    };
    // Who undid it is the record's own fact; an unnamed undo is refused
    // before anything is read, as an unnamed release is.
    if user.id.trim().is_empty() || user.id == boss_policy_client::User::ANONYMOUS_ID {
        return (
            StatusCode::UNAUTHORIZED,
            "an unnamed undo is refused: the record names who undid the fold",
        )
            .into_response();
    }
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let car_job = match readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    let car_id = car_job.id;
    let car = match packet_value(&state, car_job).await {
        Ok(car) => car,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    };
    let owed = match car_fold::undo_owed(&car, &ask.folded_into) {
        Ok(owed) => owed,
        Err(why) => return refused(why),
    };
    let by = release_actor(&user);
    let reader = StoreReader {
        state: &state,
        history_scope: None,
    };
    if let Err(why) = crate::car_release::may_unfold_as(&reader, &car, &by).await {
        return refused(why);
    }
    // A carrier this caller cannot read is not a carrier that has not
    // landed: its state is unknown, so the undo is refused.
    let Some(carrier_id) = parse_job_id(&owed.carrier) else {
        return refused(format!(
            "the carrier it names, {:?}, is not a full packet id",
            owed.carrier
        ));
    };
    let carrier = match readable_job(&state, &user, &scope, &carrier_id).await {
        Ok(job) => match packet_value(&state, job).await {
            Ok(carrier) => carrier,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        },
        Err(refusal) if refusal.status() == StatusCode::NOT_FOUND => {
            return refused(format!(
                "carrier car {} could not be read by {by}, so whether it landed is unknown",
                short(&owed.carrier)
            ));
        }
        Err(refusal) => return refusal,
    };
    let writer = Writer {
        state: &state,
        user: &user,
        caller: &caller,
        headers: &headers,
    };
    let car8 = car_id.to_string();
    let car8 = short(&car8);
    if owed.marked {
        let at = crate::car::stamp(boss_clock_client::wall_now());
        let planned = car_fold::may_undo(&car, &carrier)
            .and_then(|()| car_fold::undo_writes(&car, &by, &at, &ask.why));
        let mark = match planned {
            Ok(mark) => mark,
            Err(why) => return refused(why),
        };
        let (raced, answer) = writer.merge(&car_id, mark).await;
        if raced {
            return refused(format!(
                "car {car8}'s review step changed while this undo was being written, so its fold \
                 or its hold is not the one that was judged; read the car again"
            ));
        }
        if !answer.status().is_success() {
            return answer;
        }
    }
    // Read back: an answered write that still reads as that fold is a
    // failure, said aloud.
    let after = match packet(&state, &car_id).await {
        Ok(after) => after,
        Err(e) => {
            let left = if owed.marked {
                "the undo was answered, but the car could not be read back, and its claim on the \
                 carrier was not withdrawn"
            } else {
                "nothing was written"
            };
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{left}: {e}")).into_response();
        }
    };
    if owed.marked
        && car_fold::folded_into(&after).as_deref() == Some(owed.carrier.as_str())
        && car_fold::fold_claim(&after).unwrap_or_default() == owed.claim
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the undo was answered but car {car8} still reads as folded; read the packet"),
        )
            .into_response();
    }
    let review = crate::car_release::review_step(&after)
        .and_then(|s| s.get("metadata"))
        .cloned()
        .unwrap_or_default();
    let hold = crate::stranded::marked(&review, "hold");
    let claim = match writer
        .withdraw(&carrier_id, &car_id.to_string(), &owed.claim)
        .await
    {
        Ok(Some(became)) => became,
        // Nothing of the undo was left: the mark was gone already, and so
        // is its claim.
        Ok(None) if !owed.marked => return refused(car_fold::no_fold(&car)),
        Ok(None) => "none stood".to_string(),
        Err((status, why)) => {
            let held = if hold.is_some() {
                "still held"
            } else {
                "not held"
            };
            return (
                status,
                format!(
                    "boss car fold --undo: car {car8} is unfolded and {held} — read back — but \
                     its claim on carrier car {c8} STILL STANDS ({why}), which stops car {c8} \
                     being folded until it goes. Send the same undo again to withdraw it.",
                    c8 = short(&owed.carrier)
                ),
            )
                .into_response();
        }
    };
    Json(json!({
        "car": car_id.to_string(),
        "branch": after.pointer("/metadata/branch").cloned().unwrap_or_default(),
        "carrier": owed.carrier,
        "unfolded": review.get(car_fold::UNFOLDED).cloned().unwrap_or_default(),
        "claim": claim,
        "hold": hold,
    }))
    .into_response()
}
