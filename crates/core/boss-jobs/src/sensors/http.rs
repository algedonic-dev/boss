//! Axum routes for sensors: the registry's list and its one write (the
//! tenant batch), and the poller's four doors — record readings, read
//! what still owes a packet, stamp the packet, mark the poll — plus the
//! retention sweep, and a retro's one read: the readings a sensor
//! observed over a window, counted with the packets they opened
//! (`GET /api/sensors/{id}/readings?since=…`, backlog 35baed54) — and a
//! gauge's projection's one read: the newest reading whole
//! (`GET /api/sensors/{id}/readings/latest`, design 02894662). Dispatcher handlers own no database (the census-door
//! precedent), so every write the `sensor.poll` handler makes lands
//! here, signed as the sensor's own actor.
//!
//! **Reads admit `crate::trust::can_read`** — operator machinery and
//! the auditor tier, the recorded-probe reader (`boss-sor-read
//! /api/sensors` is how the car for this surface is proved). **Writes
//! admit `crate::trust::is_trusted`** — operator tier; a request with
//! no identity header is refused on both (e84de48e). Nothing here is a session's surface; the registry
//! page, when there is one, reads through the same door.
//!
//! `POST /api/sensors/batch` validates every row with the same
//! `validate_sensor` the TOML loader ran, and refuses the whole batch
//! (422, deterministic) naming the row: a registry with a half-admitted
//! tenant is worse than a refusal. Insert-if-absent by id: a held row
//! the declaration differs from is KEPT and named in the answer as
//! `kept: [{id, differs}]` (design e187198f) — no door overwrites a
//! sensor.
//!
//! `POST /api/sensors/{id}/readings` is also the SERVICE-RECORDED
//! reading's door (backlog 0b5c5081): the gateway's site surface
//! pushes page views to the push-only `www-visits` sensor through it,
//! signed as the gateway, in the same array body the poll sends. The
//! one difference is who it admits: a polled sensor takes readings
//! from its own poll actor only (409 with the reason for anyone
//! else), a push-only sensor from any trusted writer.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use boss_core::publish::KeptRow;
use boss_policy_client::CurrentUser;

use crate::trust::{can_read, is_trusted};

use super::port::{Sensors, SensorsError, sweep_retention};
use super::types::{
    NewReading, PUSH_ONLY_SOURCES, PollStamp, RETENTION_DAYS, SensorBatch, SensorInput, SensorRow,
    sensor_actor, validate_sensor,
};

pub struct SensorsApiState {
    pub repo: Arc<dyn Sensors>,
}

pub fn router(state: SensorsApiState) -> Router {
    let shared = Arc::new(state);
    Router::new()
        .route("/api/sensors", get(list))
        .route("/api/sensors/batch", post(publish))
        .route("/api/sensors/sweep", post(sweep))
        .route(
            "/api/sensors/{id}/readings",
            get(readings)
                .post(record)
                .layer(axum::extract::DefaultBodyLimit::max(
                    super::types::READINGS_HTTP_BODY_LIMIT_BYTES,
                )),
        )
        .route("/api/sensors/{id}/readings/latest", get(latest))
        .route(
            "/api/sensors/{id}/readings/{external_id}/packet",
            put(stamp),
        )
        .route("/api/sensors/{id}/polled", post(polled))
        .with_state(shared)
}

fn err_response(e: SensorsError) -> Response {
    match e {
        SensorsError::BadRequest(m) => (StatusCode::BAD_REQUEST, m).into_response(),
        SensorsError::UnknownSensor(m) => {
            (StatusCode::NOT_FOUND, format!("no sensor {m}")).into_response()
        }
        SensorsError::Storage(m) => (StatusCode::INTERNAL_SERVER_ERROR, m).into_response(),
    }
}

async fn list(
    State(state): State<Arc<SensorsApiState>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if !can_read(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.repo.list().await {
        Ok(rows) => Json(serde_json::json!({ "data": rows, "total": rows.len() })).into_response(),
        Err(e) => err_response(e),
    }
}

async fn publish(
    State(state): State<Arc<SensorsApiState>>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<SensorBatch>,
) -> Response {
    if !is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if body.tenant_id.trim().is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "tenant_id is required: the publishing tenant's [meta] tenant_id",
        )
            .into_response();
    }
    if let Some(why) = body.sensors.iter().find_map(|s| validate_sensor(s).err()) {
        return (StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
    }
    // What the registry holds of this batch, read BEFORE the insert so
    // a kept row's disagreement is named (design e187198f: a repo edit
    // that does not land is named, never silent). Insert-if-absent
    // never touches a held row, so the read is the whole comparison.
    let held = match state.repo.list().await {
        Ok(rows) => rows,
        Err(e) => return err_response(e),
    };
    let (mut kept, mut unchanged) = (Vec::new(), 0usize);
    for s in &body.sensors {
        if let Some(h) = held.iter().find(|h| h.id == s.id) {
            let differs = sensor_differs(h, s);
            if differs.is_empty() {
                unchanged += 1;
            } else {
                kept.push(KeptRow {
                    id: s.id.clone(),
                    differs,
                });
            }
        }
    }
    match state.repo.publish(&body.tenant_id, &body.sensors).await {
        Ok(out) => Json(serde_json::json!({
            "received": out.received,
            "inserted": out.inserted,
            "kept": kept,
            "unchanged": unchanged,
        }))
        .into_response(),
        Err(e) => err_response(e),
    }
}

/// The declared fields a held sensor disagrees with the declaration
/// on, by the file's field names (`opens` is the column `opens_kind`).
/// The cursor and poll book-keeping are the registry's own and never
/// compared.
pub fn sensor_differs(held: &SensorRow, declared: &SensorInput) -> Vec<String> {
    let mut out = Vec::new();
    if held.source != declared.source {
        out.push("source".to_string());
    }
    if held.credential != declared.credential {
        out.push("credential".to_string());
    }
    if held.every_minutes != declared.every_minutes {
        out.push("every_minutes".to_string());
    }
    if held.opens_kind != declared.opens {
        out.push("opens".to_string());
    }
    if held.subject_kind != declared.subject_kind {
        out.push("subject_kind".to_string());
    }
    if held.enabled != declared.enabled {
        out.push("enabled".to_string());
    }
    out
}

/// The readings door's two questions, and nothing else — so a full
/// readings listing does not exist to be paged, and a parameter the
/// door does not read is a 400 rather than a silently wider answer
/// (the listing's lesson, backlog 7f3e871a).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadingsQuery {
    /// The poller's question: the readings that still owe a packet.
    #[serde(default)]
    unstamped: Option<bool>,
    /// A retro's question (backlog 35baed54): the readings observed in
    /// `[since, until)` — counted, not listed — and the packets they
    /// opened. `until` defaults to now.
    #[serde(default)]
    since: Option<DateTime<Utc>>,
    #[serde(default)]
    until: Option<DateTime<Utc>>,
}

async fn readings(
    State(state): State<Arc<SensorsApiState>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    Query(q): Query<ReadingsQuery>,
) -> Response {
    if !can_read(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match (q.unstamped, q.since) {
        (Some(true), None) if q.until.is_none() => match state.repo.unstamped(&id).await {
            Ok(rows) => {
                Json(serde_json::json!({ "data": rows, "total": rows.len() })).into_response()
            }
            Err(e) => err_response(e),
        },
        (None, Some(since)) => {
            let now = boss_clock_client::wall_now();
            let until = q.until.unwrap_or(now);
            if let Err(why) = countable(since, until, now) {
                return (StatusCode::BAD_REQUEST, why).into_response();
            }
            match state.repo.window(&id, since, until).await {
                Ok(w) => Json(w).into_response(),
                Err(e) => err_response(e),
            }
        }
        _ => (
            StatusCode::BAD_REQUEST,
            "the readings door answers ?unstamped=true (the readings that still owe a packet) \
             or ?since=<rfc3339>[&until=<rfc3339>] (the readings observed in that window, \
             counted, with the packets they opened) — one or the other",
        )
            .into_response(),
    }
}

/// A gauge's reader (design 02894662, backlog e955e8e9): the newest
/// reading of one sensor, whole, as `{"data": <reading>}` — `{"data":
/// null}` before the first, so "nothing read yet" is an answer, and a
/// sensor the registry does not hold is the named 404, so it is never
/// that answer. The readings door counts; this one hands over the
/// payload a projection is a pure function of (boss-ledger's
/// `FinancialAccounts` reads the Stripe balance through it).
async fn latest(
    State(state): State<Arc<SensorsApiState>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    if !can_read(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.repo.latest(&id).await {
        Ok(row) => Json(serde_json::json!({ "data": row })).into_response(),
        Err(e) => err_response(e),
    }
}

/// Can `[since, until)` be counted from what the table still holds?
/// Not if it ends before it starts, and not if it reaches past the
/// retention sweep: a stamped reading older than [`RETENTION_DAYS`] is
/// gone, so the count would be short with nothing to say so.
fn countable(since: DateTime<Utc>, until: DateTime<Utc>, now: DateTime<Utc>) -> Result<(), String> {
    if until <= since {
        return Err(format!(
            "the window [{since}, {until}) is empty: until must be later than since"
        ));
    }
    let kept_from = now - chrono::Duration::days(RETENTION_DAYS);
    if since < kept_from {
        return Err(format!(
            "since {since} is before {kept_from}: readings are swept after the \
             {RETENTION_DAYS}-day retention, so a window reaching further back would \
             count short"
        ));
    }
    Ok(())
}

async fn record(
    State(state): State<Arc<SensorsApiState>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    Json(body): Json<Vec<NewReading>>,
) -> Response {
    if !is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(r) = body.iter().find(|r| r.external_id.trim().is_empty()) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "a reading needs the source's own id (external_id); one observed at {} has none",
                r.observed_at
            ),
        )
            .into_response();
    }
    // A POLLED sensor's readings are its own poll's to record: a push
    // from any other actor would open a packet the source never
    // observed. A push-only sensor (PUSH_ONLY_SOURCES) takes them from
    // whoever observed the world — the gateway, for `site`.
    let polled_by_someone_else = match state.repo.list().await {
        Ok(rows) => rows
            .into_iter()
            .find(|s| s.id == id)
            .is_some_and(|s| !s.is_push_only() && user.id != sensor_actor(&id)),
        Err(e) => return err_response(e),
    };
    if polled_by_someone_else {
        return (
            StatusCode::CONFLICT,
            format!(
                "sensor {id} is polled: its readings are recorded by its own poll, signed {}; \
                 a service records readings only on a push-only source ({})",
                sensor_actor(&id),
                PUSH_ONLY_SOURCES.join(", ")
            ),
        )
            .into_response();
    }
    match state.repo.record(&id, &body).await {
        Ok(out) => Json(out).into_response(),
        Err(e) => err_response(e),
    }
}

#[derive(Debug, Deserialize)]
struct StampBody {
    packet_id: String,
}

async fn stamp(
    State(state): State<Arc<SensorsApiState>>,
    CurrentUser(user): CurrentUser,
    Path((id, external_id)): Path<(String, String)>,
    Json(body): Json<StampBody>,
) -> Response {
    if !is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if body.packet_id.trim().is_empty() {
        return (StatusCode::UNPROCESSABLE_ENTITY, "packet_id is required").into_response();
    }
    match state.repo.stamp(&id, &external_id, &body.packet_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err_response(e),
    }
}

async fn polled(
    State(state): State<Arc<SensorsApiState>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    Json(body): Json<PollStamp>,
) -> Response {
    if !is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.repo.mark_polled(&id, &body).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err_response(e),
    }
}

async fn sweep(
    State(state): State<Arc<SensorsApiState>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if !is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match sweep_retention(state.repo.as_ref(), boss_clock_client::wall_now()).await {
        Ok(s) => Json(s).into_response(),
        Err(e) => err_response(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use boss_policy_client::{AccessTier, User};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::sensors::InMemorySensors;

    fn header(id: &str, role: &str, tier: AccessTier) -> String {
        serde_json::to_string(&User {
            id: id.into(),
            role: role.into(),
            access_tier: tier,
            territory_account_ids: Vec::new(),
            direct_report_ids: Vec::new(),
            department: None,
        })
        .expect("the user header serializes")
    }

    fn seed() -> Option<String> {
        Some(header(
            "automation:tenant-seed",
            "platform-admin",
            AccessTier::Operator,
        ))
    }

    fn sensor_actor() -> Option<String> {
        Some(header(
            "automation:sensor:stripe-sponsorships",
            "platform-admin",
            AccessTier::Operator,
        ))
    }

    fn probe_reader() -> Option<String> {
        Some(header(
            "audit-readonly",
            "audit-readonly",
            AccessTier::Auditor,
        ))
    }

    fn guest_session() -> Option<String> {
        Some(header(
            "guest@algedonic.dev",
            "audit-readonly",
            AccessTier::User,
        ))
    }

    async fn send(
        app: Router,
        method: &str,
        path: &str,
        body: Option<Value>,
        user: Option<String>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Some(u) = user {
            req = req.header("x-boss-user", u);
        }
        let body = body.map(|b| Body::from(b.to_string())).unwrap_or_default();
        let resp = app
            .oneshot(req.body(body).expect("request builds"))
            .await
            .expect("the router answers");
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("body collects")
            .to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn app(repo: &Arc<InMemorySensors>) -> Router {
        router(SensorsApiState {
            repo: repo.clone() as Arc<dyn Sensors>,
        })
    }

    fn batch() -> Value {
        json!({
            "tenant_id": "acme",
            "sensors": [{
                "id": "stripe-sponsorships", "source": "stripe",
                "credential": "stripe-restricted-read", "every_minutes": 15,
                "opens": "receive-a-sponsorship", "subject_kind": "custom"
            }]
        })
    }

    /// The whole mechanism in one pass: the tenant batch lands
    /// (insert-if-absent), the poller records readings, reads what is
    /// owed, stamps the packet, marks the poll — and the registry
    /// listing carries the cursor.
    #[tokio::test]
    async fn a_tenant_publishes_and_a_poll_records_stamps_and_marks() {
        let repo = Arc::new(InMemorySensors::new());
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/batch",
            Some(batch()),
            seed(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let out: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(out["inserted"], 1);
        let (_, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/batch",
            Some(batch()),
            seed(),
        )
        .await;
        let out: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(out["inserted"], 0, "a second publish inserts nothing");
        assert_eq!(out["kept"], json!([]), "declared as held: not a finding");
        assert_eq!(out["unchanged"], 1);
        // A repo edit that does not land is named (design e187198f):
        // the held row is kept and the answer says on which fields.
        let mut edited = batch();
        edited["sensors"][0]["every_minutes"] = json!(30);
        edited["sensors"][0]["enabled"] = json!(false);
        let (_, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/batch",
            Some(edited),
            seed(),
        )
        .await;
        let out: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(out["inserted"], 0);
        assert_eq!(out["kept"][0]["id"], "stripe-sponsorships", "{out}");
        assert_eq!(
            out["kept"][0]["differs"],
            json!(["every_minutes", "enabled"])
        );
        assert_eq!(
            repo.list().await.unwrap()[0].every_minutes,
            15,
            "the instance's row is kept"
        );

        let readings = json!([
            {"external_id": "ch_1", "observed_at": "2026-09-17T10:00:00Z", "payload": {"amount": 100}},
            {"external_id": "ch_2", "observed_at": "2026-09-17T10:01:00Z", "payload": {"amount": 200}}
        ]);
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/stripe-sponsorships/readings",
            Some(readings.clone()),
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/stripe-sponsorships/readings",
            Some(readings),
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let out: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(out["inserted"], 0, "a redelivery inserts nothing");

        let (status, body) = send(
            app(&repo),
            "GET",
            "/api/sensors/stripe-sponsorships/readings?unstamped=true",
            None,
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let owed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(owed["total"], 2);
        assert_eq!(owed["data"][0]["external_id"], "ch_1", "oldest first");

        let (status, body) = send(
            app(&repo),
            "PUT",
            "/api/sensors/stripe-sponsorships/readings/ch_1/packet",
            Some(json!({"packet_id": "job-1"})),
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (_, body) = send(
            app(&repo),
            "GET",
            "/api/sensors/stripe-sponsorships/readings?unstamped=true",
            None,
            sensor_actor(),
        )
        .await;
        let owed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(owed["total"], 1);

        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/stripe-sponsorships/polled",
            Some(json!({"polled_at": "2026-09-17T10:05:00Z", "cursor_at": "2026-09-17T10:01:00Z"})),
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (status, body) = send(app(&repo), "GET", "/api/sensors", None, probe_reader()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let listing: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(listing["total"], 1);
        assert_eq!(listing["data"][0]["id"], "stripe-sponsorships");
        assert_eq!(listing["data"][0]["opens_kind"], "receive-a-sponsorship");
        assert_eq!(listing["data"][0]["cursor_at"], "2026-09-17T10:01:00Z");
        assert_eq!(listing["data"][0]["last_polled_at"], "2026-09-17T10:05:00Z");
    }

    /// A bad declaration refuses the WHOLE batch, 422, naming the row;
    /// nothing lands.
    #[tokio::test]
    async fn a_bad_declaration_refuses_the_batch_by_name() {
        let repo = Arc::new(InMemorySensors::new());
        let mut b = batch();
        b["sensors"].as_array_mut().unwrap().push(json!({
            "id": "Bad Id", "source": "stripe", "credential": "c", "every_minutes": 5,
            "opens": "k", "subject_kind": "custom"
        }));
        let (status, body) = send(app(&repo), "POST", "/api/sensors/batch", Some(b), seed()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.contains("Bad Id"), "{body}");
        assert!(repo.list().await.unwrap().is_empty());

        let mut b = batch();
        b["tenant_id"] = json!("");
        let (status, body) = send(app(&repo), "POST", "/api/sensors/batch", Some(b), seed()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.contains("tenant_id"), "{body}");
    }

    /// The probe reader reads; a request with no identity header does
    /// not (backlog e84de48e, 2026-09-25), nor does the gateway's guest
    /// session; a user-tier session writes nothing.
    #[tokio::test]
    async fn reads_admit_the_probe_reader_and_writes_are_operator_machinery() {
        let repo = Arc::new(InMemorySensors::new());
        for (user, want) in [
            (probe_reader(), StatusCode::OK),
            (None, StatusCode::FORBIDDEN),
            (guest_session(), StatusCode::FORBIDDEN),
        ] {
            let (status, _) = send(app(&repo), "GET", "/api/sensors", None, user.clone()).await;
            assert_eq!(status, want, "{user:?}");
        }
        let david = Some(header("emp-david", "platform-admin", AccessTier::User));
        let (status, _) = send(
            app(&repo),
            "POST",
            "/api/sensors/batch",
            Some(batch()),
            david,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = send(
            app(&repo),
            "POST",
            "/api/sensors/batch",
            Some(batch()),
            probe_reader(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "the auditor reads and cannot write"
        );
    }

    /// A reading against an undeclared sensor is a 404 that names it,
    /// never a silent row.
    #[tokio::test]
    async fn a_reading_for_an_undeclared_sensor_is_a_named_404() {
        let repo = Arc::new(InMemorySensors::new());
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/nobody/readings",
            Some(
                json!([{"external_id": "x", "observed_at": "2026-09-17T10:00:00Z", "payload": {}}]),
            ),
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(body.contains("nobody"), "{body}");
        let (status, body) = send(
            app(&repo),
            "GET",
            "/api/sensors/nobody/readings",
            None,
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    /// The gauge's door (design 02894662): `GET
    /// /api/sensors/{id}/readings/latest` answers the newest reading
    /// whole, `{"data": null}` before the first, a named 404 for a
    /// sensor the registry does not hold, and admits the probe reader —
    /// it is the read the Finance station's balance is a projection of.
    #[tokio::test]
    async fn the_latest_reading_is_served_whole_and_null_before_the_first() {
        let repo = Arc::new(InMemorySensors::new());
        let gauge = json!({
            "tenant_id": "acme",
            "sensors": [{
                "id": "stripe-balance", "source": "stripe-balance",
                "credential": "stripe-restricted-read", "every_minutes": 15
            }]
        });
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/batch",
            Some(gauge),
            seed(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let path = "/api/sensors/stripe-balance/readings/latest";
        let (status, body) = send(app(&repo), "GET", path, None, probe_reader()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"data": null})
        );

        let poll = Some(header(
            "automation:sensor:stripe-balance",
            "platform-admin",
            AccessTier::Operator,
        ));
        let readings = json!([
            {"external_id": "balance@2026-11-18T02:00:00Z", "observed_at": "2026-11-18T02:00:00Z",
             "payload": {"available": [{"currency": "usd", "amount_cents": 100}]}},
            {"external_id": "balance@2026-11-18T02:15:00Z", "observed_at": "2026-11-18T02:15:00Z",
             "payload": {"available": [{"currency": "usd", "amount_cents": 250}]}}
        ]);
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/stripe-balance/readings",
            Some(readings),
            poll,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = send(app(&repo), "GET", path, None, probe_reader()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            v["data"]["external_id"], "balance@2026-11-18T02:15:00Z",
            "{v}"
        );
        assert_eq!(
            v["data"]["payload"]["available"][0]["amount_cents"], 250,
            "{v}"
        );

        let (status, body) = send(
            app(&repo),
            "GET",
            "/api/sensors/nobody/readings/latest",
            None,
            probe_reader(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(body.contains("nobody"), "{body}");
        let (status, _) = send(app(&repo), "GET", path, None, guest_session()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// A retro counts a sensor's week through the door (backlog
    /// 35baed54): `?since=` (and `until=`, exclusive) answers how many
    /// readings were OBSERVED in the window, how many opened a packet,
    /// and which packets — a stamped reading no longer leaves the
    /// count, which is what the unstamped-only door did to it.
    #[tokio::test]
    async fn a_window_counts_what_arrived_and_what_opened_a_packet() {
        use chrono::{Duration, SecondsFormat};
        let repo = Arc::new(InMemorySensors::new());
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/batch",
            Some(batch()),
            seed(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let now = boss_clock_client::wall_now();
        let at = |d: Duration| (now - d).to_rfc3339_opts(SecondsFormat::Secs, true);
        let readings = json!([
            {"external_id": "before", "observed_at": at(Duration::days(10)), "payload": {}},
            {"external_id": "ch_1", "observed_at": at(Duration::days(3)), "payload": {}},
            {"external_id": "ch_2", "observed_at": at(Duration::days(2)), "payload": {}},
            {"external_id": "after", "observed_at": at(Duration::hours(1)), "payload": {}}
        ]);
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/stripe-sponsorships/readings",
            Some(readings),
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        for (ext, packet) in [("before", "job-0"), ("ch_1", "job-1")] {
            let (status, body) = send(
                app(&repo),
                "PUT",
                &format!("/api/sensors/stripe-sponsorships/readings/{ext}/packet"),
                Some(json!({ "packet_id": packet })),
                sensor_actor(),
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        }
        let since = at(Duration::days(7));
        let until = at(Duration::days(1));
        let (status, body) = send(
            app(&repo),
            "GET",
            &format!("/api/sensors/stripe-sponsorships/readings?since={since}&until={until}"),
            None,
            probe_reader(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let w: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(w["sensor_id"], "stripe-sponsorships");
        assert_eq!(w["arrived"], 2, "{w}");
        assert_eq!(w["stamped"], 1, "{w}");
        assert_eq!(w["unstamped"], 1, "{w}");
        assert_eq!(w["packets"], json!(["job-1"]), "{w}");
        assert_eq!(w["since"], since);
        assert_eq!(w["until"], until);

        // `until` defaults to now: the reading an hour old is counted.
        let (status, body) = send(
            app(&repo),
            "GET",
            &format!("/api/sensors/stripe-sponsorships/readings?since={since}"),
            None,
            probe_reader(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let w: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(w["arrived"], 3, "{w}");
    }

    /// Every way the windowed read could answer a count that is not
    /// one is a refusal that names why: an undeclared sensor (404, not
    /// a confident zero), a window reaching past the retention sweep
    /// (whose stamped readings are gone), a window that ends before it
    /// starts, and the two filters mixed.
    #[tokio::test]
    async fn a_window_the_door_cannot_count_is_refused_by_name() {
        use chrono::{Duration, SecondsFormat};
        let repo = Arc::new(InMemorySensors::new());
        send(
            app(&repo),
            "POST",
            "/api/sensors/batch",
            Some(batch()),
            seed(),
        )
        .await;
        let now = boss_clock_client::wall_now();
        let at = |d: Duration| (now - d).to_rfc3339_opts(SecondsFormat::Secs, true);
        let week = at(Duration::days(7));

        let (status, body) = send(
            app(&repo),
            "GET",
            &format!("/api/sensors/nobody/readings?since={week}"),
            None,
            probe_reader(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(body.contains("nobody"), "{body}");

        let old = at(Duration::days(super::super::RETENTION_DAYS + 1));
        let (status, body) = send(
            app(&repo),
            "GET",
            &format!("/api/sensors/stripe-sponsorships/readings?since={old}"),
            None,
            probe_reader(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("retention"), "{body}");

        let (status, body) = send(
            app(&repo),
            "GET",
            &format!(
                "/api/sensors/stripe-sponsorships/readings?since={week}&until={}",
                at(Duration::days(8))
            ),
            None,
            probe_reader(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        for q in [
            format!("unstamped=true&since={week}"),
            format!("until={week}"),
            "sincee=2026-09-01T00:00:00Z".to_string(),
        ] {
            let (status, body) = send(
                app(&repo),
                "GET",
                &format!("/api/sensors/stripe-sponsorships/readings?{q}"),
                None,
                probe_reader(),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{q}: {body}");
        }
    }

    fn gateway() -> Option<String> {
        Some(header(
            "automation:gateway",
            "platform-admin",
            AccessTier::Operator,
        ))
    }

    /// The service-recorded reading (backlog 0b5c5081): the gateway
    /// pushes page views to the push-only `www-visits` sensor,
    /// insert-if-absent, and the same door refuses its push to a
    /// POLLED sensor with a sentence — only that sensor's own poll
    /// actor records there. The site row lands with no credential and
    /// no period.
    #[tokio::test]
    async fn a_push_lands_on_a_push_only_sensor_and_is_refused_on_a_polled_one() {
        let repo = Arc::new(InMemorySensors::new());
        let mut b = batch();
        b["sensors"].as_array_mut().unwrap().push(json!({
            "id": "www-visits", "source": "site",
            "opens": "marketing-weekly", "subject_kind": "custom"
        }));
        let (status, body) = send(app(&repo), "POST", "/api/sensors/batch", Some(b), seed()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let view = |id: &str| {
            json!({
                "external_id": id, "observed_at": "2026-09-17T10:00:00Z",
                "payload": {"path": "/", "referrer_host": "", "country": "US",
                            "ua_class": "desktop", "observed_at": "2026-09-17T10:00:00Z"}
            })
        };
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/www-visits/readings",
            Some(json!([view("v1"), view("v2")])),
            gateway(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let out: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(out["received"], 2);
        assert_eq!(out["inserted"], 2);
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/www-visits/readings",
            Some(json!([view("v1"), view("v3")])),
            gateway(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let out: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(out["inserted"], 1, "a redelivered view inserts nothing");
        assert_eq!(repo.unstamped("www-visits").await.unwrap().len(), 3);

        // The gateway pushing to the Stripe sensor: refused, named.
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/stripe-sponsorships/readings",
            Some(json!([view("ch_forged")])),
            gateway(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(
            body.contains("stripe-sponsorships") && body.contains("polled"),
            "{body}"
        );
        assert!(
            repo.unstamped("stripe-sponsorships")
                .await
                .unwrap()
                .is_empty(),
            "nothing landed"
        );
        // Its own poll actor still records there.
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/stripe-sponsorships/readings",
            Some(json!([view("ch_1")])),
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// The sweep is operator machinery and reports what it did.
    #[tokio::test]
    async fn the_sweep_reports_its_cutoff_and_retention() {
        let repo = Arc::new(InMemorySensors::new());
        let (status, _) = send(
            app(&repo),
            "POST",
            "/api/sensors/sweep",
            None,
            Some(header("emp-david", "platform-admin", AccessTier::User)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = send(
            app(&repo),
            "POST",
            "/api/sensors/sweep",
            None,
            sensor_actor(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let s: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(s["deleted"], 0);
        assert_eq!(s["retention_days"], super::super::RETENTION_DAYS);
    }
}
