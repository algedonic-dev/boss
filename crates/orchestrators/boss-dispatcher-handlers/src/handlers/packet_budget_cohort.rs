//! One bounded input page for the packet-size sensor (design 6ab85352,
//! backlog 4f8783fb). A page measures the selected real Jobs by the
//! existing state-event encoder. The reader has no scheduling or write
//! side effects, so closed-cohort support can roll out before polling.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use boss_core::{job::JobStatus, machine_token::Client};
use boss_dispatcher::rules::{
    expr::Value as ArgValue,
    handler::{Handler, HandlerError, InvocationContext, arg_string},
};
use boss_jobs::events::JOB_UPDATED;
use serde::Deserialize;

use super::common::{api_client, dispatcher_actor_header, sim_origin_value};

#[derive(Debug, Deserialize)]
pub struct PacketBudgetCohort {
    pub event_kind: String,
    pub status: JobStatus,
    pub budget_bytes: u64,
    pub near_budget_from_bytes: u64,
    pub warning_band_from_bytes: u64,
    pub page: CohortPage,
    pub warning_band: u64,
    pub near_budget: u64,
    pub at_or_over_budget: u64,
}

#[derive(Debug, Deserialize)]
pub struct CohortPage {
    pub offset: u64,
    pub limit: u64,
    pub examined: u64,
    pub has_more: bool,
}

const PAGE_LIMIT: u64 = 16;
const MAX_PAGES_PER_STATUS: u64 = 2;
const MAX_BODY_BYTES: usize = 4 * 1024;

fn cohort_status_text(status: JobStatus) -> Result<&'static str, HandlerError> {
    match status {
        JobStatus::Open => Ok("open"),
        JobStatus::Closed => Ok("closed"),
        _ => Err(HandlerError::Permanent(
            "packet budget cohort needs open or closed status".into(),
        )),
    }
}

/// Read one page for a declared job kind. Keep the page bounds with the
/// counts so a caller cannot confuse this observation with a census.
pub async fn read_packet_budget_cohort(
    client: &Client,
    jobs_base: &str,
    rule_name: &str,
    kind: &str,
    status: JobStatus,
    offset: u64,
) -> Result<PacketBudgetCohort, HandlerError> {
    let status_text = cohort_status_text(status)?;
    if kind.is_empty() {
        return Err(HandlerError::Permanent(
            "packet budget cohort needs a declared job kind".into(),
        ));
    }
    let refuse = |detail: &str| {
        HandlerError::Downstream(format!(
            "packet budget cohort {kind}/{status_text} at offset {offset}: {detail}"
        ))
    };
    let mut response = client
        .get(format!("{}/api/jobs", jobs_base.trim_end_matches('/')))
        .header("x-boss-user", dispatcher_actor_header(rule_name))
        .header("x-sim-origin", sim_origin_value())
        .timeout(Duration::from_secs(15))
        .query(&[
            ("budget_cohort", "true"),
            ("kind", kind),
            ("status", status_text),
            ("partition", "real"),
            ("order", "oldest"),
            ("limit", &PAGE_LIMIT.to_string()),
            ("offset", &offset.to_string()),
        ])
        .send()
        .await
        .map_err(|error| refuse(&error.to_string()))?;
    let http_status = response.status();
    if !http_status.is_success() {
        return Err(refuse(&format!("GET /api/jobs returned {http_status}")));
    }

    // A generic listing, a proxy body or a partial response is not a reading.
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| refuse(&error.to_string()))?
    {
        if chunk.len() > MAX_BODY_BYTES.saturating_sub(body.len()) {
            return Err(refuse("response exceeds the cohort page byte bound"));
        }
        body.extend_from_slice(&chunk);
    }
    decode_page(&body, status, offset).map_err(|error| refuse(&error))
}

struct CohortObservation {
    last: PacketBudgetCohort,
    pages_observed: u64,
    examined: u64,
    warning_band: u64,
    near_budget: u64,
    at_or_over_budget: u64,
}

impl PacketBudgetCohort {
    fn byte_thresholds(&self) -> (u64, u64, u64) {
        (
            self.budget_bytes,
            self.warning_band_from_bytes,
            self.near_budget_from_bytes,
        )
    }
}

/// The packet-size action for the sensor cadence. A rule supplies one Job kind
/// and observes up to two pages per status. Deploy this handler before
/// publishing a rule so older dispatchers never see an unknown action.
pub struct PacketBudgetPoll {
    client: Client,
    jobs_base: String,
}

impl PacketBudgetPoll {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    async fn observe(
        &self,
        rule_name: &str,
        kind: &str,
        status: JobStatus,
    ) -> Result<CohortObservation, HandlerError> {
        let read = |offset| {
            read_packet_budget_cohort(
                &self.client,
                &self.jobs_base,
                rule_name,
                kind,
                status,
                offset,
            )
        };
        let first = read(0).await?;
        let mut observation = CohortObservation {
            pages_observed: 1,
            examined: first.page.examined,
            warning_band: first.warning_band,
            near_budget: first.near_budget,
            at_or_over_budget: first.at_or_over_budget,
            last: first,
        };
        for page_index in 1..MAX_PAGES_PER_STATUS {
            if !observation.last.page.has_more {
                break;
            }
            let offset = PAGE_LIMIT * page_index;
            let next = read(offset).await?;
            if next.byte_thresholds() != observation.last.byte_thresholds() {
                let status_text = cohort_status_text(status)?;
                return Err(HandlerError::Downstream(format!(
                    "packet budget cohort {kind}/{status_text} at offset {offset}: byte thresholds changed between pages"
                )));
            }
            observation.pages_observed += 1;
            observation.examined += next.page.examined;
            observation.warning_band += next.warning_band;
            observation.near_budget += next.near_budget;
            observation.at_or_over_budget += next.at_or_over_budget;
            observation.last = next;
        }
        Ok(observation)
    }
}

#[async_trait]
impl Handler for PacketBudgetPoll {
    fn name(&self) -> &'static str {
        "sensor.packet_budget.poll"
    }

    async fn invoke(
        &self,
        args: &[(String, ArgValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let kind = arg_string(args, "kind")?;
        let fired_at = ctx.firing_instant()?;
        let mut downstream = Vec::new();
        for status in [JobStatus::Open, JobStatus::Closed] {
            let observation = match self.observe(&ctx.rule_name, kind, status).await {
                Ok(observation) => observation,
                Err(HandlerError::Downstream(reason)) => {
                    tracing::warn!(
                        rule = %ctx.rule_name,
                        %fired_at,
                        kind,
                        ?status,
                        limit = PAGE_LIMIT,
                        %reason,
                        "packet-budget cohort unavailable"
                    );
                    downstream.push(reason);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let last = observation.last;
            // Live offsets can shift between reads as Jobs change status. Even
            // with no continuation, these counts describe the pages observed.
            tracing::info!(
                rule = %ctx.rule_name,
                %fired_at,
                kind,
                ?status,
                scope = "ordered-offset-observations",
                offset = 0,
                limit = PAGE_LIMIT,
                pages_observed = observation.pages_observed,
                examined = observation.examined,
                has_more = last.page.has_more,
                budget_bytes = last.budget_bytes,
                warning_band_from_bytes = last.warning_band_from_bytes,
                near_budget_from_bytes = last.near_budget_from_bytes,
                warning_band = observation.warning_band,
                near_budget = observation.near_budget,
                at_or_over_budget = observation.at_or_over_budget,
                "packet-budget cohort pages observed"
            );
        }
        if downstream.is_empty() {
            Ok(())
        } else {
            Err(HandlerError::Downstream(downstream.join(" | ")))
        }
    }
}

fn decode_page(body: &[u8], status: JobStatus, offset: u64) -> Result<PacketBudgetCohort, String> {
    let cohort: PacketBudgetCohort =
        serde_json::from_slice(body).map_err(|error| format!("invalid page: {error}"))?;
    if cohort.event_kind != JOB_UPDATED {
        return Err("response did not measure jobs.job.updated".into());
    }
    if cohort.status != status {
        return Err("response status does not match the requested cohort".into());
    }
    if !(0 < cohort.warning_band_from_bytes
        && cohort.warning_band_from_bytes < cohort.near_budget_from_bytes
        && cohort.near_budget_from_bytes < cohort.budget_bytes)
    {
        return Err("response has inconsistent byte thresholds".into());
    }
    let page = &cohort.page;
    if page.offset != offset
        || page.limit != PAGE_LIMIT
        || page.examined > page.limit
        || (page.has_more && page.examined != page.limit)
    {
        return Err("response does not establish the requested page coverage".into());
    }
    let classified = cohort
        .warning_band
        .checked_add(cohort.near_budget)
        .and_then(|sum| sum.checked_add(cohort.at_or_over_budget));
    if classified.is_none_or(|sum| sum > page.examined) {
        return Err("size bands must be disjoint counts of examined Jobs".into());
    }
    Ok(cohort)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const OPEN_FIRST: &str = "/api/jobs?budget_cohort=true&kind=work-session&status=open&partition=real&order=oldest&limit=16&offset=0";
    const CLOSED_FIRST: &str = "/api/jobs?budget_cohort=true&kind=work-session&status=closed&partition=real&order=oldest&limit=16&offset=0";
    const OPEN_SECOND: &str = "/api/jobs?budget_cohort=true&kind=work-session&status=open&partition=real&order=oldest&limit=16&offset=16";
    const OPEN_THIRD: &str = "/api/jobs?budget_cohort=true&kind=work-session&status=open&partition=real&order=oldest&limit=16&offset=32";

    fn firing() -> InvocationContext {
        InvocationContext {
            rule_name: "sensors-poll-every-5-minutes".into(),
            triggering_event_id: "clock-tick".into(),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_at": "2026-12-02T08:25:00Z"}),
            event_timestamp: None,
        }
    }

    fn kind_arg() -> [(String, ArgValue); 1] {
        [("kind".into(), ArgValue::String("work-session".into()))]
    }

    fn first_pages() -> (Value, Value) {
        let mut closed = page();
        closed["page"]["offset"] = json!(0);
        let mut open = closed.clone();
        open["status"] = json!("open");
        open["page"]["examined"] = json!(16);
        open["page"]["has_more"] = json!(true);
        (open, closed)
    }

    #[tokio::test]
    async fn one_sensor_firing_reads_both_statuses_once_without_writing() {
        let (mut open, closed) = first_pages();
        open["page"]["has_more"] = json!(false);
        let stub = super::super::listing_stub::serve_sequence(
            vec![],
            vec![(OPEN_FIRST, vec![open]), (CLOSED_FIRST, vec![closed])],
        )
        .await;
        let client = Client::unstamped(reqwest::Client::builder()).unwrap();
        let handler = PacketBudgetPoll {
            client,
            jobs_base: stub.base.clone(),
        };
        handler.invoke(&kind_arg(), &firing()).await.unwrap();
        assert_eq!(stub.read_count(OPEN_FIRST), 1);
        assert_eq!(stub.read_count(CLOSED_FIRST), 1);
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn one_sensor_firing_preserves_the_closed_read_failure() {
        let (mut open, _) = first_pages();
        open["page"]["has_more"] = json!(false);
        let stub = super::super::listing_stub::serve_sequence(
            vec![],
            vec![(OPEN_FIRST, vec![open.clone()]), (CLOSED_FIRST, vec![open])],
        )
        .await;
        let client = Client::unstamped(reqwest::Client::builder()).unwrap();
        let handler = PacketBudgetPoll {
            client,
            jobs_base: stub.base.clone(),
        };
        let error = handler.invoke(&kind_arg(), &firing()).await.unwrap_err();
        assert!(
            matches!(&error, HandlerError::Downstream(reason)
                if reason.contains("work-session/closed at offset 0") && reason.contains("status")),
            "{error}"
        );
        assert_eq!(stub.read_count(OPEN_FIRST), 1);
        assert_eq!(stub.read_count(CLOSED_FIRST), 1);
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn one_sensor_firing_reads_a_bounded_continuation() {
        let (open, closed) = first_pages();
        let mut second = open.clone();
        second["page"]["offset"] = json!(16);
        let stub = super::super::listing_stub::serve_sequence(
            vec![],
            vec![
                (OPEN_FIRST, vec![open.clone()]),
                (OPEN_SECOND, vec![second]),
                (OPEN_THIRD, vec![open]),
                (CLOSED_FIRST, vec![closed]),
            ],
        )
        .await;
        let client = Client::unstamped(reqwest::Client::builder()).unwrap();
        let handler = PacketBudgetPoll {
            client,
            jobs_base: stub.base.clone(),
        };
        handler.invoke(&kind_arg(), &firing()).await.unwrap();
        assert_eq!(stub.read_count(OPEN_FIRST), 1);
        assert_eq!(stub.read_count(OPEN_SECOND), 1);
        assert_eq!(stub.read_count(OPEN_THIRD), 0);
        assert_eq!(stub.read_count(CLOSED_FIRST), 1);
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn cohort_counts_include_both_pages_and_keep_the_last_page_boundary() {
        let (open, _) = first_pages();
        let mut tail = open.clone();
        tail["page"] = json!({"offset": 16, "limit": 16, "examined": 4, "has_more": false});
        tail["warning_band"] = json!(3);
        tail["near_budget"] = json!(0);
        tail["at_or_over_budget"] = json!(1);
        let stub = super::super::listing_stub::serve_sequence(
            vec![],
            vec![(OPEN_FIRST, vec![open]), (OPEN_SECOND, vec![tail])],
        )
        .await;
        let client = Client::unstamped(reqwest::Client::builder()).unwrap();
        let handler = PacketBudgetPoll {
            client,
            jobs_base: stub.base.clone(),
        };
        let observed = handler
            .observe(&firing().rule_name, "work-session", JobStatus::Open)
            .await
            .unwrap();
        assert_eq!(observed.pages_observed, 2);
        assert_eq!(observed.examined, 20);
        assert_eq!(observed.warning_band, 5);
        assert_eq!(observed.near_budget, 1);
        assert_eq!(observed.at_or_over_budget, 3);
        assert!(!observed.last.page.has_more);
        assert_eq!(observed.last.page.offset, PAGE_LIMIT);
    }

    #[tokio::test]
    async fn one_sensor_firing_refuses_thresholds_that_change_between_pages() {
        let (open, closed) = first_pages();
        let mut second = open.clone();
        second["page"]["offset"] = json!(16);
        second["warning_band_from_bytes"] = json!(491521);
        let stub = super::super::listing_stub::serve_sequence(
            vec![],
            vec![
                (OPEN_FIRST, vec![open]),
                (OPEN_SECOND, vec![second]),
                (CLOSED_FIRST, vec![closed]),
            ],
        )
        .await;
        let client = Client::unstamped(reqwest::Client::builder()).unwrap();
        let handler = PacketBudgetPoll {
            client,
            jobs_base: stub.base.clone(),
        };
        let error = handler.invoke(&kind_arg(), &firing()).await.unwrap_err();
        assert!(
            matches!(&error, HandlerError::Downstream(reason)
                if reason.contains("work-session/open at offset 16") && reason.contains("threshold")),
            "{error}"
        );
        assert_eq!(stub.read_count(CLOSED_FIRST), 1);
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn one_sensor_firing_reads_closed_after_the_open_read_fails() {
        let (_, closed) = first_pages();
        let stub = super::super::listing_stub::serve_sequence(
            vec![],
            vec![
                (OPEN_FIRST, vec![closed.clone()]),
                (CLOSED_FIRST, vec![closed]),
            ],
        )
        .await;
        let client = Client::unstamped(reqwest::Client::builder()).unwrap();
        let handler = PacketBudgetPoll {
            client,
            jobs_base: stub.base.clone(),
        };
        let error = handler.invoke(&kind_arg(), &firing()).await.unwrap_err();
        assert!(
            matches!(&error, HandlerError::Downstream(reason)
                if reason.contains("work-session/open at offset 0") && reason.contains("status")),
            "{error}"
        );
        assert_eq!(stub.read_count(OPEN_FIRST), 1);
        assert_eq!(stub.read_count(CLOSED_FIRST), 1);
        assert!(stub.writes().is_empty());
    }

    #[tokio::test]
    async fn one_sensor_firing_preserves_both_read_failures() {
        let (_, closed) = first_pages();
        let stub = super::super::listing_stub::serve_sequence(
            vec![],
            vec![(OPEN_FIRST, vec![closed]), (CLOSED_FIRST, vec![page()])],
        )
        .await;
        let client = Client::unstamped(reqwest::Client::builder()).unwrap();
        let handler = PacketBudgetPoll {
            client,
            jobs_base: stub.base.clone(),
        };
        let error = handler.invoke(&kind_arg(), &firing()).await.unwrap_err();
        assert!(
            matches!(&error, HandlerError::Downstream(reason)
                if reason.contains("work-session/open at offset 0") && reason.contains("status")
                    && reason.contains("work-session/closed at offset 0") && reason.contains("coverage")),
            "{error}"
        );
        assert_eq!(stub.read_count(OPEN_FIRST), 1);
        assert_eq!(stub.read_count(CLOSED_FIRST), 1);
        assert!(stub.writes().is_empty());
    }

    fn page() -> Value {
        json!({
            "event_kind": "jobs.job.updated",
            "status": "closed",
            "budget_bytes": 737280,
            "near_budget_from_bytes": 663552,
            "warning_band_from_bytes": 491520,
            "page": {"offset": 16, "limit": 16, "examined": 7, "has_more": false},
            "warning_band": 2,
            "near_budget": 1,
            "at_or_over_budget": 2,
        })
    }

    fn closed(body: &Value) -> Result<PacketBudgetCohort, String> {
        decode_page(
            &serde_json::to_vec(body).unwrap(),
            JobStatus::Closed,
            PAGE_LIMIT,
        )
    }

    #[test]
    fn accepts_disjoint_counts_for_the_requested_page() {
        let measured = closed(&page()).unwrap();
        assert_eq!(measured.status, JobStatus::Closed);
        assert_eq!(measured.page.offset, PAGE_LIMIT);
        assert_eq!(measured.page.examined, 7);
        assert_eq!(measured.warning_band, 2);
        assert_eq!(measured.near_budget, 1);
        assert_eq!(measured.at_or_over_budget, 2);
    }

    #[test]
    fn refuses_an_open_page_as_a_closed_measurement() {
        let mut old_service = page();
        old_service["status"] = json!("open");
        assert!(closed(&old_service).unwrap_err().contains("status"));
    }

    #[test]
    fn refuses_missing_and_overlapping_counts() {
        let mut body = page();
        body.as_object_mut().unwrap().remove("warning_band");
        assert!(closed(&body).unwrap_err().contains("warning_band"));
        body["warning_band"] = json!(5);
        assert!(closed(&body).unwrap_err().contains("disjoint"));
        body["warning_band"] = json!(u64::MAX);
        assert!(closed(&body).unwrap_err().contains("disjoint"));
    }

    #[test]
    fn refuses_a_short_nonterminal_or_wrong_page() {
        let mut body = page();
        body["page"]["has_more"] = json!(true);
        assert!(closed(&body).unwrap_err().contains("coverage"));
        body["page"]["examined"] = json!(PAGE_LIMIT);
        body["page"]["offset"] = json!(0);
        assert!(closed(&body).unwrap_err().contains("coverage"));
    }

    #[tokio::test]
    async fn reads_the_selected_real_page_and_refuses_an_oversize_response() {
        const PATH: &str = "/api/jobs?budget_cohort=true&kind=work-session&status=closed&partition=real&order=oldest&limit=16&offset=16";
        let mut large = page();
        large["padding"] = json!("x".repeat(MAX_BODY_BYTES));
        let stub =
            super::super::listing_stub::serve_sequence(vec![], vec![(PATH, vec![page(), large])])
                .await;
        let client = Client::unstamped(reqwest::Client::builder()).unwrap();

        let read = || {
            read_packet_budget_cohort(
                &client,
                &stub.base,
                "packet-size-test",
                "work-session",
                JobStatus::Closed,
                PAGE_LIMIT,
            )
        };
        assert_eq!(read().await.unwrap().page.examined, 7);
        let err = read().await.unwrap_err();
        assert!(err.to_string().contains("cohort page byte bound"), "{err}");
        assert_eq!(stub.read_count(PATH), 2);
        assert!(stub.writes().is_empty());
    }
}
