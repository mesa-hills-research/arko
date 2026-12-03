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
                "The turn failed. The request failed".to_string()
            ),
            (
                Some(remote::Level::Info),
                "This conversation can't go on, so your next message starts it over, without what was said before.".to_string()
            ),
        ]
    );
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
            "failed (The request failed)".to_string()
        )]
    );
    let worker = harness
        .feed
        .workers()
        .into_iter()
        .find(|worker| worker.id == "r1")
        .unwrap();
    assert_eq!(worker.last.as_deref(), Some("The request failed"));
    harness.crew.as_ref().unwrap().shutdown().await;
}
