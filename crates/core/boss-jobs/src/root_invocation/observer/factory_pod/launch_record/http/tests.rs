//! The HTTP launch lookup against loopback doubles of the route, and, with
//! the `postgres` feature, against the REAL route behind the REAL credential
//! doors and machine gate on a private TestDb (never production).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use boss_core::actor::ActorId;
use boss_core::job::JobId;
use serde_json::json;

use super::super::super::launch::{FACTORY_LOOP_ADAPTER, factory_pod_name};
use super::super::launcher_of;
use super::*;
use crate::root_invocation::RootBinding;

const CREDENTIAL: &str = "fixture-observer-credential-0123456789abcdef0123456789abcdef";

/// Long enough that a loaded gate drive is never read as a route that did
/// not answer (backlog ec131700): only the deadline tests want one to lapse.
const PATIENT: StdDuration = StdDuration::from_secs(60);

type Answer = Arc<dyn Fn() -> Response + Send + Sync>;
/// Every request a double received: method, path with query, headers.
type Log = Arc<Mutex<Vec<(Method, String, HeaderMap)>>>;

/// A route double: every request is remembered and given `answer`. A
/// fallback, not a `.route(`, so the request-latency inventory never counts
/// it.
async fn double(answer: Answer) -> (String, Log) {
    let seen: Log = Arc::default();
    let log = seen.clone();
    let app = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        log.lock().unwrap().push((method, uri.to_string(), headers));
        let resp = answer();
        async move { resp }
    });
    (serve(app).await, seen)
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn lookup(base: &str, timeout: StdDuration) -> HttpLaunchRecords {
    HttpLaunchRecords::new(base, CREDENTIAL, timeout).expect("a lookup")
}

fn asked() -> Uuid {
    Uuid::from_u128(20)
}

fn record(invocation: Uuid) -> LaunchRecord {
    let binding = RootBinding {
        actor: ActorId::RegisteredAgent("agent-fixture-root".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation,
        adapter: FACTORY_LOOP_ADAPTER.into(),
    };
    LaunchRecord {
        launcher: launcher_of(FACTORY_LOOP_ADAPTER),
        pod_name: factory_pod_name(&binding),
        binding,
        pod_uid: Uuid::from_u128(30),
    }
}

fn recorded(about: Uuid, record: &LaunchRecord) -> Value {
    json!({ "outcome": "recorded", "invocation": about, "launch": record })
}

/// An answer of the route's that carries no record.
fn word(outcome: &str, about: Uuid) -> Value {
    json!({ "outcome": outcome, "invocation": about, "why": "the route's reason" })
}

/// What the lookup comes to when the route answers `status` with `body`.
async fn told(status: StatusCode, body: Value) -> Result<Option<LaunchRecord>, LaunchRefusal> {
    let (base, _) = double(Arc::new(move || {
        (status, axum::Json(body.clone())).into_response()
    }))
    .await;
    lookup(&base, PATIENT).launch(asked()).await
}

/// The cause, when the lookup came to nothing it could read.
fn unread(case: &str, answer: Result<Option<LaunchRecord>, LaunchRefusal>) -> String {
    match answer {
        Err(LaunchRefusal::Unread(why)) => {
            assert!(!why.contains(CREDENTIAL), "{case}: {why}");
            why
        }
        other => panic!("{case}: expected Unread, got {other:?}"),
    }
}

#[tokio::test]
async fn it_asks_about_one_invocation_presenting_only_the_observer_credential() {
    let kept = record(asked());
    let answer = recorded(asked(), &kept);
    let (base, log) = double(Arc::new(move || axum::Json(answer.clone()).into_response())).await;
    // A trailing slash on the base is the caller's spelling, not a new path.
    let got = lookup(&format!("{base}/"), PATIENT).launch(asked()).await;
    assert_eq!(got, Ok(Some(kept)));
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "exactly one request: {seen:?}");
    let (method, path, headers) = &seen[0];
    assert_eq!(method, Method::GET);
    assert_eq!(path, &format!("{LAUNCHES_PATH}?invocation={}", asked()));
    assert_eq!(
        headers
            .get(crate::observer_credential::HEADER)
            .and_then(|v| v.to_str().ok()),
        Some(CREDENTIAL)
    );
    // Isolated from the roots it reports on (89530c55): no estate token, no
    // asserted user, no other credential.
    let others: Vec<&str> = headers
        .keys()
        .map(|k| k.as_str())
        .filter(|k| k.starts_with("x-boss-") && *k != crate::observer_credential::HEADER)
        .collect();
    assert!(others.is_empty(), "other identities rode along: {others:?}");
    assert!(headers.get("authorization").is_none());
}

#[tokio::test]
async fn no_record_an_unreadable_record_and_an_outage_are_three_answers() {
    let not_recorded = told(StatusCode::NOT_FOUND, word("not-recorded", asked())).await;
    assert_eq!(not_recorded, Ok(None));
    let malformed = told(
        StatusCode::INTERNAL_SERVER_ERROR,
        word("malformed", asked()),
    )
    .await;
    assert_eq!(malformed, Err(LaunchRefusal::Malformed));
    let down = told(
        StatusCode::SERVICE_UNAVAILABLE,
        word("unavailable", asked()),
    )
    .await;
    assert_eq!(down, Err(LaunchRefusal::Unavailable));
}

/// A refused observer knows nothing about the launch: it is never told there
/// was none, and the route's reason reaches whoever reads the report.
#[tokio::test]
async fn a_refusal_is_not_an_answer_about_the_launch() {
    for status in [
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
        StatusCode::UNPROCESSABLE_ENTITY,
    ] {
        let case = format!("refused on {status}");
        let refusal =
            json!({ "outcome": "refused", "why": "reads launches of another adapter only" });
        let why = unread(&case, told(status, refusal).await);
        assert!(why.contains(status.as_str()), "{case}: {why}");
        assert!(why.contains("of another adapter only"), "{case}: {why}");
    }
}

/// Each of the route's words counts on its own status only, and only about
/// the invocation asked for.
#[tokio::test]
async fn an_answer_on_another_status_or_about_another_invocation_is_unread() {
    let other = Uuid::from_u128(21);
    for (status, outcome) in [
        (StatusCode::NOT_FOUND, "not-recorded"),
        (StatusCode::INTERNAL_SERVER_ERROR, "malformed"),
        (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    ] {
        unread(outcome, told(status, word(outcome, other)).await);
        unread(outcome, told(StatusCode::OK, word(outcome, asked())).await);
        unread(outcome, told(status, json!({ "outcome": outcome })).await);
    }
    unread(
        "not-recorded from a failing store",
        told(
            StatusCode::SERVICE_UNAVAILABLE,
            word("not-recorded", asked()),
        )
        .await,
    );
    let kept = record(asked());
    for (case, status, body) in [
        (
            "another invocation's answer",
            StatusCode::OK,
            recorded(other, &kept),
        ),
        (
            "another invocation's record",
            StatusCode::OK,
            recorded(asked(), &record(other)),
        ),
        (
            "recorded on 404",
            StatusCode::NOT_FOUND,
            recorded(asked(), &kept),
        ),
        (
            "recorded without a record",
            StatusCode::OK,
            word("recorded", asked()),
        ),
    ] {
        unread(case, told(status, body).await);
    }
    // A record this build cannot read whole is not a record it half-reads.
    let mut newer = recorded(asked(), &kept);
    newer["launch"]["node"] = json!("w-1");
    unread("a field unknown here", told(StatusCode::OK, newer).await);
}

/// A gate, a proxy or a wrong address in front of the route: its 404 is not
/// "no launch", and nothing of its body is quoted.
#[tokio::test]
async fn an_answer_that_is_not_the_routes_is_unread_and_not_quoted() {
    for status in [
        StatusCode::OK,
        StatusCode::UNAUTHORIZED,
        StatusCode::NOT_FOUND,
        StatusCode::BAD_GATEWAY,
    ] {
        let case = format!("foreign {status}");
        let body = json!({ "error": "FOREIGN-BODY-TEXT" });
        let why = unread(&case, told(status, body).await);
        assert!(why.contains(status.as_str()), "{case}: {why}");
        assert!(!why.contains("FOREIGN-BODY-TEXT"), "{case}: {why}");
        let (base, _) = double(Arc::new(move || {
            (status, "FOREIGN-BODY-TEXT").into_response()
        }))
        .await;
        let why = unread(&case, lookup(&base, PATIENT).launch(asked()).await);
        assert!(!why.contains("FOREIGN-BODY-TEXT"), "{case}: {why}");
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed_so_the_credential_goes_nowhere_else() {
    let answer = recorded(asked(), &record(asked()));
    let (elsewhere, elsewhere_log) =
        double(Arc::new(move || axum::Json(answer.clone()).into_response())).await;
    let target = format!("{elsewhere}{LAUNCHES_PATH}?invocation={}", asked());
    let (base, _) = double(Arc::new(move || {
        (
            StatusCode::TEMPORARY_REDIRECT,
            [(axum::http::header::LOCATION, target.clone())],
        )
            .into_response()
    }))
    .await;
    let why = unread("redirect", lookup(&base, PATIENT).launch(asked()).await);
    assert!(why.contains("307"), "{why}");
    assert!(
        elsewhere_log.lock().unwrap().is_empty(),
        "the redirect's target received the credential"
    );
}

/// Read no further than the bound, whether or not the length is declared,
/// though what arrives first says the launch was never made.
#[tokio::test]
async fn a_body_larger_than_any_answer_of_the_routes_is_refused_however_it_is_sent() {
    let mut padded = word("not-recorded", asked());
    padded["why"] = json!("x".repeat(MAX_ANSWER_BYTES));
    let padded = Bytes::from(padded.to_string());
    let whole = padded.clone();
    let (declared, _) = double(Arc::new(move || {
        (StatusCode::NOT_FOUND, whole.clone()).into_response()
    }))
    .await;
    let (streamed, _) = double(Arc::new(move || {
        let padded = padded.clone();
        let chunks: Vec<_> = (0..padded.len())
            .step_by(1024)
            .map(|at| Ok::<_, std::io::Error>(padded.slice(at..padded.len().min(at + 1024))))
            .collect();
        (
            StatusCode::NOT_FOUND,
            Body::from_stream(futures::stream::iter(chunks)),
        )
            .into_response()
    }))
    .await;
    for (case, base) in [("declared", declared), ("streamed", streamed)] {
        let why = unread(case, lookup(&base, PATIENT).launch(asked()).await);
        assert!(why.contains("larger than"), "{case}: {why}");
    }
}

/// The deadline covers the whole answer: a server that never speaks, and one
/// that stops half way through its body.
#[tokio::test]
async fn a_hanging_server_is_unread_within_the_deadline() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = format!("http://{}", listener.local_addr().unwrap());
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            let (conn, _) = listener.accept().await.unwrap();
            open.push(conn);
        }
    });
    let (stalled, _) = double(Arc::new(|| {
        use futures::StreamExt;
        let first = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"{"))]);
        (
            StatusCode::NOT_FOUND,
            Body::from_stream(first.chain(futures::stream::pending())),
        )
            .into_response()
    }))
    .await;
    for (case, base) in [("silent", silent), ("stalled", stalled)] {
        let lookup = lookup(&base, StdDuration::from_millis(200));
        let answer = tokio::time::timeout(PATIENT, lookup.launch(asked()))
            .await
            .unwrap_or_else(|_| panic!("{case}: the lookup outlived its deadline"));
        unread(case, answer);
    }
    held.abort();
}

#[tokio::test]
async fn an_unreachable_jobs_api_is_unread_and_never_names_the_credential() {
    // Held, not released, so no other bind(0) can be handed it meanwhile.
    let dark = boss_testing::dark_port();
    let lookup = lookup(&dark.base, PATIENT);
    unread("unreachable", lookup.launch(asked()).await);
    assert!(!format!("{lookup:?}").contains(CREDENTIAL), "{lookup:?}");
}

#[test]
fn a_lookup_is_not_built_on_a_credential_it_could_not_present_or_without_a_deadline() {
    let base = "http://127.0.0.1:1";
    let built =
        |credential: &str, timeout| HttpLaunchRecords::new(base, credential, timeout).map(|_| ());
    assert_eq!(built("", PATIENT), Err(DoorUnbuilt::NoCredential));
    assert_eq!(
        built("line\nbreak", PATIENT),
        Err(DoorUnbuilt::CredentialNotAHeader)
    );
    assert_eq!(
        built(CREDENTIAL, StdDuration::ZERO),
        Err(DoorUnbuilt::NoDeadline)
    );
    assert_eq!(built(CREDENTIAL, PATIENT), Ok(()));
}

// THE LIST (design 3c174524 D1 and D2): every page, or an error.

fn page(after: Option<u128>, unfinished: &[u128], cut: bool) -> (StatusCode, Value) {
    let ids: Vec<Uuid> = unfinished.iter().copied().map(Uuid::from_u128).collect();
    let answer = json!({
        "outcome": "listed",
        "adapter": FACTORY_LOOP_ADAPTER,
        "after": after.map(Uuid::from_u128),
        "unfinished": ids,
        "cut": cut,
    });
    (StatusCode::OK, answer)
}

/// What the list comes to when the route gives `answers` in turn, and what
/// it was asked. One request more than there are answers is a 500.
async fn listed(answers: Vec<(StatusCode, Value)>) -> (Result<Vec<Uuid>, LaunchRefusal>, Log) {
    let (got, log, _) = listed_telling_pages(answers).await;
    (got, log)
}

/// [`listed`], and how many pages it told of.
async fn listed_telling_pages(
    answers: Vec<(StatusCode, Value)>,
) -> (Result<Vec<Uuid>, LaunchRefusal>, Log, usize) {
    let answers = Mutex::new(answers.into_iter());
    let (base, log) = double(Arc::new(move || {
        let next = answers.lock().unwrap().next();
        next.map_or_else(
            || StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            |(status, body)| (status, axum::Json(body)).into_response(),
        )
    }))
    .await;
    let pages = AtomicUsize::new(0);
    let paged = || {
        pages.fetch_add(1, Ordering::SeqCst);
    };
    let got = lookup(&base, PATIENT).unfinished(&paged).await;
    (got, log, pages.into_inner())
}

/// Each page that more follow is told of, and no page that ends the list,
/// breaks it off or could go on for ever: those are the list's own outcome.
#[tokio::test]
async fn a_page_is_told_only_while_the_list_goes_on() {
    for (case, answers, told) in [
        ("one whole page", vec![page(None, &[1], false)], 0),
        (
            "three pages",
            vec![
                page(None, &[1], true),
                page(Some(1), &[2], true),
                page(Some(2), &[3], false),
            ],
            2,
        ),
        (
            "broken off",
            vec![
                page(None, &[1], true),
                (StatusCode::SERVICE_UNAVAILABLE, Value::Null),
            ],
            1,
        ),
        (
            "the same page again",
            vec![page(None, &[1], true), page(Some(1), &[1], true)],
            1,
        ),
        ("cut with nothing listed", vec![page(None, &[], true)], 0),
    ] {
        assert_eq!(listed_telling_pages(answers).await.2, told, "{case}");
    }
}

#[tokio::test]
async fn the_list_is_every_page_until_one_is_not_cut() {
    let (got, log) = listed(vec![
        page(None, &[1, 2], true),
        page(Some(2), &[3], true),
        page(Some(3), &[], false),
    ])
    .await;
    assert_eq!(got, Ok([1, 2, 3].map(Uuid::from_u128).to_vec()));
    let seen = log.lock().unwrap().clone();
    let asked: Vec<&str> = seen.iter().map(|(_, path, _)| path.as_str()).collect();
    let on = |id| {
        format!(
            "{LAUNCHES_PATH}?list=unfinished&after={}",
            Uuid::from_u128(id)
        )
    };
    let first = format!("{LAUNCHES_PATH}?list=unfinished");
    assert_eq!(asked, [first, on(2), on(3)]);
    for (method, _, headers) in &seen {
        assert_eq!(method, Method::GET);
        let identities: Vec<&str> = headers
            .keys()
            .map(|name| name.as_str())
            .filter(|name| name.starts_with("x-boss-") || *name == "authorization")
            .collect();
        assert_eq!(identities, [crate::observer_credential::HEADER]);
    }
    // An adapter with nothing unfinished is a whole answer too.
    assert_eq!(listed(vec![page(None, &[], false)]).await.0, Ok(vec![]));
}

/// A launch missing from the list ends its watch, so the pages that did
/// arrive are never handed over as the list.
#[tokio::test]
async fn a_list_that_breaks_off_is_no_list() {
    let refused = json!({ "outcome": "refused", "why": "after names no launch" });
    let down = json!({ "outcome": "unavailable", "why": "the route's reason" });
    let (got, _) = listed(vec![
        page(None, &[1], true),
        (StatusCode::SERVICE_UNAVAILABLE, down),
    ])
    .await;
    assert_eq!(got, Err(LaunchRefusal::Unavailable));
    let mut uncut = page(Some(1), &[2], false);
    uncut.1.as_object_mut().unwrap().remove("cut");
    let mut unplaced = page(None, &[2], false);
    unplaced.1.as_object_mut().unwrap().remove("after");
    let mut other_adapter = page(Some(1), &[], false);
    other_adapter.1["adapter"] = json!("app-conversation");
    let mut unreadable = page(Some(1), &[2], false);
    unreadable.1["unfinished"][0] = json!("no uuid");
    let mut on_an_error = page(Some(1), &[2], false);
    on_an_error.0 = StatusCode::BAD_GATEWAY;
    let mut padded = page(Some(1), &[], false);
    padded.1["zz"] = json!("x".repeat(MAX_ANSWER_BYTES));
    for (case, second, says) in [
        (
            "refused",
            (StatusCode::UNPROCESSABLE_ENTITY, refused),
            "after names no launch",
        ),
        (
            "foreign",
            (StatusCode::NOT_FOUND, json!({ "error": "FOREIGN" })),
            "404",
        ),
        ("no answer", (StatusCode::OK, Value::Null), "200"),
        ("whether it was cut is not said", uncut, "200"),
        ("where it starts is not said", unplaced, "200"),
        ("another place's page", page(None, &[2], false), "200"),
        ("another adapter's page", other_adapter, "200"),
        ("an id that is none", unreadable, "200"),
        ("a page on an error status", on_an_error, "502"),
        ("a page past the bound", padded, "larger than"),
        ("cut with nothing listed", page(Some(1), &[], true), "cut"),
        ("the same page again", page(Some(1), &[1], true), "twice"),
    ] {
        let (got, log) = listed(vec![page(None, &[1], true), second]).await;
        let why = unread(case, got.map(|_| None));
        assert!(why.contains(says), "{case}: {why}");
        assert!(!why.contains("FOREIGN"), "{case}: {why}");
        assert!(
            why.contains(&format!("after={}", Uuid::from_u128(1))),
            "{case}: {why}"
        );
        assert_eq!(log.lock().unwrap().len(), 2, "{case}");
    }
    // Nor is a first page that cannot go on asked for again.
    let (got, log) = listed(vec![page(None, &[], true)]).await;
    unread("cut before the first launch", got.map(|_| None));
    assert_eq!(log.lock().unwrap().len(), 1);
}

/// The real route, doors and machine gate in `enforce`, over a real
/// PostgreSQL (TestDb): the observer is told over HTTP what the store itself
/// answers, so the loop cannot tell which of the two it was given.
#[cfg(feature = "postgres")]
mod against_the_route {
    use super::super::super::postgres::{MOST_UNFINISHED_LISTED, PgLaunchRecords};
    use super::super::super::route::tests::{
        OBSERVER_CREDENTIAL, composed, insert_malformed, kept, launch,
    };
    use super::*;
    use boss_testing::TestDb;

    #[tokio::test]
    async fn the_lookup_answers_what_the_store_answers() {
        let db = TestDb::new().await;
        kept(&db, &launch(20, 30)).await;
        insert_malformed(&db, &launch(21, 31)).await;
        let base = serve(composed(&db)).await;
        let over_http = HttpLaunchRecords::new(&base, OBSERVER_CREDENTIAL, PATIENT).unwrap();
        let store = PgLaunchRecords::new(db.pool.clone());
        for (invocation, expected) in [
            (20, Ok(Some(launch(20, 30)))),
            (21, Err(LaunchRefusal::Malformed)),
            (22, Ok(None)),
        ] {
            let id = Uuid::from_u128(invocation);
            assert_eq!(store.launch(id).await, expected, "the store, {invocation}");
            assert_eq!(over_http.launch(id).await, expected, "HTTP, {invocation}");
        }
        db.pool.close().await;
        for invocation in [20, 22] {
            let id = Uuid::from_u128(invocation);
            assert_eq!(store.launch(id).await, Err(LaunchRefusal::Unavailable));
            assert_eq!(over_http.launch(id).await, Err(LaunchRefusal::Unavailable));
        }
    }

    /// One launch more than a page holds: the second page is asked for and
    /// the list is whole. A store that is down is never an empty one.
    #[tokio::test]
    async fn the_list_is_whole_over_the_routes_own_pages() {
        let db = TestDb::new().await;
        let base = serve(composed(&db)).await;
        let over_http = HttpLaunchRecords::new(&base, OBSERVER_CREDENTIAL, PATIENT).unwrap();
        assert_eq!(over_http.unfinished(&|| ()).await, Ok(vec![]));
        let ids = 1_000..=1_000 + MOST_UNFINISHED_LISTED as u128;
        for id in ids.clone() {
            kept(&db, &launch(id, id + 10_000)).await;
        }
        let listed = over_http.unfinished(&|| ()).await.unwrap();
        assert_eq!(listed.len(), MOST_UNFINISHED_LISTED + 1);
        assert_eq!(listed, ids.map(Uuid::from_u128).collect::<Vec<_>>());
        db.pool.close().await;
        assert_eq!(
            over_http.unfinished(&|| ()).await,
            Err(LaunchRefusal::Unavailable)
        );
    }

    /// The gate's own 401 is not the route's answer: an observer whose
    /// credential no slot holds is not told the launch was never made.
    #[tokio::test]
    async fn a_credential_no_slot_holds_is_unread() {
        let db = TestDb::new().await;
        kept(&db, &launch(20, 30)).await;
        let base = serve(composed(&db)).await;
        for invocation in [asked(), Uuid::from_u128(22)] {
            let why = unread(
                "unknown credential",
                lookup(&base, PATIENT).launch(invocation).await,
            );
            assert!(why.contains("401"), "{why}");
        }
    }
}
