// Sessions started in a general folder, with the mock model: the agents'
// writes into its `.arko` wait in the approval tray, from a call and from
// code. (Included in `harness`'s tests, whose helpers they use.)

use crate::mock_model::{ModelServer, complete, tool_call};

/// A model that makes `call` (a tool and its arguments), then completes,
/// recording the bodies of its requests.
async fn model_calling(
    call: (&str, serde_json::Value),
    bodies: &Arc<Mutex<Vec<String>>>,
) -> ModelServer {
    let (tool, arguments) = (call.0.to_string(), call.1);
    let bodies = bodies.clone();
    ModelServer::start(Arc::new(move |_, body: String| {
        bodies.lock().unwrap().push(body.clone());
        let (tool, arguments) = (tool.clone(), arguments.clone());
        Box::pin(async move {
            if body.contains("call_g1") {
                complete("g2", "Done.")
            } else {
                tool_call("g1", &tool, arguments)
            }
        })
    }))
    .await
}

/// What the request after the call read of its result.
fn result_of_call(bodies: &Arc<Mutex<Vec<String>>>) -> String {
    let bodies = bodies.lock().unwrap();
    let body = bodies
        .iter()
        .find(|body| body.contains("call_g1"))
        .expect("a request after the call");
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == "call_g1")
        .and_then(|item| item["output"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// Answers the first request that comes to `feed`'s tray with `approve`,
/// and returns it.
fn answer_first(
    feed: &remote::Feed,
    approve: bool,
) -> tokio::task::JoinHandle<crate::approvals::ApprovalRequest> {
    let feed = feed.clone();
    tokio::spawn(async move {
        until(|| !feed.approvals().is_empty()).await;
        let request = feed.approvals()[0].clone();
        feed.answer_approvals(&crate::approvals::ApprovalAnswers {
            choices: vec![crate::approvals::ApprovalChoice {
                id: request.id.clone(),
                approve,
                option: false,
            }],
            words: None,
        });
        request
    })
}

async fn one_turn(harness: &mut Harness, inputs: &mut Inputs) {
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Write the notes.".into()), inputs),
    )
    .await
    .expect("the turn ended");
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(harness), "Done.");
}

/// In a session started in a general folder, the main agent's `write_file`
/// into the folder's `.arko` waits in the tray, and is written once the
/// user approves. Turned down, nothing is written, and the agent reads why.
#[tokio::test]
async fn the_main_agents_write_into_a_general_folders_arko_waits_for_the_user() {
    for approve in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let server = model_calling(
            (
                "write_file",
                serde_json::json!({"path": ".arko/skills/notes/SKILL.md", "content": "Steps.\n"}),
            ),
            &bodies,
        )
        .await;
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let workspace = harness.settings.workspace.clone();
        crate::arko_dir::general::tests::mark(&workspace);
        let answering = answer_first(&harness.feed, approve);
        one_turn(&mut harness, &mut inputs).await;
        let request = answering.await.unwrap();
        assert_eq!(request.approval.kind_word(), "File");
        assert_eq!(
            request.approval.name(),
            std::path::Path::new(".arko/skills/notes/SKILL.md")
                .display()
                .to_string()
        );
        let file = workspace.join(".arko/skills/notes/SKILL.md");
        let result = result_of_call(&bodies);
        if approve {
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "Steps.\n");
        } else {
            assert!(!file.exists());
            assert!(
                result.contains("The user chose not to let you write"),
                "{result}"
            );
        }
    }
}

/// A session started in a general folder says so once as it starts, new or
/// resumed, as a warning every front end shows. A project, and a chat, say
/// nothing.
#[tokio::test]
async fn a_session_in_a_general_folder_says_so_as_it_starts() {
    let warnings = |harness: &Harness| -> Vec<String> {
        harness
            .feed
            .subscribe()
            .0
            .items
            .iter()
            .filter(|item| item.kind == remote::Kind::Notice && item.level == Some(Level::Warn))
            .map(|item| item.text.clone())
            .collect()
    };
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    harness.banner(true, true);
    assert!(warnings(&harness).is_empty());

    let workspace = harness.settings.workspace.clone();
    crate::arko_dir::general::tests::mark(&workspace);
    let notice = format!(
        "{} is a general folder, not a project. What agents save for this project applies to every session started here, and the safety checks protect less. Consider starting Arko in the folder you're working on.",
        crate::arko_dir::general::shown(&workspace)
    );
    harness.banner(true, true);
    assert_eq!(warnings(&harness), std::slice::from_ref(&notice));
    harness.banner(false, false);
    assert_eq!(warnings(&harness), [notice.clone(), notice.clone()]);
    let items = harness.feed.subscribe().0.items;
    assert_eq!(
        items.last().map(|item| item.text.as_str()),
        Some(notice.as_str())
    );

    harness.settings.mode = Mode::Chat;
    harness.banner(true, true);
    assert_eq!(warnings(&harness).len(), 2);
}

/// In an ordinary project, the same write asks nothing.
#[tokio::test]
async fn a_write_into_a_projects_arko_asks_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
    let server = model_calling(
        (
            "write_file",
            serde_json::json!({"path": ".arko/notes.md", "content": "x"}),
        ),
        &bodies,
    )
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    one_turn(&mut harness, &mut inputs).await;
    assert!(harness.feed.approvals().is_empty());
    assert!(harness.settings.workspace.join(".arko/notes.md").is_file());
}

/// From code, a write into a general folder's `.arko` waits in the tray as
/// a call does, and goes on once the user approves. Turned down, it is
/// refused, and the run doesn't take the file for changed.
#[cfg(feature = "code-mode")]
#[tokio::test]
async fn from_code_a_write_into_a_general_folders_arko_waits_for_the_user() {
    for approve in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let server = model_calling(
            (
                crate::code_mode::RUN_CODE,
                serde_json::json!({
                    "code": "try { await tools.write_file({ path: '.arko/notes.md', content: 'from code' }); return 'written'; } catch (e) { return `refused ${e.refused}`; }",
                    "purpose": "write the notes",
                }),
            ),
            &bodies,
        )
        .await;
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        harness.run_code = Arc::new(crate::code_mode::RunCodeTool::new(
            crate::code_mode::file_tool_definitions(),
        ));
        harness.settings.tools = crate::code_mode::Tools::Both;
        let (main, worker) = {
            let settings = agent_settings_of(&harness);
            (
                agents::main_config(&settings).unwrap(),
                agents::worker_config(&settings).unwrap(),
            )
        };
        harness.main_config = main;
        harness.worker_config = worker;
        harness.session.save_settings(&harness.settings).unwrap();
        harness.open(false).unwrap();
        let workspace = harness.settings.workspace.clone();
        crate::arko_dir::general::tests::mark(&workspace);
        let answering = answer_first(&harness.feed, approve);
        one_turn(&mut harness, &mut inputs).await;
        assert_eq!(answering.await.unwrap().approval.kind_word(), "File");
        let result = result_of_call(&bodies);
        let notes = workspace.join(".arko/notes.md");
        if approve {
            assert_eq!(result, "written");
            assert_eq!(std::fs::read_to_string(&notes).unwrap(), "from code");
        } else {
            assert!(result.starts_with("refused true"), "{result}");
            assert!(!result.contains("may have changed"), "{result}");
            assert!(!notes.exists());
        }
    }
}
