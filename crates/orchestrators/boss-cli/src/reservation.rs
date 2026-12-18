//! Terminal access to the founder-approved reservation correction
//! (design 2b3a267e Q1, backlog c3e83668). The API judges the approval and
//! changes the reservation in its existing transaction.

use anyhow::{Context, Result, bail, ensure};
use boss_jobs::car::{HOLD_SHA, RELEASER, RELEASER_CORRECTION};
use boss_jobs::release_reservation::CORRECTION_KIND;
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::steps::Wire;

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Ask the founder to approve a reservation correction, or submit an approved correction.
    Reservation {
        #[command(subcommand)]
        action: Action,
    },
}

#[derive(clap::Subcommand)]
pub enum Action {
    /// File a correction request from the car's current review-step version.
    Request {
        /// The held car's full UUID.
        car: Uuid,
        /// The registered agent's native id.
        #[arg(long)]
        new_releaser: String,
        /// The RFC 3339 instant when the approval expires.
        #[arg(long)]
        expires_at: DateTime<Utc>,
        /// The reason for requesting the correction. Use single quotes.
        #[arg(
            long,
            required_unless_present = "why_file",
            conflicts_with = "why_file"
        )]
        why: Option<String>,
        /// Read the reason from a file.
        #[arg(long)]
        why_file: Option<std::path::PathBuf>,
    },
    /// Apply an exact correction approved with the founder's passkey. The hold stays.
    Apply {
        /// The held car's full UUID.
        car: Uuid,
        /// The full UUID of the approved correction packet.
        #[arg(long)]
        approval: Uuid,
    },
}

pub async fn dispatch(Cmd::Reservation { action }: Cmd) -> Result<()> {
    println!("{}", run(&Wire::live()?, action).await?);
    Ok(())
}

/// The verb against one jobs API, answering what it prints, so a fixture
/// runs the command line itself (backlog c3e83668).
async fn run(wire: &Wire, action: Action) -> Result<String> {
    match action {
        Action::Request {
            car,
            new_releaser,
            expires_at,
            why,
            why_file,
        } => {
            let why = crate::prose::text_or_file("--why", "--why-file", why, why_file.as_deref())?;
            request(wire, car, &new_releaser, expires_at, &why).await
        }
        Action::Apply { car, approval } => Ok(serde_json::to_string_pretty(
            &apply(wire, car, approval).await?,
        )?),
    }
}

async fn request(
    wire: &Wire,
    car: Uuid,
    new_releaser: &str,
    expires_at: DateTime<Utc>,
    why: &str,
) -> Result<String> {
    ensure!(!new_releaser.trim().is_empty(), "--new-releaser is empty");
    // The door refuses an expired approval and a second correction of one
    // step. Both are known here, and either would cost the founder a
    // passkey for nothing (review 6c16c04e, A2). The door still judges.
    ensure!(
        expires_at > boss_clock_client::wall_now(),
        "--expires-at {expires_at} has passed, so the approval could not be used; nothing was filed"
    );
    let packet = wire.packet(&car.to_string()).await?;
    ensure!(
        packet["kind"] == "ship-a-change" && packet["status"] == "open",
        "packet {car} is not an open car"
    );
    let review =
        boss_jobs::car_release::review_step(&packet).context("the car has no review step")?;
    let step: Uuid = word(review, "id")?
        .parse()
        .context("invalid review step id")?;
    let response = wire
        .call(
            Method::GET,
            &format!("/api/jobs/{car}/steps/{step}/version"),
            None,
        )
        .await?
        .context("the versioned review-step read returned no body")?;
    let metadata = approval_metadata(car, step, &response, new_releaser, expires_at, why)?;
    let filed = crate::job::file_on(
        wire,
        crate::job::Filing {
            kind: CORRECTION_KIND,
            title: &format!("Correct the release reservation for car {car}"),
            priority: None,
            subject_id: None,
            channel: None,
            metadata: Some(metadata),
        },
        crate::job::Origin {
            source: None,
            area: None,
            defect_class: None,
            not_duplicate: Default::default(),
        },
    )
    .await?;
    Ok(format!(
        "{filed}\n  next: the founder signs its approve step with a passkey, then \
         `boss reservation apply {car} --approval <that packet's id>`"
    ))
}

fn word<'a>(record: &'a Value, key: &str) -> Result<&'a str> {
    record[key]
        .as_str()
        .filter(|word| !word.trim().is_empty())
        .with_context(|| format!("the versioned review step read has no {key}"))
}

fn approval_metadata(
    car: Uuid,
    review: Uuid,
    response: &Value,
    new_releaser: &str,
    expires_at: DateTime<Utc>,
    why: &str,
) -> Result<Value> {
    let step = &response["step"];
    ensure!(
        step["id"] == json!(review) && step["job_id"] == json!(car),
        "the versioned read named a different car or review step"
    );
    let metadata = &step["metadata"];
    if let Some(spent) = metadata.get(RELEASER_CORRECTION) {
        bail!(
            "car {car}'s reservation was already corrected, on approval {}, and a review step \
             takes one correction; nothing was filed",
            spent["approval"]
        );
    }
    Ok(json!({
        "car_id": car,
        "review_step_id": review,
        "old_releaser": word(metadata, RELEASER)?,
        "hold_reason": word(metadata, "hold")?,
        "hold_sha": word(metadata, HOLD_SHA)?,
        "step_version": word(response, "version")?,
        "new_releaser": new_releaser,
        "expires_at": expires_at,
        "why": why,
    }))
}

async fn apply(wire: &Wire, car: Uuid, approval: Uuid) -> Result<Value> {
    let receipt = wire
        .call(
            Method::POST,
            &format!("/api/jobs/{car}/release-reservation/corrections"),
            Some(json!({ "approval": approval })),
        )
        .await?
        .context("the correction returned no receipt")?;
    ensure!(
        receipt["car"] == json!(car)
            && receipt["approval"] == json!(approval)
            && receipt["replayed"].is_boolean()
            && receipt["record"].is_object(),
        "the correction response did not confirm car {car} and approval {approval}"
    );
    Ok(receipt)
}

#[cfg(test)]
mod published_verb_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::Path, http::StatusCode, routing::post};

    #[test]
    fn a_request_copies_the_exact_words_and_version_from_one_step_read() {
        let car = Uuid::from_u128(1);
        let review = Uuid::from_u128(2);
        let expires_at = "2099-01-01T00:00:00Z".parse().unwrap();
        let mut read = json!({
            "step": {
                "id": review,
                "job_id": car,
                "metadata": {
                    "releaser": "builder@example.test",
                    "hold": "Hold for the release review.\n  Keep this spacing. ",
                    "hold_sha": "a".repeat(40),
                },
            },
            "version": "v-snapshot",
        });
        let metadata = approval_metadata(
            car,
            review,
            &read,
            "agent-fixture",
            expires_at,
            "Legacy reservation",
        )
        .unwrap();
        assert_eq!(
            metadata,
            json!({
                "car_id": car,
                "review_step_id": review,
                "old_releaser": read["step"]["metadata"]["releaser"],
                "hold_reason": read["step"]["metadata"]["hold"],
                "hold_sha": read["step"]["metadata"]["hold_sha"],
                "step_version": read["version"],
                "new_releaser": "agent-fixture",
                "expires_at": expires_at,
                "why": "Legacy reservation",
            })
        );
        read["version"] = Value::Null;
        assert!(
            approval_metadata(
                car,
                review,
                &read,
                "agent-fixture",
                expires_at,
                "Legacy reservation"
            )
            .unwrap_err()
            .to_string()
            .contains("version")
        );
        read["step"]["job_id"] = json!(Uuid::from_u128(3));
        assert!(
            approval_metadata(
                car,
                review,
                &read,
                "agent-fixture",
                expires_at,
                "Legacy reservation"
            )
            .unwrap_err()
            .to_string()
            .contains("different car")
        );
    }

    #[tokio::test]
    async fn apply_sends_only_the_named_approval_and_surfaces_the_doors_refusal() {
        let car = Uuid::from_u128(1);
        let approval = Uuid::from_u128(2);
        let other = Uuid::from_u128(3);
        let app = Router::new().route(
            "/api/jobs/{id}/release-reservation/corrections",
            post(
                move |Path(id): Path<Uuid>, Json(body): Json<Value>| async move {
                    assert_eq!(id, car);
                    if body == json!({ "approval": approval }) {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "car": car,
                                "approval": approval,
                                "replayed": true,
                                "record": { "new_releaser": "agent-fixture" },
                            })),
                        )
                    } else {
                        assert_eq!(body, json!({ "approval": other }));
                        (
                            StatusCode::CONFLICT,
                            Json(json!({ "why": "the approval is stale" })),
                        )
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let wire = Wire::at(
            base,
            Some(crate::identity::Caller {
                id: "agent-fixture".into(),
                source: crate::identity::Source::Env,
            }),
        )
        .unwrap();
        assert_eq!(apply(&wire, car, approval).await.unwrap()["replayed"], true);
        let error = apply(&wire, car, other).await.unwrap_err();
        assert!(
            error.to_string().contains("the approval is stale"),
            "{error}"
        );
    }
}
