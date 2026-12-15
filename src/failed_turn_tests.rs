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

/// What the agent's runtime says of a request no retry gets past, after
/// the error.
const NOT_RETRIED: &str = "It wasn't retried, since a retry would fail the same way.";

/// How the request [`refused`] answers reads.
fn refused_words() -> String {
    format!(
        "OpenAI request failed (invalid_request_error, status 400): The request failed. {NOT_RETRIED}"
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

/// A request the provider rejects shows its error once. The next message
/// can continue the turn in the same conversation.
#[tokio::test]
async fn a_turn_that_stops_at_a_rejected_request_shows_its_error_once() {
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
        [(Some(remote::Level::Error), format!("The turn stopped. {}", refused_words()))]
    );
    assert!(matches!(&harness.conversation, Conversation::Answered(run) if run.status == AgentRunStatus::Paused));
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
        text.starts_with("Rate limited. OpenAI request failed (rate_limit_exceeded, status 429): Rate limit reached for requests. Retrying in ")
            && text.ends_with(" s (attempt 1)"),
        "{text}"
    );
}

/// A worker's end can reach the transcript before its own events do. What
/// comes after it, a retry and the error that ended the run included,
/// leaves the failure's row as it is and doesn't show its error again.
#[tokio::test]
async fn a_worker_s_events_after_its_end_leave_its_error_as_it_is() {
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
            .any(|worker| worker.state == remote::WorkerState::Stopped)
    })
    .await;
    let stopped = (
        Some(remote::Level::Info),
        format!(
            "stopped (OpenAI request failed (invalid_api_key, status 401): Incorrect API key provided. {NOT_RETRIED})"
        ),
    );
    assert_eq!(notices(&feed, "r1"), std::slice::from_ref(&stopped));
    while let Some(event) = events.try_recv() {
        if event.agent_name != MAIN {
            feed.event(&event, Some("r1"));
        }
    }
    let retried = (
        Some(remote::Level::Warn),
        "Rate limited. OpenAI request failed (rate_limit_exceeded, status 429): Rate limit reached for requests. Retrying in 1 s (attempt 1)".to_string(),
    );
    assert_eq!(notices(&feed, "r1"), [stopped, retried]);
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A worker whose request the provider refuses says so once in its own
/// transcript, and its line says the provider's words.
#[tokio::test]
async fn a_worker_that_stops_at_a_rejected_request_shows_its_error_once() {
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
            Some(remote::Level::Info),
            format!("stopped ({})", refused_words())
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
        Some(ui::cut(&format!("stopped ({})", refused_words()), 160).as_str())
    );
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// The lines the terminal printed.
#[derive(Clone, Default)]
struct Printed(Arc<std::sync::Mutex<Vec<String>>>);

impl ui::Printer for Printed {
    fn print(&mut self, text: String) -> Result<(), ()> {
        crate::lock(&self.0).extend(text.lines().map(str::to_string));
        Ok(())
    }
}

impl Printed {
    /// All that was printed.
    fn text(&self) -> String {
        crate::lock(&self.0).join("\n")
    }

    /// The printed lines that hold `text`.
    fn with(&self, text: &str) -> Vec<String> {
        crate::lock(&self.0)
            .iter()
            .filter(|line| line.contains(text))
            .cloned()
            .collect()
    }
}

/// What OpenAI says when its policy refuses a request on the ChatGPT login.
const FLAGGED: &str = "This content was flagged for possible cybersecurity risk. If this seems wrong, try rephrasing your request. Otherwise, confirm that the access_programs.cyber parameter is set to the appropriate tier, and note that some cybersecurity requests are still limited, even when Daybreak is on.";

/// The stream of a request OpenAI's policy refuses, an error event after
/// the response started.
fn flagged() -> String {
    let event = serde_json::json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "code": "cyber_policy", "message": FLAGGED, "param": null},
        "sequence_number": 2,
    });
    format!("data: {event}\n\n")
}

/// How a request OpenAI's policy refused reads, wherever it shows.
fn flagged_words() -> String {
    format!(
        "OpenAI refused the request (cyber_policy): {FLAGGED} {NOT_RETRIED}"
    )
}

/// A turn whose request OpenAI's policy refuses mid-stream shows the
/// provider's words once, whole, with its code and without its body.
#[tokio::test]
async fn a_turn_refused_mid_stream_shows_the_reason_once() {
    let server = ModelServer::start(Arc::new(|_, _| Box::pin(async { flagged() }))).await;
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
    let printed = Printed::default();
    harness.output.attach(Box::new(printed.clone()));
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Review the proof.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Failed));
    // The terminal says it once, in one line.
    until(|| !printed.with(FLAGGED).is_empty()).await;
    let lines = printed.with(FLAGGED);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].ends_with(&flagged_words()), "{lines:?}");
    let notices = notices(&harness.feed, remote::MAIN_AGENT);
    assert_eq!(
        notices[0],
        (
            Some(remote::Level::Error),
            format!("The turn stopped. {}", flagged_words())
        ),
        "{notices:?}"
    );
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(server.heads().len(), 1, "not retried");
}

/// A worker whose request OpenAI's policy refuses mid-stream shows the
/// provider's words once in its transcript, and its lead is told them in
/// the same words.
#[tokio::test]
async fn a_worker_refused_mid_stream_shows_the_reason_once() {
    let bodies: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let kept = bodies.clone();
    let server = ModelServer::start(Arc::new(move |_, body: String| {
        let bodies = kept.clone();
        Box::pin(async move {
            crate::lock(&bodies).push(body.clone());
            if body.contains("You are agent run r1") {
                flagged()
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
                    serde_json::json!({"agent": WORKER, "task": "Review the proof."}),
                )
            }
        })
    }))
    .await;
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
    let printed = Printed::default();
    harness.output.attach(Box::new(printed.clone()));
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Review it.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    let words = flagged_words();
    // The terminal says it once, in one line.
    until(|| !printed.with(FLAGGED).is_empty()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let lines = printed.with(FLAGGED);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains(&format!("r1 stopped ({words})")), "{lines:?}");
    assert_eq!(
        notices(&harness.feed, "r1"),
        [(Some(remote::Level::Info), format!("stopped ({words})"))]
    );
    // The lead reads the worker's error as the transcript says it.
    let told = crate::lock(&bodies)
        .iter()
        .find(|body| body.contains("call_m2"))
        .cloned()
        .unwrap();
    assert!(told.contains(&words), "{told}");
    for wrapper in [
        "Agent error",
        "Task Execution Error",
        "status None",
        "code Some(",
        "cyber_policy\\\"",
    ] {
        assert!(!told.contains(wrapper), "{wrapper} in {told}");
    }
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A provider's long reason shows whole, its middle, its end, and its line
/// breaks included, in the transcript and in the terminal.
#[tokio::test]
async fn a_long_reason_shows_whole() {
    let reason = format!(
        "{}\nDo this in the middle: set the tier.\n{}End of provider message.",
        "The provider explains at length why it refused. ".repeat(30),
        "It goes on explaining. ".repeat(40)
    );
    assert!(reason.chars().count() > 2_000);
    let event = serde_json::json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "code": "cyber_policy", "message": reason},
    });
    let server = ModelServer::start(Arc::new(move |_, _| {
        let event = event.clone();
        Box::pin(async move { format!("data: {event}\n\n") })
    }))
    .await;
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
    let printed = Printed::default();
    harness.output.attach(Box::new(printed.clone()));
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Review the proof.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Failed));
    let reason = reason.trim_end();
    let (_, row) = &notices(&harness.feed, remote::MAIN_AGENT)[0];
    assert!(row.contains(reason), "{row}");
    until(|| printed.text().contains("End of provider message.")).await;
    let text = printed.text();
    assert!(text.contains(reason), "{text}");
    assert_eq!(text.matches("End of provider message.").count(), 1, "{text}");
}

/// The mock catalog offers `programs` on Sol and Luna, and standard on Astra.
fn catalog_reply(programs: serde_json::Value) -> String {
    let body = serde_json::json!({"models": [
        {"slug": "gpt-6-sol", "available_access_programs": {"cyber": programs}},
        {"slug": "gpt-6.3-astra", "available_access_programs": {"cyber": ["standard"]}},
        {"slug": "gpt-6-luna", "available_access_programs": {"cyber": programs}},
    ]})
    .to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The Responses requests' bodies, the catalog's request left out.
type Bodies = Arc<std::sync::Mutex<Vec<String>>>;

/// A server whose catalog lists `programs` for gpt-6-luna, and whose model
/// starts a worker, waits for it, and answers.
async fn daybreak_server(programs: serde_json::Value) -> (ModelServer, Bodies) {
    let bodies: Bodies = Arc::default();
    let kept = bodies.clone();
    let server = ModelServer::start(Arc::new(move |_, body: String| {
        let (bodies, programs) = (kept.clone(), programs.clone());
        Box::pin(async move {
            if body.is_empty() {
                return catalog_reply(programs);
            }
            crate::lock(&bodies).push(body.clone());
            if body.contains("You are agent run r1") {
                complete("w1", "Reviewed.")
            } else if body.contains("call_m2") {
                complete("m3", "Done.")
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
                    serde_json::json!({"agent": WORKER, "task": "Review the proof."}),
                )
            }
        })
    }))
    .await;
    (server, bodies)
}

/// `/daybreak on` has the main agent's and the workers' requests on the
/// ChatGPT login ask for Daybreak where the catalog offers it, and is kept
/// for the next session. Off, they ask for the standard treatment.
#[tokio::test]
async fn daybreak_reaches_the_main_agent_and_its_workers() {
    for on in [true, false] {
        let (server, bodies) =
            daybreak_server(serde_json::json!(["standard", "daybreak_blue"])).await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) =
            harness(temp.path(), server.chatgpt_client(), true);
        harness.daybreak_at_start().await;
        if on {
            harness.daybreak_command("on");
        }
        assert_eq!(crate::daybreak::read(&harness.root).on, on);
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Review it.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        let program = if on { "daybreak_blue" } else { "standard" };
        let field = format!(r#""access_programs":{{"cyber":"{program}"}}"#);
        let bodies = crate::lock(&bodies).clone();
        assert!(bodies.len() >= 4, "{}", bodies.len());
        assert!(bodies.iter().all(|body| body.contains(&field)), "{field}");
        assert!(bodies.iter().any(|body| body.contains("You are agent run r1")));
        harness.crew.as_ref().unwrap().shutdown().await;
    }
}

/// An Astra worker goes without Daybreak even with the default on. A Sol
/// worker can have it with the default off. The main agent stays on Luna.
#[tokio::test]
async fn a_worker_uses_its_own_models_daybreak_setting() {
    for (worker, commands, main_program, worker_program) in [
        ("gpt-6.3-astra", ["astra off", "on"], "daybreak_blue", "standard"),
        ("gpt-6-sol", ["gpt-6-sol on", "off"], "standard", "daybreak_blue"),
    ] {
        let (server, bodies) = daybreak_server(serde_json::json!(["standard", "daybreak_blue"])).await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
        harness.providers.openai_auth.set(Some(providers::OpenAiAuth::ChatGpt));
        harness.daybreak_at_start().await;
        harness.model_command(&format!("worker {worker}"));
        for command in commands {
            harness.daybreak_command(command);
        }
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Review it.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        let bodies = crate::lock(&bodies).clone();
        assert!(bodies.iter().any(|body| body.contains("You are agent run r1")));
        for body in bodies {
            let (model, program) = if body.contains("You are agent run r1") {
                (worker, worker_program)
            } else {
                ("gpt-6-luna", main_program)
            };
            let request: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(request["model"], model);
            assert_eq!(request["access_programs"]["cyber"], program);
        }
        harness.crew.as_ref().unwrap().shutdown().await;
    }
}

/// The web page and the terminal get the same settings and the models
/// offering Daybreak on the current login, also after reopening.
#[tokio::test]
async fn daybreak_lists_the_default_model_settings_and_catalog() {
    let (server, bodies) = daybreak_server(serde_json::json!(["standard", "daybreak_blue"])).await;
    let temp = tempfile::tempdir().unwrap();
    let (mut first, mut inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
    first.providers.openai_auth.set(Some(providers::OpenAiAuth::ChatGpt));
    first.daybreak_at_start().await;
    for command in [
        "/daybreak",
        "/daybreak gpt-6-sol on",
        "/daybreak astra off",
        "/daybreak on",
        "/daybreak",
    ] {
        first.run_command(command, Source::Web, Phase::Idle, &mut inputs, Reply::default(), false).await;
    }
    assert!(has(
        &first.feed,
        "output",
        "Daybreak is off by default.\nOffered on this login: gpt-6-luna, gpt-6-sol",
        ""
    ));
    let listing = "Daybreak is on by default.\ngpt-6-sol: on\ngpt-6.3-astra: off\nOffered on this login: gpt-6-luna, gpt-6-sol";
    assert!(has(&first.feed, "output", listing, ""));
    let (mut next, _, _) = harness(temp.path(), server.chatgpt_client(), true);
    next.providers.openai_auth.set(Some(providers::OpenAiAuth::ChatGpt));
    next.daybreak_at_start().await;
    assert_eq!(crate::daybreak::describe(&next.client).await, listing);
    assert!(next.client.daybreak().enabled_for("gpt-6-luna"));
    assert!(!next.client.daybreak().enabled_for("gpt-6.3-astra"));
    next.daybreak_command("astra default");
    assert!(next.client.daybreak().enabled_for("gpt-6.3-astra"));
    assert!(crate::lock(&bodies).is_empty());
}

#[tokio::test]
async fn daybreak_distinguishes_no_offers_from_no_catalog_or_login() {
    let (server, _) = daybreak_server(serde_json::json!(["standard"])).await;
    assert_eq!(
        crate::daybreak::describe(&server.chatgpt_client()).await,
        "Daybreak is off by default.\nThis login offers Daybreak on no models."
    );
    let refused = ModelServer::start(Arc::new(|_, _| Box::pin(async { refused() }))).await;
    assert_eq!(
        crate::daybreak::describe(&refused.chatgpt_client()).await,
        "Daybreak is off by default.\nCouldn't check which models offer Daybreak."
    );
    assert_eq!(
        crate::daybreak::describe(&server.client()).await,
        "Daybreak is off by default.\nThis session doesn't use a ChatGPT login."
    );
}

/// With Daybreak on, a model whose catalog lists no Daybreak program ends
/// the turn before its request is sent, and says what to do.
#[tokio::test]
async fn a_model_without_daybreak_says_what_to_do() {
    let (server, bodies) = daybreak_server(serde_json::json!(["standard"])).await;
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
    harness.daybreak_at_start().await;
    harness.daybreak_command("luna on");
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Review it.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Failed));
    assert!(crate::lock(&bodies).is_empty(), "nothing was sent");
    let notices = notices(&harness.feed, remote::MAIN_AGENT);
    assert_eq!(
        notices[0],
        (
            Some(remote::Level::Error),
            String::from(
                "The turn stopped. Daybreak isn't available for gpt-6-luna on this ChatGPT login, so the request wasn't sent. Turn Daybreak off, or choose a model that offers it."
            )
        ),
        "{notices:?}"
    );
}

/// With Daybreak on, a model the catalog doesn't confirm Daybreak for is
/// said once, and its requests go without it.
#[tokio::test]
async fn an_unconfirmed_model_is_said_once_in_the_transcript() {
    let (server, bodies) = daybreak_server(serde_json::json!([])).await;
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
    let printed = Printed::default();
    harness.output.attach(Box::new(printed.clone()));
    harness.daybreak_at_start().await;
    harness.daybreak_command("on");
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Review it.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    let said = crate::daybreak::unconfirmed("gpt-6-luna");
    until(|| !printed.with(&said).is_empty()).await;
    let notices: Vec<_> = notices(&harness.feed, remote::MAIN_AGENT)
        .into_iter()
        .filter(|(_, text)| text.starts_with("Daybreak"))
        .collect();
    assert_eq!(notices, [(Some(remote::Level::Warn), said.clone())]);
    assert_eq!(printed.with(&said).len(), 1);
    assert!(
        crate::lock(&bodies)
            .iter()
            .all(|body| !body.contains("access_programs"))
    );
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// Opening a session reads the Daybreak setting off the runtime's threads,
/// so a slow read holds up no other task.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_slow_setting_read_holds_up_no_other_task() {
    let temp = tempfile::tempdir().unwrap();
    let (harness, _inputs, _sender) = harness(temp.path(), arko_ai::LLMClient::new(), true);
    std::fs::create_dir_all(&harness.root).unwrap();
    // A pipe, whose read waits until something writes to it.
    let file = harness.root.join("daybreak.json");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&file)
            .status()
            .unwrap()
            .success()
    );
    let (ticked, tick) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let on_time = tick.recv_timeout(Duration::from_millis(700)).is_ok();
        std::fs::write(file, r#"{"on":true}"#).unwrap();
        on_time
    });
    let timer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = ticked.send(());
    });
    // On the runtime's one worker, beside the timer.
    let harness = tokio::spawn(async move {
        harness.daybreak_at_start().await;
        harness
    })
    .await
    .unwrap();
    timer.await.unwrap();
    assert!(writer.join().unwrap(), "the read held up the timer");
    assert!(harness.client.daybreak().enabled());
}

/// The notice of an unconfirmed model holds up no other task while the
/// terminal takes its time to print it.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_slow_terminal_holds_up_no_other_task() {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// A terminal that prints the notice once the timer has gone off, or
    /// gives up after 700 ms, and says which.
    struct Slow {
        printing: tokio::sync::mpsc::UnboundedSender<()>,
        ticked: std::sync::mpsc::Receiver<()>,
        on_time: Arc<AtomicBool>,
    }
    impl ui::Printer for Slow {
        fn print(&mut self, text: String) -> Result<(), ()> {
            if text.contains("Daybreak couldn't be confirmed") {
                let _ = self.printing.send(());
                let on_time = self.ticked.recv_timeout(Duration::from_millis(700)).is_ok();
                self.on_time.store(on_time, Ordering::SeqCst);
            }
            Ok(())
        }
    }
    let (server, _bodies) = daybreak_server(serde_json::json!([])).await;
    let temp = tempfile::tempdir().unwrap();
    let (harness, _inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
    let (printing, mut started) = tokio::sync::mpsc::unbounded_channel();
    let (ticked, tick) = std::sync::mpsc::channel();
    let on_time = Arc::new(AtomicBool::new(false));
    harness.output.attach(Box::new(Slow {
        printing,
        ticked: tick,
        on_time: on_time.clone(),
    }));
    let timer = tokio::spawn(async move {
        let _ = started.recv().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = ticked.send(());
    });
    harness.daybreak_at_start().await;
    harness.client.daybreak().set_enabled(true);
    // A request of its own, so only the notice prints meanwhile.
    let model = providers::resolve_model("luna").unwrap();
    let mut conversation = arko_ai::Conversation::new(model);
    conversation.add_user_message("Review it.");
    harness
        .client
        .generate_text(&conversation, arko_ai::GenerationConfig::default())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), timer)
        .await
        .unwrap()
        .unwrap();
    until(|| on_time.load(Ordering::SeqCst)).await;
}
