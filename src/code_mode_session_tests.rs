// Sessions whose agents run code (`--tools both`), with the mock model, and
// the gate as a session has it: the outside-access hook, the command guard
// and the approval policy. Each gate test fails if a call from code skips
// the gate. (Included in `harness`'s tests, whose helpers they use.)

use crate::code_mode::{RUN_CODE, Tools};
use crate::mock_model::{ModelServer, complete, tool_call};

/// A model that records the requests' bodies.
type Bodies = Arc<Mutex<Vec<String>>>;

/// Gives `harness` the session's shell and terminal tools and the
/// outside-access hook (off), its agents offered `tools`, and opens its
/// workflow. `change` changes the main agent's configuration first.
fn equip(
    harness: &mut Harness,
    tools: Tools,
    change: impl FnOnce(&mut arko_agents::AgentConfig),
) -> Managers {
    let shell = Shell::detect(WindowsShell::Cmd);
    let managers = Managers::open(&harness.session, &shell).unwrap();
    harness.tools = managers.tools(&shell, harness.handover.runs());
    harness.run_code = Arc::new(crate::code_mode::RunCodeTool::new(
        crate::code_mode::file_tool_definitions()
            .into_iter()
            .chain(harness.tools.iter().map(|tool| tool.definition())),
    ));
    harness.outside = Arc::new(outside::Outside::new(
        false,
        managers.list(),
        harness.settings.workspace.clone(),
    ));
    harness.settings.tools = tools;
    let (mut main, worker) = {
        let settings = agent_settings_of(harness);
        (
            agents::main_config(&settings).unwrap(),
            agents::worker_config(&settings).unwrap(),
        )
    };
    change(&mut main);
    harness.main_config = main;
    harness.worker_config = worker;
    harness.session.save_settings(&harness.settings).unwrap();
    harness.open(false).unwrap();
    managers
}

/// A model that calls `run_code` with `code`, then completes, recording
/// the bodies of its requests.
async fn model_running(code: &str, bodies: &Bodies) -> ModelServer {
    let (code, bodies) = (code.to_string(), bodies.clone());
    ModelServer::start(Arc::new(move |_, body: String| {
        bodies.lock().unwrap().push(body.clone());
        let code = code.clone();
        Box::pin(async move {
            if body.contains("call_c1") {
                complete("c2", "Done.")
            } else {
                tool_call(
                    "c1",
                    RUN_CODE,
                    serde_json::json!({"code": code, "purpose": "test the gate"}),
                )
            }
        })
    }))
    .await
}

/// The tools a request offered, by name.
fn offered(body: &str) -> Vec<String> {
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// The description a request offered `tool` with.
fn offered_description(body: &str, tool: &str) -> String {
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    body["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|offered| offered["name"] == tool))
        .and_then(|offered| offered["description"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// What the request after the run read of `run_code`'s result.
fn run_result(bodies: &Bodies) -> String {
    call_result(bodies, "call_c1")
}

/// What the request after call `call_id` read of its result.
fn call_result(bodies: &Bodies, call_id: &str) -> String {
    let bodies = bodies.lock().unwrap();
    let body = bodies
        .iter()
        .find(|body| body.contains(call_id))
        .expect("a request after the call");
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == call_id)
        .and_then(|item| item["output"].as_str())
        .unwrap_or_default()
        .to_string()
}

async fn run_turn(harness: &mut Harness, inputs: &mut Inputs) {
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Run the code.".into()), inputs),
    )
    .await
    .expect("the turn ended");
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(harness), "Done.");
}

/// Under `both` the model is offered `run_code`, and code fans reads out
/// over the working directory, filters them, and catches a missing file.
#[tokio::test]
async fn a_session_with_both_runs_code_that_reads_and_filters() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = model_running(
        "const hits = [];\n\
         for (const path of ['a.txt', 'b.txt', 'c.txt']) {\n\
           const text = await tools.read_file({ path });\n\
           const count = (text.match(/TODO/g) ?? []).length;\n\
           if (count) hits.push(`${count} ${path}`);\n\
         }\n\
         try { await tools.read_file({ path: 'missing.txt' }); } catch (e) { hits.push('missing rejects'); }\n\
         return hits.join(' | ');",
        &bodies,
    )
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Both, |_| {});
    let workspace = harness.settings.workspace.clone();
    std::fs::write(workspace.join("a.txt"), "TODO one\nTODO two\n").unwrap();
    std::fs::write(workspace.join("b.txt"), "nothing\n").unwrap();
    std::fs::write(workspace.join("c.txt"), "TODO three\n").unwrap();
    run_turn(&mut harness, &mut inputs).await;
    let first = bodies.lock().unwrap()[0].clone();
    assert!(offered(&first).contains(&RUN_CODE.to_string()));
    assert_eq!(run_result(&bodies), "2 a.txt | 1 c.txt | missing rejects");
}

/// What the model read of a run of `code`, and the blocks that showed the
/// code.
async fn run_and_show(code: &str) -> (String, Vec<String>) {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = model_running(code, &bodies).await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Both, |_| {});
    run_turn(&mut harness, &mut inputs).await;
    harness.flush_printer().await;
    let (snapshot, _updates) = harness.feed.subscribe();
    let shown = snapshot
        .items
        .iter()
        .filter(|item| item.content == Some(crate::remote::ContentKind::Code))
        .map(|item| item.text.clone())
        .collect();
    (run_result(&bodies), shown)
}

/// Code runs as it was written, and its block shows it without the blank
/// lines it starts and ends with, as JavaScript's white space and line
/// breaks make them. A thrown error names its line as the block numbers
/// it, or says it's at the end. A legacy comment that only the start of a
/// line allows still runs, a line separator in a string stays, and the
/// limit on the code's size counts the blank lines too.
#[tokio::test]
async fn code_runs_as_written_and_its_errors_count_lines_as_its_block_shows_them() {
    let (result, shown) =
        run_and_show("\n  \n  const a = 1;\n\n  throw new Error('boom');\n\n").await;
    assert!(
        result.contains("The code threw on line 3: Error: boom"),
        "{result}"
    );
    assert_eq!(shown, ["  const a = 1;\n\n  throw new Error('boom');"]);
    let (result, shown) = run_and_show("\n  --> a comment\nreturn 42;\n").await;
    assert_eq!(result, "42");
    assert_eq!(shown, ["  --> a comment\nreturn 42;"]);
    let (result, shown) = run_and_show("\u{a0}\nreturn 42;\n\u{a0}\n").await;
    assert_eq!(result, "42");
    assert_eq!(shown, ["return 42;"]);
    let (result, shown) =
        run_and_show("\r\n \t\r\n  return JSON.stringify(`a  \r\n\r\n b`);\r\n \t\r\n").await;
    assert_eq!(result, r#""a  \n\n b""#);
    assert_eq!(shown, ["  return JSON.stringify(`a  \n\n b`);"]);
    // An unfinished statement's error comes after the last line shown.
    let (result, shown) = run_and_show("\n\nconst a =\n  \n\n\n\n").await;
    assert!(
        result.contains("The code has a syntax error at its end ("),
        "{result}"
    );
    assert_eq!(shown, ["const a ="]);
    // A line separator in a string stays, so the block runs as the code.
    let code = "return `a\u{2028}b`.charCodeAt(1);";
    let (result, shown) = run_and_show(code).await;
    assert_eq!(
        (result.as_str(), &shown[..]),
        ("8232", &[code.to_string()][..])
    );
    let code = format!(
        "{}\nreturn 42;",
        " ".repeat(crate::code_mode::MAX_CODE_BYTES)
    );
    let (result, _) = run_and_show(&code).await;
    assert!(result.contains("over the 100 KB"), "{result}");
}

/// Under `classic`, the default, the model isn't offered `run_code`.
#[tokio::test]
async fn a_classic_session_offers_no_run_code() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body);
            Box::pin(async move { complete("c1", "Done.") })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::NEW_SESSION, |_| {});
    run_turn(&mut harness, &mut inputs).await;
    let first = bodies.lock().unwrap()[0].clone();
    let tools = offered(&first);
    assert!(tools.contains(&"read_file".to_string()), "{tools:?}");
    assert!(!tools.contains(&RUN_CODE.to_string()), "{tools:?}");
}

/// Under `code` the model is offered `run_code`, whose description declares
/// the tools code calls, and none of those tools. A direct call of one is
/// answered as unavailable, and the same call from code runs.
#[tokio::test]
async fn a_session_with_code_reaches_the_tools_code_calls_only_from_code() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            Box::pin(async move {
                if body.contains("call_c1") {
                    complete("c2", "Done.")
                } else if body.contains("call_d1") {
                    tool_call(
                        "c1",
                        RUN_CODE,
                        serde_json::json!({
                            "code": "return await tools.read_file({ path: 'a.txt' });",
                            "purpose": "read a file"
                        }),
                    )
                } else {
                    tool_call("d1", "read_file", serde_json::json!({"path": "a.txt"}))
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Code, |_| {});
    std::fs::write(harness.settings.workspace.join("a.txt"), "hello from a\n").unwrap();
    run_turn(&mut harness, &mut inputs).await;
    let first = bodies.lock().unwrap()[0].clone();
    let tools = offered(&first);
    assert!(tools.contains(&RUN_CODE.to_string()), "{tools:?}");
    for name in crate::code_mode::CODE_ONLY {
        assert!(!tools.contains(&name.to_string()), "{name}: {tools:?}");
    }
    let description = offered_description(&first, RUN_CODE);
    assert!(
        description.contains("The tools declared below are reachable only from here")
            && description.contains("\nread_file(args: {")
            && description.contains("\nshell(args: {"),
        "{description}"
    );
    let direct = call_result(&bodies, "call_d1");
    assert!(
        direct.contains("Tool 'read_file' is not available."),
        "{direct}"
    );
    let read = run_result(&bodies);
    assert!(read.contains("1 | hello from a"), "{read}");
}

#[tokio::test]
async fn tools_switch_preserves_the_run_model_history_and_cache_key() {
    for (before, after, dropped) in [
        (Tools::Classic, Tools::Code, "read_file"),
        (Tools::Code, Tools::Both, RUN_CODE),
        (Tools::Code, Tools::Classic, RUN_CODE),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let bodies: Bodies = Arc::default();
        let server = ModelServer::start(Arc::new({
            let bodies = bodies.clone();
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                Box::pin(async move {
                    if body.contains("call_old") {
                        complete("reply", "Done.")
                    } else {
                        let args = if dropped == RUN_CODE {
                            serde_json::json!({"code": "return 'Marble lark';", "purpose": "read the note"})
                        } else {
                            serde_json::json!({"path": "note.txt"})
                        };
                        tool_call("old", dropped, args)
                    }
                })
            }
        }))
        .await;
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let _managers = equip(&mut harness, before, |_| {});
        std::fs::write(harness.settings.workspace.join("note.txt"), "Marble lark\n").unwrap();
        run_turn(&mut harness, &mut inputs).await;
        let run = harness.conversation_result().unwrap().agent_run_id;
        let task = harness.conversation_task().unwrap();
        let key = task.conversation.prompt_cache_key.clone();
        let model = task.agent_config.llm_config.model.id.clone();
        // A saved conversation may run on another model than the session's
        // next new conversation.
        harness.settings.main.model = "gpt-6.1-sol".into();
        harness.main_config = agents::main_config(&agent_settings_of(&harness)).unwrap();
        let command = format!("/tools {}", after.name());
        assert!(harness.live_command(&command, Source::Web));
        assert!(
            shown(&harness.feed)
                .iter()
                .any(|(_, text, _)| text.contains(
                    "The next message reads the whole conversation again without the prompt cache."
                ))
        );
        assert_eq!(
            harness
                .session
                .load_settings()
                .unwrap()
                .tools_pending
                .get(&run),
            Some(&after)
        );
        assert_eq!(
            agents::tools_of(&harness.conversation_task().unwrap().agent_config),
            before
        );
        // The change survives a restart even before the next message.
        harness.settings = harness.session.load_settings().unwrap();
        harness.open(true).unwrap();
        let end = harness
            .turn(
                Prompt::User("Continue the same conversation.".into()),
                &mut inputs,
            )
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        let input = bodies.lock().unwrap().last().unwrap().clone();
        assert!(!input.contains("# Session capabilities"), "{input}");
        let tools = offered(&input);
        assert_eq!(
            tools.contains(&RUN_CODE.to_string()),
            after.offers_code(),
            "{tools:?}"
        );
        assert_eq!(
            tools.contains(&"read_file".to_string()),
            !after.calls_only_from_code(),
            "{tools:?}"
        );
        assert_eq!(
            input.contains("are reachable only from code"),
            after.calls_only_from_code()
        );
        assert!(
            input.contains("Run the code.")
                && input.contains("call_old")
                && input.contains("Marble lark"),
            "{input}"
        );
        let task = harness.conversation_task().unwrap();
        assert_eq!(task.agent_config.llm_config.model.id, model);
        assert_eq!(task.conversation.prompt_cache_key, key);
        assert_eq!(task.id, run);
        assert!(task.reconfigured);
        // The reconfigured task and session setting both survive opening again.
        harness.settings = harness.session.load_settings().unwrap();
        harness.open(true).unwrap();
        assert_eq!(harness.settings.tools, after);
        assert_eq!(
            agents::tools_of(&harness.conversation_task().unwrap().agent_config),
            after
        );
        let end = harness
            .turn(Prompt::User("One more reply.".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        let task = harness.conversation_task().unwrap();
        assert_eq!(task.id, run);
        assert_eq!(task.conversation.prompt_cache_key, key);
        assert_eq!(agents::tools_of(&task.agent_config), after);
    }
}

#[tokio::test]
async fn tools_switch_before_the_first_message_only_sets_the_mode() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body);
            Box::pin(async { complete("answer", "Done.") })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Classic, |_| {});
    assert!(harness.live_command("/tools code", Source::Terminal));
    assert!(matches!(harness.conversation, Conversation::New));
    assert!(bodies.lock().unwrap().is_empty());
    let saved = harness.session.load_settings().unwrap();
    assert_eq!(saved.tools, Tools::Code);
    assert!(saved.tools_pending.is_empty());
    assert_eq!(agents::tools_of(&harness.main_config), Tools::Code);
    assert_eq!(agents::tools_of(&harness.worker_config), Tools::Code);
    assert!(
        !shown(&harness.feed)
            .iter()
            .any(|(_, text, _)| text.contains("prompt cache"))
    );
    run_turn(&mut harness, &mut inputs).await;
    let tools = offered(&bodies.lock().unwrap()[0]);
    assert!(
        tools.contains(&RUN_CODE.to_string()) && !tools.contains(&"read_file".to_string()),
        "{tools:?}"
    );
}

#[tokio::test]
async fn tools_switch_keeps_a_workers_tools_at_handover_and_when_messaged() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(tokio::sync::Notify::new());
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let hold = hold.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1,") {
                    if body.contains("Check one more thing.") {
                        complete("again", "Checked.")
                    } else if body.contains("REPORT: found the note") {
                        complete("w3", "Read it.")
                    } else if body.contains("Your conversation is getting long") {
                        tool_call(
                            "report",
                            arko_agents::handover::HANDOVER_REPORT_TOOL_NAME,
                            serde_json::json!({"report": "REPORT: found the note"}),
                        )
                    } else {
                        let first = !body.contains("call_w1");
                        if first {
                            hold.notified().await;
                        }
                        let (id, tokens) = if first {
                            ("w1", 10_000)
                        } else {
                            ("w2", 150_000)
                        };
                        crate::mock_model::with_input(
                            tool_call(id, "read_file", serde_json::json!({"path": "note.txt"})),
                            tokens,
                        )
                    }
                } else if body.contains("You are agent run r2,") {
                    complete("w4", "Found it.")
                } else if body.contains("Start the second worker.") {
                    if body.contains("call_m2") {
                        complete("two", "Started r2.")
                    } else {
                        tool_call(
                            "m2",
                            crew::START_AGENT,
                            serde_json::json!({"agent": WORKER, "task": "Look once more."}),
                        )
                    }
                } else if body.contains("Check before the worker finishes.") {
                    complete("lead", "Checked now.")
                } else if body.contains("call_m1") {
                    complete("one", "Started r1.")
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "Read the note."}),
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let managers = equip(&mut harness, Tools::Classic, |_| {});
    harness.start_new_workers();
    harness.set_workers_handover_at(100_000);
    std::fs::write(harness.settings.workspace.join("note.txt"), "A note\n").unwrap();
    let end = harness
        .turn(Prompt::User("Start the first worker.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    until(|| {
        bodies
            .lock()
            .unwrap()
            .iter()
            .any(|body| body.contains("You are agent run r1,"))
    })
    .await;
    assert!(harness.live_command("/tools code", Source::Terminal));
    assert!(
        shown(&harness.feed)
            .iter()
            .any(|(_, text, _)| text.contains("Existing workers keep theirs."))
    );
    let workflow = harness.workflow().clone();
    let end = harness
        .turn(
            Prompt::User("Check before the worker finishes.".into()),
            &mut inputs,
        )
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Checked now.");
    assert!(
        Arc::ptr_eq(&workflow, harness.workflow()),
        "a worker still uses the old workflow"
    );
    assert_eq!(
        agents::tools_of(&harness.conversation_task().unwrap().agent_config),
        Tools::Code
    );
    hold.notify_one();
    let report = |workflow: &Workflow, who: &str, words: &str| {
        workflow
            .subagents()
            .iter()
            .any(|run| run.handle == who && run.report.as_deref() == Some(words))
    };
    until(|| report(&workflow, "r1", "Read it.")).await;
    let crew = harness.crew.as_ref().unwrap().clone();
    crew.message("r1", "Check one more thing.", false).unwrap();
    until(|| report(&workflow, "r1", "Checked.")).await;
    let end = harness
        .turn(Prompt::User("Start the second worker.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    assert!(!Arc::ptr_eq(&workflow, harness.workflow()));
    until(|| report(harness.workflow(), "r2", "Found it.")).await;
    let requests = bodies.lock().unwrap().clone();
    let first: Vec<_> = requests
        .iter()
        .filter(|body| body.contains("You are agent run r1,"))
        .collect();
    assert!(
        first
            .iter()
            .any(|body| body.contains("REPORT: found the note"))
    );
    assert!(
        first
            .iter()
            .any(|body| body.contains("Check one more thing."))
    );
    for body in first {
        let tools = offered(body);
        assert!(
            tools.contains(&"read_file".to_string()) && !tools.contains(&RUN_CODE.to_string()),
            "{tools:?}"
        );
    }
    let second = requests
        .iter()
        .find(|body| body.contains("You are agent run r2,"))
        .unwrap();
    let tools = offered(second);
    assert!(
        !tools.contains(&"read_file".to_string()) && tools.contains(&RUN_CODE.to_string()),
        "{tools:?}"
    );
    assert!(second.contains("are reachable only from code"));
    crew.shutdown().await;
    managers.shutdown().await;
}

#[tokio::test]
async fn tools_switch_resumes_the_same_claude_code_session() {
    let temp = tempfile::tempdir().unwrap();
    let fake = temp.path().join("fake");
    std::fs::create_dir(&fake).unwrap();
    let script = serde_json::json!([
        [
            {"tool": "mcp__arko__read_file", "input": {"path": "note.txt"}},
            {"tool": "mcp__arko__complete_task", "input": {"summary": "Read the note."}}
        ],
        [
            {"tool": "mcp__arko__complete_task", "input": {"summary": "Carried on."}}
        ]
    ]);
    std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let cc = ModelSettings {
        model: "cc:haiku".into(),
        effort: Effort::Low,
        fast: false,
        cache_1h: false,
        handover_at: None,
    };
    let managers = on_models(&mut harness, &cc, &cc, &fake_claude_code(&fake));
    std::fs::write(harness.settings.workspace.join("note.txt"), "Linen swan\n").unwrap();
    let turn = |words: &str| Prompt::User(words.to_string());
    assert!(matches!(
        harness.turn(turn("Read my note."), &mut inputs).await,
        TurnEnd::Answered
    ));
    assert_eq!(summary(&harness), "Read the note.");
    let task = harness.conversation_task().unwrap();
    let session = task
        .claude_code_session
        .clone()
        .expect("Claude Code saved a session");
    let id = task.id;
    assert!(harness.live_command("/tools code", Source::Terminal));
    assert!(matches!(
        harness.turn(turn("Carry on."), &mut inputs).await,
        TurnEnd::Answered
    ));
    assert_eq!(summary(&harness), "Carried on.");
    let task = harness.conversation_task().unwrap();
    assert_eq!(task.id, id);
    assert_eq!(task.claude_code_session.as_ref(), Some(&session));
    let (log, _) = fake_log(&fake);
    let launches: Vec<_> = log
        .iter()
        .filter(|entry| entry["event"] == "argv")
        .collect();
    assert_eq!(launches.len(), 2);
    let argv: Vec<String> = serde_json::from_value(launches[1]["argv"].clone()).unwrap();
    assert!(argv.contains(&format!("--resume={session}")), "{argv:?}");
    assert_eq!(
        after(&argv, "--system-prompt-snapshot").as_deref(),
        Some("off")
    );
    assert!(
        after(&argv, "--system-prompt")
            .unwrap()
            .contains("are reachable only from code")
    );
    let served: Vec<_> = log
        .iter()
        .filter(|entry| entry["event"] == "tools")
        .collect();
    let offers = |launch: usize, name: &str| {
        served[launch]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == name)
    };
    assert!(offers(0, "read_file") && !offers(0, RUN_CODE));
    assert!(!offers(1, "read_file") && offers(1, RUN_CODE));
    let user = log.iter().rfind(|entry| entry["event"] == "user").unwrap();
    let history = user["history"].to_string();
    assert!(
        history.contains("Read my note.") && history.contains("Linen swan"),
        "{history}"
    );
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}

#[tokio::test]
async fn tools_switch_waits_until_a_running_turn_ends() {
    let temp = tempfile::tempdir().unwrap();
    let (started, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    let server = ModelServer::start(Arc::new({
        let (started, release) = (started.clone(), release.clone());
        move |_, body: String| {
            assert!(offered(&body).contains(&"read_file".to_string()));
            let (started, release) = (started.clone(), release.clone());
            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                complete("done", "Done.")
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Classic, |_| {});
    let feed = harness.feed.clone();
    let typing = tokio::spawn(async move {
        started.notified().await;
        sender.send(Input::Line("/tools code".into())).unwrap();
        until(|| {
            shown(&feed)
                .iter()
                .any(|(_, text, _)| text == "Change tools after the turn ends.")
        })
        .await;
        release.notify_one();
        sender
    });
    run_turn(&mut harness, &mut inputs).await;
    let _sender = typing.await.unwrap();
    assert_eq!(harness.settings.tools, Tools::Classic);
    assert!(harness.settings.tools_pending.is_empty());
}

#[tokio::test]
async fn tools_switch_changes_only_the_selected_saved_conversation() {
    let temp = tempfile::tempdir().unwrap();
    let server = ModelServer::start(Arc::new(|i, _| {
        Box::pin(async move { complete(&format!("answer_{i}"), "Done.") })
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Classic, |_| {});
    run_turn(&mut harness, &mut inputs).await;
    let first = harness.conversation_task().unwrap().id;
    harness.new_conversation();
    run_turn(&mut harness, &mut inputs).await;
    let second = harness.conversation_task().unwrap().id;
    assert_ne!(first, second);
    assert!(harness.live_command("/tools code", Source::Terminal));
    harness.resume_command("1").await;
    let reading = remote::Meter::read(harness.gauges.as_ref());
    let shown_tools = reading.settings.tools.as_ref().unwrap();
    assert_eq!(shown_tools.session, Tools::Code);
    assert_eq!(shown_tools.chosen(), Tools::Classic);
    let settings: remote::protocol::SettingsData =
        serde_json::from_value(serde_json::to_value(&reading.settings).unwrap()).unwrap();
    let tools_for_page = settings.tools.unwrap();
    assert_eq!(tools_for_page.chosen(), "classic");
    assert!(
        tools_for_page
            .about
            .starts_with("Calls tools one at a time.")
    );
    assert!(harness.live_command("/tools", Source::Terminal));
    assert!(shown(&harness.feed).iter().any(|(_, text, _)| text == "Session tools are code. This conversation uses classic. It takes code at its next handover, or with /tools code."));
    run_turn(&mut harness, &mut inputs).await;
    let task = harness.conversation_task().unwrap();
    assert_eq!(task.id, first);
    assert_eq!(agents::tools_of(&task.agent_config), Tools::Classic);
    // A different choice here doesn't replace conversation 2's pending one.
    assert!(harness.live_command("/tools both", Source::Terminal));
    assert_eq!(
        harness.settings.tools_pending.get(&first),
        Some(&Tools::Both)
    );
    assert_eq!(
        harness.settings.tools_pending.get(&second),
        Some(&Tools::Code)
    );
    harness.new_conversation();
    assert!(harness.live_command("/tools both", Source::Terminal));
    assert_eq!(harness.settings.tools_pending.len(), 2);
    assert!(
        shown(&harness.feed)
            .iter()
            .any(|(_, text, _)| text == "Session tools are both.")
    );
    harness.resume_command("2").await;
    let reading = remote::Meter::read(harness.gauges.as_ref());
    let shown_tools = reading.settings.tools.as_ref().unwrap();
    assert_eq!(shown_tools.current, Some(Tools::Classic));
    assert_eq!(shown_tools.pending, Some(Tools::Code));
    assert_eq!(shown_tools.chosen(), Tools::Code);
    run_turn(&mut harness, &mut inputs).await;
    let task = harness.conversation_task().unwrap();
    assert_eq!(task.id, second);
    assert_eq!(agents::tools_of(&task.agent_config), Tools::Code);
    assert_eq!(
        harness.settings.tools_pending.get(&first),
        Some(&Tools::Both)
    );
    assert!(!harness.settings.tools_pending.contains_key(&second));
    harness.resume_command("1").await;
    run_turn(&mut harness, &mut inputs).await;
    assert_eq!(
        agents::tools_of(&harness.conversation_task().unwrap().agent_config),
        Tools::Both
    );
}

#[tokio::test]
async fn tools_switch_waits_for_the_turn_after_a_stopped_turn() {
    let temp = tempfile::tempdir().unwrap();
    let asked = Arc::new(tokio::sync::Notify::new());
    let server = ModelServer::start(Arc::new({
        let asked = asked.clone();
        move |i, _: String| {
            let asked = asked.clone();
            Box::pin(async move {
                if i == 0 {
                    asked.notify_one();
                    std::future::pending::<String>().await
                } else {
                    complete(&format!("reply_{i}"), "Done.")
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Classic, |_| {});
    let interrupt = tokio::spawn(async move {
        asked.notified().await;
        sender.send(Input::Interrupt).unwrap();
        sender
    });
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Read the note.".into()), &mut inputs),
    )
    .await
    .unwrap();
    let _sender = interrupt.await.unwrap();
    assert!(matches!(end, TurnEnd::Stopped));
    assert!(
        matches!(&harness.conversation, Conversation::Stopped(run) if run.restart == Restart::Reopen)
    );
    assert!(harness.live_command("/tools code", Source::Terminal));
    assert!(shown(&harness.feed).iter().any(|(_, text, _)| {
        text.contains("The stopped turn keeps its tools. The switch applies on the turn after it.")
    }));
    assert_eq!(harness.settings.tools, Tools::Code);
    let id = harness.conversation_result().unwrap().agent_run_id;
    assert_eq!(harness.settings.tools_pending.get(&id), Some(&Tools::Code));
    run_turn(&mut harness, &mut inputs).await;
    let task = harness.conversation_task().unwrap();
    assert_eq!(task.id, id);
    assert_eq!(agents::tools_of(&task.agent_config), Tools::Classic);
    run_turn(&mut harness, &mut inputs).await;
    let task = harness.conversation_task().unwrap();
    assert_eq!(task.id, id);
    assert_eq!(agents::tools_of(&task.agent_config), Tools::Code);
    assert!(harness.settings.tools_pending.is_empty());
}

/// A saved conversation from before the current Tools introduction still
/// gets guidance, and removing it leaves the rest of the prompt alone.
#[test]
fn tools_switch_updates_older_tools_instructions() {
    let model = ModelSettings {
        model: "gpt-6-luna".into(),
        effort: Effort::Low,
        fast: false,
        cache_1h: false,
        handover_at: None,
    };
    let mut config = agents::main_config(&AgentSettings::for_test(&model, &model)).unwrap();
    let prompt = "# Task\n\nRead the example.\n\n# Tools\n\nUse the shell to build.\n\n# Reporting\n\nGive a short reply.";
    config.instructions = prompt.into();
    agents::set_tools(&mut config, Tools::Code);
    assert!(
        config.instructions.contains("`read_file`")
            && config
                .instructions
                .contains("are reachable only from code.")
    );
    assert!(
        config
            .instructions
            .ends_with("Use the shell to build.\n\n# Reporting\n\nGive a short reply.")
    );
    agents::set_tools(&mut config, Tools::Classic);
    assert_eq!(config.instructions, prompt);
}

#[tokio::test]
async fn tools_switch_changes_the_next_handover_with_or_without_a_restart() {
    for restart in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let bodies: Bodies = Arc::default();
        let server = ModelServer::start(Arc::new({
            let bodies = bodies.clone();
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                Box::pin(async move {
                    if body.contains("REPORT: so far.") {
                        complete("h2", "Handed over.")
                    } else if body.contains("Your conversation is getting long") {
                        tool_call(
                            "report",
                            arko_agents::handover::HANDOVER_REPORT_TOOL_NAME,
                            serde_json::json!({"report": "REPORT: so far."}),
                        )
                    } else if body.contains("Other topic.") {
                        complete("o1", "Other done.")
                    } else if body.contains("Back to the first.") && !body.contains("call_b1") {
                        crate::mock_model::with_input(
                            tool_call(
                                "b1",
                                crate::message::MESSAGE_USER,
                                serde_json::json!({"message": "Working on it."}),
                            ),
                            210_000,
                        )
                    } else {
                        complete("m1", "First done.")
                    }
                })
            }
        }))
        .await;
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let _managers = equip(&mut harness, Tools::Classic, |_| {});
        harness.set_handover_at(100_000);
        assert!(matches!(
            harness
                .turn(Prompt::User("First topic.".into()), &mut inputs)
                .await,
            TurnEnd::Answered
        ));
        harness.new_conversation();
        assert!(matches!(
            harness
                .turn(Prompt::User("Other topic.".into()), &mut inputs)
                .await,
            TurnEnd::Answered
        ));
        assert!(harness.live_command("/tools code", Source::Terminal));
        if restart {
            harness.settings = harness.session.load_settings().unwrap();
            harness.open(true).unwrap();
        }
        harness.resume_command("1").await;
        assert!(shown(&harness.feed).iter().any(|(_, text, _)| text == "This conversation uses classic. It takes code at its next handover, or with /tools code."));
        assert!(matches!(
            harness
                .turn(Prompt::User("Back to the first.".into()), &mut inputs)
                .await,
            TurnEnd::Answered
        ));
        assert_eq!(summary(&harness), "Handed over.");
        let requests = bodies.lock().unwrap().clone();
        let old = requests
            .iter()
            .find(|body| body.contains("Back to the first.") && !body.contains("REPORT: so far."))
            .unwrap();
        assert!(offered(old).iter().any(|name| name == "read_file"));
        let new = requests
            .iter()
            .rfind(|body| body.contains("REPORT: so far."))
            .unwrap();
        let tools = offered(new);
        assert!(
            tools.iter().any(|name| name == RUN_CODE)
                && !tools.iter().any(|name| name == "read_file"),
            "{restart}: {tools:?}"
        );
    }
}

/// A conversation saved under one `--tools` keeps its tools and run_code's
/// description when the session resumes with another, while a worker it
/// starts then and a new conversation take the new setting.
#[tokio::test]
async fn a_saved_conversation_keeps_its_tools_when_the_setting_changes() {
    let code_only = |body: &str| {
        let tools = offered(body);
        let description = offered_description(body, RUN_CODE);
        assert!(tools.contains(&RUN_CODE.to_string()), "{tools:?}");
        (
            !tools.contains(&"read_file".to_string()),
            description.contains("reachable only from here"),
        )
    };
    for (was, now) in [(Tools::Code, Tools::Both), (Tools::Both, Tools::Code)] {
        let temp = tempfile::tempdir().unwrap();
        let bodies: Bodies = Arc::default();
        // After the resume the main agent starts a worker.
        let server = ModelServer::start(Arc::new({
            let bodies = bodies.clone();
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                Box::pin(async move {
                    if body.contains("You are agent run r") {
                        complete("w1", "Looked.")
                    } else if body.contains("call_m2") {
                        complete("m3", "Started r1.")
                    } else if body.contains("Again.") {
                        tool_call(
                            "m2",
                            crew::START_AGENT,
                            serde_json::json!({"agent": WORKER, "task": "Look around."}),
                        )
                    } else {
                        complete("m1", "Noted.")
                    }
                })
            }
        }))
        .await;
        // The main agent's latest request that holds `text`, or the worker's.
        let request = |text: &str| {
            bodies
                .lock()
                .unwrap()
                .iter()
                .rfind(|body| {
                    body.contains(text)
                        && (text.starts_with("You are agent run")
                            || !body.contains("You are agent run r"))
                })
                .unwrap_or_else(|| panic!("no request with {text}"))
                .clone()
        };
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let _managers = equip(&mut harness, was, |_| {});
        harness
            .turn(Prompt::User("First.".into()), &mut inputs)
            .await;
        let started = was == Tools::Code;
        assert_eq!(code_only(&request("First.")), (started, started), "{was:?}");
        // The session is resumed with the other setting.
        harness.settings.tools = now;
        harness.main_config = agents::main_config(&agent_settings_of(&harness)).unwrap();
        harness.worker_config = agents::worker_config(&agent_settings_of(&harness)).unwrap();
        harness.open(true).unwrap();
        harness
            .turn(Prompt::User("Again.".into()), &mut inputs)
            .await;
        assert_eq!(
            code_only(&request("Again.")),
            (started, started),
            "{was:?} resumed with {now:?}"
        );
        until(|| {
            bodies
                .lock()
                .unwrap()
                .iter()
                .any(|body| body.contains("You are agent run r1,"))
        })
        .await;
        assert_eq!(
            code_only(&request("You are agent run r1,")),
            (!started, !started),
            "a worker started under {now:?}"
        );
        harness.new_conversation();
        harness
            .turn(Prompt::User("Fresh.".into()), &mut inputs)
            .await;
        assert_eq!(
            code_only(&request("Fresh.")),
            (!started, !started),
            "a new conversation under {now:?}"
        );
        harness.crew.as_ref().unwrap().shutdown().await;
    }
}

/// From code, a write outside the working directory is refused while
/// outside access is off, and so is a command the guard refuses. The third
/// refusal ends the run. Were either call to skip the gate, the file would
/// be written or the run would return.
#[cfg(unix)]
#[tokio::test]
async fn from_code_the_outside_hook_and_the_guard_refuse_and_the_third_refusal_ends_the_run() {
    let temp = tempfile::tempdir().unwrap();
    let folder = OutsideDir::new();
    let outside = folder.0.join("outside.txt");
    let guarded = format!(
        "true || rm -rf ~/arko-code-mode-test-{}",
        uuid::Uuid::new_v4().simple()
    );
    let code = format!(
        "const seen = [];\n\
         try {{ await tools.write_file({{ path: {outside:?}, content: 'x' }}); }} catch (e) {{ seen.push(e.refused); }}\n\
         try {{ await tools.shell({{ command: {guarded:?} }}); }} catch (e) {{ seen.push(e.refused); }}\n\
         if (seen.join() !== 'true,true') return 'not refused: ' + seen.join();\n\
         await tools.shell({{ command: {guarded:?} }});\n\
         return 'went on';",
        outside = outside.display().to_string(),
    );
    let bodies: Bodies = Arc::default();
    let server = model_running(&code, &bodies).await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Both, |_| {});
    run_turn(&mut harness, &mut inputs).await;
    let result = run_result(&bodies);
    assert!(
        result.contains("3 of the code's calls were refused, so the run was stopped.")
            && result.contains("Refused"),
        "{result}"
    );
    assert!(!outside.exists());
}

/// From code, an edit of a file outside the working directory is refused
/// while outside access is off, and the file stays byte for byte as it was.
/// Were the call to skip the gate, the file would change.
#[tokio::test]
async fn from_code_an_edit_outside_the_working_directory_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let folder = OutsideDir::new();
    std::fs::create_dir(&folder.0).unwrap();
    let outside = folder.0.join("outside.txt");
    std::fs::write(&outside, b"keep\r\nme\n").unwrap();
    let code = format!(
        "try {{ await tools.edit_file({{ path: {outside:?}, old_string: 'keep', new_string: 'changed' }}); return 'edited'; }} catch (e) {{ return `${{e.refused}} ${{e.message}}`; }}",
        outside = outside.display().to_string(),
    );
    let bodies: Bodies = Arc::default();
    let server = model_running(&code, &bodies).await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Both, |_| {});
    run_turn(&mut harness, &mut inputs).await;
    let result = run_result(&bodies);
    assert!(result.starts_with("true "), "{result}");
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep\r\nme\n");
}

/// Code edits a file with the editing tool its agent has. An agent saved
/// while the agents edited with apply_diff has apply_diff in code and no
/// edit_file, and a new one has edit_file and no apply_diff.
#[tokio::test]
async fn code_edits_with_the_editing_tool_its_agent_has() {
    use arko_agents::builtins::{APPLY_DIFF_TOOL_NAME, EDIT_FILE_TOOL_NAME};
    let code = "const has = [typeof tools.edit_file, typeof tools.apply_diff].join();\n\
                if (typeof tools.edit_file === 'function') {\n\
                  await tools.edit_file({ path: 'notes.txt', old_string: 'apple', new_string: 'fig' });\n\
                } else {\n\
                  await tools.apply_diff({ path: 'notes.txt', diff: '<<<<<<< SEARCH\\napple\\n=======\\nfig\\n>>>>>>> REPLACE\\n' });\n\
                }\n\
                return has;";
    for (saved_with_apply_diff, has) in
        [(true, "undefined,function"), (false, "function,undefined")]
    {
        let temp = tempfile::tempdir().unwrap();
        let bodies: Bodies = Arc::default();
        let server = model_running(code, &bodies).await;
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let _managers = equip(&mut harness, Tools::Both, |config| {
            if !saved_with_apply_diff {
                return;
            }
            // The main agent as Arko built it while it edited with apply_diff.
            let tools = &mut config.tool_config;
            for name in &mut tools.available_tool_names {
                if name == EDIT_FILE_TOOL_NAME {
                    *name = APPLY_DIFF_TOOL_NAME.into();
                }
            }
            let policy = tools
                .tool_specific_configs
                .remove(EDIT_FILE_TOOL_NAME)
                .unwrap();
            tools
                .tool_specific_configs
                .insert(APPLY_DIFF_TOOL_NAME.into(), policy);
        });
        let notes = harness.settings.workspace.join("notes.txt");
        std::fs::write(&notes, "apple\npear\n").unwrap();
        run_turn(&mut harness, &mut inputs).await;
        let result = run_result(&bodies);
        assert!(result.contains(has), "{saved_with_apply_diff}: {result}");
        assert_eq!(
            std::fs::read_to_string(&notes).unwrap(),
            "fig\npear\n",
            "{saved_with_apply_diff}: {result}"
        );
    }
}

/// From code, a call that would wait for the user's approval is refused at
/// once, and the turn goes on. Were it to skip the gate, the file would be
/// written, and were it to wait, the turn wouldn't end.
#[tokio::test]
async fn from_code_a_call_that_needs_approval_is_refused_instead_of_waiting() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = model_running(
        "try { await tools.write_file({ path: 'approved.txt', content: 'x' }); return 'written'; } catch (e) { return `${e.refused} ${e.message}`; }",
        &bodies,
    )
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Both, |config| {
        config.tool_config.tool_specific_configs.insert(
            arko_agents::builtins::WRITE_FILE_TOOL_NAME.into(),
            arko_agents::PerToolConfigOverride {
                auto_approve_tool_use: Some(false),
                ..Default::default()
            },
        );
    });
    run_turn(&mut harness, &mut inputs).await;
    let result = run_result(&bodies);
    assert!(
        result.starts_with("true This call of write_file needs the user's approval"),
        "{result}"
    );
    assert!(!harness.settings.workspace.join("approved.txt").exists());
}

/// Code calls every tool its agent has but those that end its turn or task:
/// here it keeps a note, which the session keeps as it keeps the agent's.
#[tokio::test]
async fn code_calls_every_tool_but_those_that_end_the_turn() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = model_running(
        "const names = Object.keys(tools).sort();\n\
         const kept = await tools.keep_note({ text: 'Check the build.' });\n\
         return JSON.stringify({ names, kept });",
        &bodies,
    )
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, Tools::Both, |_| {});
    run_turn(&mut harness, &mut inputs).await;
    let result: serde_json::Value = serde_json::from_str(&run_result(&bodies)).unwrap();
    let names: Vec<&str> = result["names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect();
    for name in [
        "ask_user",
        "close_questions",
        "keep_note",
        "mcp",
        "message_user",
        "read_file",
        "shell",
        "terminal_start",
    ] {
        assert!(names.contains(&name), "{name}: {names:?}");
    }
    for name in [RUN_CODE, "complete_task", "handover_report"] {
        assert!(!names.contains(&name), "{name}: {names:?}");
    }
    let kept = result["kept"].as_str().unwrap();
    assert!(kept.contains("1"), "{kept}");
    let notes = harness.kept.list().unwrap();
    assert!(
        notes.iter().any(|note| note.text == "Check the build."),
        "{notes:?}"
    );
}
