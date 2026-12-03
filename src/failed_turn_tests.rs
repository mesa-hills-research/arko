// End-to-end tests of how a failed request shows, with the mock model. A
// request the provider refuses ends the turn, or the worker's run, and the
// transcript shows the error once. (Included in `main`'s tests, whose
// helpers they use.)

use crate::mock_model::{ModelServer, complete, tool_call};

/// The provider's answer to a request it refuses, which no retry gets past.
fn refused() -> String {
    let body = r#"{"error":{"message":"The request failed","type":"invalid_request_error"}}"#;
    format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// What the agent's runtime says of a request no retry gets past.
const MUST_CHANGE: &str =
    "Retrying won't fix this. The request, a credential or the configuration must change.";

/// The feed's notices of `agent`, as (level, text).
fn notices(feed: &remote::Feed, agent: &str) -> Vec<(Option<remote::Level>, String)> {
    feed.subscribe()
        .0
        .items
        .into_iter()
        .filter(|item| item.kind == remote::Kind::Notice && item.agent == agent)
        .map(|item| (item.level, item.text))
        .collect()
}

/// A turn whose request the provider refuses says so in one row, the
/// provider's words after "The turn failed.", and says what the next
/// message does.
#[tokio::test]
async fn a_failed_turn_shows_its_error_once() {
    let server = ModelServer::start(Arc::new(|_, _| Box::pin(async { refused() }))).await;
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Start.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Failed));
    assert_eq!(
        notices(&harness.feed, remote::MAIN_AGENT),
        [
            (
                Some(remote::Level::Error),
                format!("The turn failed. {MUST_CHANGE} The request failed")
            ),
            (
                Some(remote::Level::Info),
                "This conversation can't go on, so your next message starts it over, without what was said before.".to_string()
            ),
        ]
    );
}

/// A request the provider turns away for a moment and that goes through
/// when retried shows in one row, the provider's words and the retry.
#[tokio::test]
async fn a_retried_request_shows_in_one_row() {
    let server = ModelServer::start(Arc::new(|index, _| {
        Box::pin(async move {
            if index == 0 {
                let body = r#"{"error":{"message":"Rate limit reached for requests","type":"rate_limit_exceeded","code":"rate_limit_exceeded"}}"#;
                format!(
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else {
                complete("m1", "Done.")
            }
        })
    }))
    .await;
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Start.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    let notices = notices(&harness.feed, remote::MAIN_AGENT);
    assert_eq!(notices.len(), 1, "{notices:?}");
    let (level, text) = &notices[0];
    assert_eq!(*level, Some(remote::Level::Warn));
    assert!(
        text.starts_with("Rate limited. Rate limit reached for requests. Retrying in ")
            && text.ends_with(" s (attempt 1)"),
        "{text}"
    );
}

/// A worker's end can reach the transcript before its own events do. What
/// comes after it, a retry and the error that ended the run included,
/// leaves the failure's row as it is and doesn't show its error again.
#[tokio::test]
async fn a_worker_s_events_after_its_end_leave_its_failure_as_it_is() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let asked = Arc::new(AtomicUsize::new(0));
    let server = ModelServer::start(Arc::new(move |_, body: String| {
        let asked = asked.clone();
        Box::pin(async move {
            if body.contains("You are agent run r1") {
                let (status, body) = match asked.fetch_add(1, Ordering::SeqCst) {
                    0 => (
                        "429 Too Many Requests",
                        r#"{"error":{"message":"Rate limit reached for requests","type":"rate_limit_exceeded","code":"rate_limit_exceeded"}}"#,
                    ),
                    _ => (
                        "401 Unauthorized",
                        r#"{"error":{"message":"Incorrect API key provided","type":"invalid_request_error","code":"invalid_api_key"}}"#,
                    ),
                };
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nRetry-After: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else if body.contains("Started r1") {
                complete("m2", "r1 is counting.")
            } else {
                tool_call(
                    "m1",
                    crew::START_AGENT,
                    serde_json::json!({"agent": WORKER, "task": "Count the files."}),
                )
            }
        })
    }))
    .await;
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    // The events reach the feed only once the worker has ended.
    harness.open(false).unwrap();
    let mut events = harness.workflow().subscribe_events_lossless();
    let (_, printer) = harness.printer.take().unwrap();
    printer.abort();
    let _ = printer.await;
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("How many files?".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    let feed = harness.feed.clone();
    until(|| {
        feed.workers()
            .iter()
            .any(|worker| worker.state == remote::WorkerState::Failed)
    })
    .await;
    let failed = (
        Some(remote::Level::Error),
        format!("failed ({MUST_CHANGE} Incorrect API key provided)"),
    );
    assert_eq!(notices(&feed, "r1"), std::slice::from_ref(&failed));
    while let Some(event) = events.try_recv() {
        if event.agent_name != MAIN {
            feed.event(&event, Some("r1"));
        }
    }
    let retried = (
        Some(remote::Level::Warn),
        "Rate limited. Rate limit reached for requests. Retrying in 1 s (attempt 1)".to_string(),
    );
    assert_eq!(notices(&feed, "r1"), [failed, retried]);
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A worker whose request the provider refuses says so once in its own
/// transcript, and its line says the provider's words.
#[tokio::test]
async fn a_failed_worker_shows_its_error_once() {
    let server = ModelServer::start(Arc::new(move |_, body: String| {
        Box::pin(async move {
            if body.contains("You are agent run r1") {
                refused()
            } else if body.contains("call_m2") {
                complete("m3", "r1 failed.")
            } else if body.contains("Started r1") {
                tool_call(
                    "m2",
                    crew::WAIT_FOR_AGENTS,
                    serde_json::json!({"timeout_seconds": 10}),
                )
            } else {
                tool_call(
                    "m1",
                    crew::START_AGENT,
                    serde_json::json!({"agent": WORKER, "task": "Count the files."}),
                )
            }
        })
    }))
    .await;
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("How many files?".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(
        notices(&harness.feed, "r1"),
        [(
            Some(remote::Level::Error),
            format!("failed ({MUST_CHANGE} The request failed)")
        )]
    );
    let worker = harness
        .feed
        .workers()
        .into_iter()
        .find(|worker| worker.id == "r1")
        .unwrap();
    assert_eq!(
        worker.last.as_deref(),
        Some(format!("{MUST_CHANGE} The request failed").as_str())
    );
    harness.crew.as_ref().unwrap().shutdown().await;
}
