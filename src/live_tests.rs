// End-to-end tests of the settings that change while a session runs, namely
// outside access (`/outside`). Each follows a path a user takes, with the
// mock model, and checks what the user and the agents see. (Included in
// `main`'s tests, whose helpers they use.)

use crate::mock_model::{ModelServer, complete, tool_call};
use tokio::sync::Notify;

/// Gives `harness` the session's shell and terminal tools, with outside
/// access `on` as `run` sets it up, and opens its workflow again.
fn equip(harness: &mut Harness, on: bool) -> Managers {
    let shell = Shell::detect(WindowsShell::Cmd);
    let managers = Managers::open(&harness.session, &shell).unwrap();
    harness.tools = managers.tools(&shell, harness.handover.runs());
    harness.outside = Arc::new(outside::Outside::new(
        on,
        managers.list(),
        harness.settings.workspace.clone(),
    ));
    harness.settings.allow_outside_workspace = on;
    harness.session.save_settings(&harness.settings).unwrap();
    harness.open(false).unwrap();
    managers
}

/// A command the guard judges as deleting a path outside the working
/// directory (in the home directory, not a temporary one), which never
/// runs, because `true ||` ends the list first.
fn outside_command() -> String {
    format!(
        "true || rm -rf ~/arko-outside-test-{}",
        uuid::Uuid::new_v4().simple()
    )
}

/// The texts of the feed's items of `kind`.
fn texts(feed: &remote::Feed, kind: &str) -> Vec<String> {
    shown(feed)
        .into_iter()
        .filter(|(shown, _, _)| shown == kind)
        .map(|(_, text, _)| text)
        .collect()
}

fn says(feed: &remote::Feed, kind: &str, start: &str) -> bool {
    texts(feed, kind).iter().any(|text| text.starts_with(start))
}

/// A model that records the requests' bodies.
type Bodies = Arc<Mutex<Vec<String>>>;

/// The first body with `with` and without `without`.
fn body(bodies: &Bodies, with: &str, without: &str) -> String {
    let bodies = bodies.lock().unwrap();
    bodies
        .iter()
        .find(|body| body.contains(with) && (without.is_empty() || !body.contains(without)))
        .unwrap_or_else(|| panic!("no request with {with:?} without {without:?}"))
        .clone()
}

/// What the request `body` told the model that `tool` does.
fn description_of(body: &str, tool: &str) -> String {
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    body["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|found| found["name"] == tool))
        .and_then(|found| found["description"].as_str())
        .unwrap_or_else(|| panic!("no description of {tool}"))
        .to_string()
}

const ON_NOTE: &str = "The user turned on outside access";
const OFF_NOTE: &str = "The user turned off outside access";
/// The start of the command guard's refusals.
const GUARD_REFUSAL: &str = "Refused";
/// What the `outside` hook's refusal of a file tool's write says.
const HOOK_REFUSAL: &str = "The file tools may write files inside it or in a temporary directory.";

/// `/outside on` typed while the agent works. Its next command and its
/// next write outside the working directory run, and it reads a note
/// saying so. `/outside off` then refuses both again, with a note. The
/// session keeps the last setting.
#[cfg(unix)]
#[tokio::test]
async fn outside_access_turned_on_and_off_mid_turn_reaches_the_shell_the_file_tools_and_the_agent()
{
    let temp = tempfile::tempdir().unwrap();
    let outside = OutsideDir::new();
    let allowed = outside.0.join("outside.txt");
    let refused = outside.0.join("outside-2.txt");
    let command = outside_command();
    let bodies: Bodies = Arc::default();
    let (hold_on, hold_off) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let server = ModelServer::start(Arc::new({
        let (bodies, hold_on, hold_off) = (bodies.clone(), hold_on.clone(), hold_off.clone());
        let (allowed, refused, command) = (
            allowed.display().to_string(),
            refused.display().to_string(),
            command.clone(),
        );
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let (hold_on, hold_off) = (hold_on.clone(), hold_off.clone());
            let (allowed, refused, command) = (allowed.clone(), refused.clone(), command.clone());
            Box::pin(async move {
                if body.contains("call_m4") {
                    complete("m5", "Done.")
                } else if body.contains("call_m3") {
                    tool_call(
                        "m4",
                        "write_file",
                        serde_json::json!({"path": refused, "content": "two"}),
                    )
                } else if body.contains("call_m2") {
                    hold_off.notified().await;
                    tool_call("m3", SHELL_TOOL, serde_json::json!({"command": command}))
                } else if body.contains("call_m1") {
                    tool_call(
                        "m2",
                        "write_file",
                        serde_json::json!({"path": allowed, "content": "one"}),
                    )
                } else {
                    hold_on.notified().await;
                    tool_call("m1", SHELL_TOOL, serde_json::json!({"command": command}))
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let feed = harness.feed.clone();
    let typing = tokio::spawn({
        let bodies = bodies.clone();
        async move {
            until(|| feed.activity().working).await;
            sender.send(Input::Line("/outside on".into())).unwrap();
            until(|| says(&feed, "output", "Outside access is on,")).await;
            hold_on.notify_one();
            until(|| {
                bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains("call_m2"))
            })
            .await;
            sender.send(Input::Line("/outside off".into())).unwrap();
            until(|| says(&feed, "output", "Outside access is off,")).await;
            hold_off.notify_one();
            sender
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Do the outside work.".into()), &mut inputs),
    )
    .await
    .unwrap();
    let _sender = typing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Done.");

    // On, so the command ran, the file was written, and the agent was told.
    let after_command = body(&bodies, "call_m1", "call_m2");
    assert!(!after_command.contains(GUARD_REFUSAL), "{after_command}");
    assert!(after_command.contains(ON_NOTE), "{after_command}");
    assert_eq!(std::fs::read_to_string(&allowed).unwrap(), "one");
    // Off again, so both refused, and the agent was told.
    let after_command = body(&bodies, "call_m3", "call_m4");
    assert!(after_command.contains(GUARD_REFUSAL), "{after_command}");
    assert!(after_command.contains(OFF_NOTE), "{after_command}");
    assert!(body(&bodies, "call_m4", "").contains(HOOK_REFUSAL));
    assert!(!refused.exists());

    // The user saw the commands and their effect, and the session keeps the
    // last setting.
    assert!(has(&harness.feed, "user", "/outside on", "command"));
    assert!(has(&harness.feed, "user", "/outside off", "command"));
    assert!(!harness.outside.is_on());
    assert!(
        !harness
            .session
            .load_settings()
            .unwrap()
            .allow_outside_workspace
    );
    assert_eq!(
        harness
            .workflow()
            .notes()
            .iter()
            .map(|posted| posted.note.text.split(':').next().unwrap().to_string())
            .collect::<Vec<_>>(),
        [ON_NOTE, OFF_NOTE]
    );
}

/// The web page turns outside access on and off with the same commands.
/// Both transcripts show the result once, and the page's status shows
/// the setting.
#[tokio::test]
async fn outside_access_changed_on_the_page_has_one_reply() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, mut inputs, sender) = harness(temp.path(), LLMClient::new(), true);
    let actions = harness.remote_actions.clone();
    let feed = harness.feed.clone();
    let gauges = harness.gauges.clone();
    let outside = harness.outside.clone();
    let typing = async move {
        actions.send(Action::message("/outside on")).unwrap();
        until(|| {
            says(
                &feed,
                "output",
                "Outside access is on, so the agents may delete",
            )
        })
        .await;
        assert!(remote::Meter::read(gauges.as_ref()).settings.outside);
        actions.send(Action::message("/outside on")).unwrap();
        actions.send(Action::message("/outside sideways")).unwrap();
        actions.send(Action::message("/outside")).unwrap();
        actions.send(Action::message("/outside off")).unwrap();
        until(|| {
            says(
                &feed,
                "output",
                "Outside access is off, so the agents can't",
            )
        })
        .await;
        assert!(!remote::Meter::read(gauges.as_ref()).settings.outside);
        sender.send(Input::Eof).unwrap();
    };
    let (_, ()) = tokio::time::timeout(
        Duration::from_secs(20),
        futures_util::future::join(harness.repl(&mut inputs), typing),
    )
    .await
    .unwrap();
    assert!(!outside.is_on());
    let snapshot = harness.feed.subscribe().0;
    let warnings = snapshot.items.iter().filter(|item| {
        item.kind == remote::Kind::Output
            && item.level == Some(Level::Warn)
            && item
                .text
                .starts_with("Outside access is on, so the agents may delete")
    });
    assert_eq!(warnings.count(), 1);
    assert!(texts(&harness.feed, "notice").is_empty());
    let outputs = texts(&harness.feed, "output");
    for expected in [
        "Outside access is on, so the agents may delete",
        "Outside access is already on.",
        "`sideways`: use /outside on or /outside off.",
        "Outside access is off, so the agents can't",
    ] {
        assert!(
            outputs.iter().any(|text| text.starts_with(expected)),
            "{expected}: {outputs:?}"
        );
    }
    assert_eq!(harness.workflow().notes().len(), 2);
}

/// A new session started with `--allow-outside-workspace`. The agent is
/// told in its first message, and it writes outside the working
/// directory.
#[cfg(unix)]
#[tokio::test]
async fn a_session_started_with_outside_access_says_so_and_allows_it() {
    let temp = tempfile::tempdir().unwrap();
    let outside = OutsideDir::new();
    let target = outside.0.join("outside.txt");
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        let target = target.display().to_string();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let target = target.clone();
            Box::pin(async move {
                if body.contains("call_m1") {
                    complete("m2", "Written.")
                } else {
                    tool_call(
                        "m1",
                        "write_file",
                        serde_json::json!({"path": target, "content": "x"}),
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, true);
    harness.outside_at_start(true, true);
    let end = harness
        .turn(Prompt::User("Write it.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    assert!(body(&bodies, "Write it.", "call_m1").contains(ON_NOTE));
    assert!(!body(&bodies, "call_m1", "").contains(HOOK_REFUSAL));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
    assert!(
        harness
            .outside
            .describe()
            .starts_with("Outside access is on")
    );
}

/// A session saved before outside access could change (its agents'
/// configuration refuses the file tools' writes outside the working
/// directory), resumed. Without the flag it stays off, and with it, commands
/// may act outside, the user is told the file tools still can't, and so is
/// the agent.
#[cfg(unix)]
#[tokio::test]
async fn an_old_session_resumed_with_the_flag_gets_the_shell_part_and_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let outside = OutsideDir::new();
    let target = outside.0.join("outside.txt");
    let command = outside_command();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        let (target, command) = (target.display().to_string(), command.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let (target, command) = (target.clone(), command.clone());
            Box::pin(async move {
                if !body.contains("Now act outside.") {
                    complete("m0", "Saved.")
                } else if body.contains("call_m2") {
                    complete("m3", "Done.")
                } else if body.contains("call_m1") {
                    tool_call(
                        "m2",
                        "write_file",
                        serde_json::json!({"path": target, "content": "x"}),
                    )
                } else {
                    tool_call("m1", SHELL_TOOL, serde_json::json!({"command": command}))
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    // The file tools refuse writes outside the working directory, as in
    // the configuration Arko saved sessions with before.
    for config in [&mut harness.main_config, &mut harness.worker_config] {
        for tool in [
            arko_agents::builtins::WRITE_FILE_TOOL_NAME,
            arko_agents::builtins::EDIT_FILE_TOOL_NAME,
        ] {
            config
                .tool_config
                .tool_specific_configs
                .get_mut(tool)
                .unwrap()
                .out_of_workspace_path_policy =
                Some(arko_agents::agent_config::PathSafetyPolicy::AutoReject);
        }
    }
    harness.open(false).unwrap();
    let end = harness
        .turn(Prompt::User("Save.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    // Arko builds the configurations of today, and resumes with the saved
    // ones.
    harness.main_config = agents::main_config(&agent_settings_of(&harness)).unwrap();
    harness.worker_config = agents::worker_config(&agent_settings_of(&harness)).unwrap();
    harness.open(true).unwrap();
    harness.outside_at_start(false, false);
    assert!(!harness.outside.is_on());
    assert!(
        harness
            .outside
            .describe()
            .starts_with("Outside access is off")
    );

    harness.outside_at_start(false, true);
    assert!(harness.outside.is_on());
    assert!(!harness.outside.files_follow());
    assert!(harness.outside.describe().ends_with(outside::FILES_FIXED));
    assert!(
        harness
            .session
            .load_settings()
            .unwrap()
            .allow_outside_workspace
    );
    let end = harness
        .turn(Prompt::User("Now act outside.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    let first = body(&bodies, "Now act outside.", "call_m1");
    assert!(first.contains("In this session the file tools still can't write outside"));
    assert!(!body(&bodies, "call_m1", "call_m2").contains(GUARD_REFUSAL));
    let after_write = body(&bodies, "call_m2", "");
    assert!(
        after_write.contains("outside the workspace"),
        "{after_write}"
    );
    assert!(!target.exists());
}

/// A session made by this Arko, resumed with the flag. Commands and the
/// file tools both act outside.
#[cfg(unix)]
#[tokio::test]
async fn a_new_session_resumed_with_the_flag_gets_both_parts() {
    let temp = tempfile::tempdir().unwrap();
    let outside = OutsideDir::new();
    let target = outside.0.join("outside.txt");
    let command = outside_command();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        let (target, command) = (target.display().to_string(), command.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let (target, command) = (target.clone(), command.clone());
            Box::pin(async move {
                if !body.contains("Now act outside.") {
                    complete("m0", "Saved.")
                } else if body.contains("call_m2") {
                    complete("m3", "Done.")
                } else if body.contains("call_m1") {
                    tool_call(
                        "m2",
                        "write_file",
                        serde_json::json!({"path": target, "content": "x"}),
                    )
                } else {
                    tool_call("m1", SHELL_TOOL, serde_json::json!({"command": command}))
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let end = harness
        .turn(Prompt::User("Save.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    harness.open(true).unwrap();
    harness.outside_at_start(false, true);
    assert!(harness.outside.files_follow());
    let end = harness
        .turn(Prompt::User("Now act outside.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    // The resumed conversation reads the note at its next step.
    assert!(body(&bodies, "call_m1", "call_m2").contains(ON_NOTE));
    assert!(!body(&bodies, "call_m1", "call_m2").contains(GUARD_REFUSAL));
    assert!(!body(&bodies, "call_m2", "").contains(HOOK_REFUSAL));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
}

/// Workers follow the switch. One started before it is turned on writes
/// outside afterwards and reads the note, and a workspace outside the
/// working directory is refused while it is off and given once it is on,
/// and that worker starts knowing.
#[tokio::test]
async fn workers_started_before_and_after_a_change_follow_it() {
    let temp = tempfile::tempdir().unwrap();
    let outside = OutsideDir::new();
    let target = outside.0.join("outside.txt");
    let elsewhere = outside.0.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(Notify::new());
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        let (target, place) = (target.display().to_string(), elsewhere.display().to_string());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let (hold, target, place) = (hold.clone(), target.clone(), place.clone());
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    if body.contains("call_w1") {
                        complete("w2", "Wrote it.")
                    } else {
                        hold.notified().await;
                        tool_call("w1", "write_file", serde_json::json!({"path": target, "content": "x"}))
                    }
                } else if body.contains("You are agent run r2") {
                    complete("v1", "Second done.")
                } else if body.contains("Second done.") {
                    complete("m6", "All done.")
                } else if body.contains("call_m4") {
                    let n = body.matches("call_m5").count();
                    tool_call(&format!("m5_{n}"), crew::WAIT_FOR_AGENTS, serde_json::json!({"timeout_seconds": 20}))
                } else if body.contains("Wrote it.") {
                    tool_call("m4", crew::START_AGENT, serde_json::json!({"agent": WORKER, "task": "Second.", "workspace": place}))
                } else if body.contains("call_m2") {
                    let n = body.matches("call_m3").count();
                    tool_call(&format!("m3_{n}"), crew::WAIT_FOR_AGENTS, serde_json::json!({"timeout_seconds": 20}))
                } else if body.contains("call_m1") {
                    tool_call("m2", crew::START_AGENT, serde_json::json!({"agent": WORKER, "task": "Write outside."}))
                } else {
                    tool_call("m1", crew::START_AGENT, serde_json::json!({"agent": WORKER, "task": "Write outside.", "workspace": place}))
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let feed = harness.feed.clone();
    let typing = tokio::spawn({
        let bodies = bodies.clone();
        async move {
            until(|| {
                bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains("You are agent run r1"))
            })
            .await;
            sender.send(Input::Line("/outside on".into())).unwrap();
            until(|| says(&feed, "output", "Outside access is on,")).await;
            hold.notify_one();
            sender
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(40),
        harness.turn(Prompt::User("Start the workers.".into()), &mut inputs),
    )
    .await
    .unwrap();
    let _sender = typing.await.unwrap();
    assert!(
        matches!(end, TurnEnd::Answered),
        "{:?}",
        bodies.lock().unwrap().last()
    );
    assert_eq!(summary(&harness), "All done.");
    // Off, so the workspace outside was refused.
    let refusal = body(&bodies, "call_m1", "call_m2");
    assert!(refusal.contains("would start a worker in"), "{refusal}");
    // r1 started before the change, wrote after it, and was told.
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
    let r1 = body(&bodies, "call_w1", "");
    assert!(r1.contains(ON_NOTE) && !r1.contains(HOOK_REFUSAL), "{r1}");
    // r2 works in the directory outside, and knew from the start.
    let r2 = body(&bodies, "You are agent run r2", "");
    assert!(r2.contains(ON_NOTE), "{r2}");
    let workers = harness.workflow().subagents();
    assert_eq!(
        arko_agents::utils::normalize_path(&workers[1].workspace),
        arko_agents::utils::normalize_path(&elsewhere)
    );
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// The shell tool's name.
const SHELL_TOOL: &str = crate::shell::SHELL_TOOL_NAME;

/// The main agent's run as the last turn left it.
fn handovers(harness: &Harness) -> usize {
    match &harness.conversation {
        Conversation::Answered(result) => result.task().unwrap().handovers.len(),
        _ => panic!("the conversation wasn't answered"),
    }
}

/// What the mock model answers the requests of a conversation that hands
/// over, meaning the report when it is asked for (with the user's message `Second.`
/// when the conversation has it unanswered, as the report request asks),
/// `after` once the fresh conversation has it, else `before`.
fn handing_over(body: &str, before: String, after: String) -> String {
    if body.contains("REPORT:") {
        after
    } else if body.contains("Your conversation is getting long") {
        let message = if body.contains("Second.") {
            " The user's latest message, unanswered: Second."
        } else {
            ""
        };
        tool_call(
            "report",
            arko_agents::handover::HANDOVER_REPORT_TOOL_NAME,
            serde_json::json!({"report": format!("REPORT: the work so far.{message}")}),
        )
    } else {
        before
    }
}

/// `/handover` while the agent works. It hands over at its next step, and
/// the fresh conversation starts from its report.
#[cfg(unix)]
#[tokio::test]
async fn a_handover_asked_for_while_the_agent_works_happens_at_its_next_step() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(Notify::new());
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let hold = hold.clone();
            Box::pin(async move {
                if !body.contains("call_m1") && !body.contains("REPORT:") {
                    hold.notified().await;
                }
                handing_over(
                    &body,
                    tool_call("m1", SHELL_TOOL, serde_json::json!({"command": "echo hi"})),
                    complete("m2", "Done after the handover."),
                )
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let feed = harness.feed.clone();
    let typing = tokio::spawn(async move {
        until(|| feed.activity().working).await;
        sender.send(Input::Line("/handover".into())).unwrap();
        until(|| {
            says(
                &feed,
                "output",
                "The main agent hands over at its next step",
            )
        })
        .await;
        hold.notify_one();
        sender
    });
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Work on it.".into()), &mut inputs),
    )
    .await
    .unwrap();
    let _sender = typing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Done after the handover.");
    assert_eq!(handovers(&harness), 1);
    // The report was asked for after the step, and the fresh conversation
    // has the task and the report, not the step.
    assert!(body(&bodies, "Your conversation is getting long", "").contains("call_m1"));
    let fresh = body(&bodies, "REPORT:", "Your conversation is getting long");
    assert!(
        fresh.contains("Work on it.") && !fresh.contains("call_m1"),
        "{fresh}"
    );
    assert!(says(&harness.feed, "notice", "handed over"));
    assert!(says(
        &harness.feed,
        "notice",
        "the agent is writing a handover report (you asked, at 0 tokens)"
    ));
}

/// `/handover` while no turn runs. Nothing to hand over before the first
/// message, and after it, the agent hands over when the next message starts
/// its turn, and the report carries that message.
#[cfg(unix)]
#[tokio::test]
async fn a_handover_asked_for_while_idle_happens_when_the_next_turn_starts() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            Box::pin(async move {
                if !body.contains("Second.") {
                    complete("a1", "First done.")
                } else {
                    handing_over(
                        &body,
                        tool_call("m1", SHELL_TOOL, serde_json::json!({"command": "echo hi"})),
                        complete("a2", "Second done."),
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    assert!(harness.live_command("/handover", Source::Terminal));
    assert!(says(
        &harness.feed,
        "output",
        "There is no conversation to hand over"
    ));
    let end = harness
        .turn(Prompt::User("First.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    // A line with words /handover doesn't take isn't the command, so the
    // session refuses it before it runs.
    assert_eq!(command("/handover now"), None);
    assert!(
        harness
            .unknown_command("/handover now", Source::Terminal)
            .is_some_and(|why| why.starts_with("/handover takes nothing after it."))
    );
    harness.live_command("/handover", Source::Terminal);
    assert!(says(
        &harness.feed,
        "output",
        "The main agent hands over when your next message starts its turn"
    ));
    harness.live_command("/handover", Source::Terminal);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Second.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Second done.");
    assert_eq!(handovers(&harness), 1);
    assert!(says(
        &harness.feed,
        "notice",
        "the agent is writing a handover report (you asked, at 10 tokens)"
    ));
    // The report was asked for with the message, before the agent acted on
    // it, and the fresh conversation starts from the conversation's first
    // message and the report, which has the new message.
    let first = body(&bodies, "Second.", "");
    assert!(
        first.contains("Your conversation is getting long"),
        "{first}"
    );
    assert!(!first.contains("call_m1"), "{first}");
    let fresh = body(&bodies, "REPORT:", "Your conversation is getting long");
    assert!(
        fresh.contains("First.") && fresh.contains("Second."),
        "{fresh}"
    );
}

/// `/handover-at` covers a size it can't read, one too small, one over the
/// configured 200k (the conversation goes past 200k without a handover,
/// also after the session is resumed), one over what the model leaves
/// room for (it stops there), and one under the agent's context (it hands
/// over when the next turn starts). The session and the page's status keep
/// the size.
#[cfg(unix)]
#[tokio::test]
async fn handover_sizes_are_checked_kept_and_acted_on() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            Box::pin(async move {
                let before = if body.contains("call_m1") {
                    crate::mock_model::with_input(complete("a2", "Second done."), 260_000)
                } else if body.contains("Second.") {
                    crate::mock_model::with_input(
                        tool_call("m1", SHELL_TOOL, serde_json::json!({"command": "echo hi"})),
                        250_000,
                    )
                } else {
                    crate::mock_model::with_input(complete("a1", "First done."), 150_000)
                };
                handing_over(&body, before, complete("a3", "Third done."))
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let end = harness
        .turn(Prompt::User("First.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    harness.flush_printer().await;
    until(|| harness.handover.input() == Some(150_000)).await;
    let output = |harness: &mut Harness, command: &str| {
        assert!(harness.live_command(command, Source::Terminal));
        texts(&harness.feed, "output").last().unwrap().clone()
    };
    assert!(output(&mut harness, "/handover-at lots").contains("isn't a number of tokens"));
    assert!(output(&mut harness, "/handover-at 5k").contains("too small"));
    assert_eq!(harness.handover.at(), 200_000);
    // The size for the main agent and the workers.
    assert_eq!(
        output(&mut harness, "/handover-at 300k"),
        "The main agent now hands over at 300k tokens of input.\nWorkers now hand over at 300k tokens of input."
    );
    assert_eq!(harness.handover.threshold().get(), Some(300_000));
    assert_eq!(harness.handover.workers_threshold().get(), Some(300_000));
    // Arko closes, and the session is resumed, so its runs go by the size.
    harness.open(true).unwrap();
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Second.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Second done.");
    assert_eq!(handovers(&harness), 0);
    assert!(
        !bodies
            .lock()
            .unwrap()
            .iter()
            .any(|body| body.contains("Your conversation is getting long")),
        "no handover at 250k"
    );
    harness.flush_printer().await;
    until(|| harness.handover.input() == Some(260_000)).await;
    let most = agents::max_handover(&resolve_model("luna").unwrap(), None, &arko_ai::ChatGptWindows::default()).unwrap();
    assert_eq!(
        output(&mut harness, "/handover-at 2000k"),
        format!(
            "The main agent now hands over at {} tokens of input, the largest size Arko allows for its model.\nWorkers now hand over at {} tokens of input, the largest size Arko allows for their model.",
            handover::shown(most),
            handover::shown(most)
        )
    );
    assert_eq!(harness.handover.at(), most);
    // The workers' size stays as asked, and each worker is held under its own
    // model's room.
    assert_eq!(harness.handover.workers_at(), Some(2_000_000));
    assert_eq!(
        remote::Meter::read(harness.gauges.as_ref())
            .settings
            .workers_handover_at,
        most
    );
    let lowered = output(&mut harness, "/handover-at 100,000");
    assert!(
        lowered.starts_with("The main agent now hands over at 100k tokens of input."),
        "{lowered}"
    );
    assert!(lowered.contains("Its context (260k) is over that already. The main agent hands over when your next message starts its turn"), "{lowered}");
    assert_eq!(harness.handover.at(), 100_000);
    assert_eq!(
        harness.session.load_settings().unwrap().main_handover_at,
        Some(100_000)
    );
    assert_eq!(
        harness.session.load_settings().unwrap().workers_handover_at,
        Some(100_000)
    );
    assert_eq!(
        remote::Meter::read(harness.gauges.as_ref())
            .settings
            .handover_at,
        100_000
    );
    assert!(output(&mut harness, "/handover-at").starts_with(
        "The main agent hands over at 100k tokens of input (its latest request was 260k)."
    ));
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Third.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Third done.");
    assert_eq!(handovers(&harness), 1);
}

#[tokio::test]
async fn scoped_handover_sizes_use_the_model_route_and_require_workers() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let output = |harness: &mut Harness, command: &str| {
        assert!(harness.live_command(command, Source::Terminal));
        texts(&harness.feed, "output").last().unwrap().clone()
    };
    assert_eq!(
        output(&mut harness, "/handover-at neon"),
        "Workers on neon hand over at 200k tokens of input, their model's default."
    );
    output(&mut harness, "/handover-at neon 500k");
    output(&mut harness, "/handover-at agy:neon 350k");
    assert_eq!(
        output(&mut harness, "/handover-at gemini-4-neon"),
        "Workers on neon hand over at 500k tokens of input."
    );
    assert_eq!(
        output(&mut harness, "/handover-at agy:neon"),
        "Workers on agy:neon hand over at 350k tokens of input."
    );
    assert_eq!(
        harness
            .session
            .load_settings()
            .unwrap()
            .worker_sizes
            .models
            .len(),
        2
    );
    output(&mut harness, "/handover-at luna 90k");
    assert!(
        output(&mut harness, "/handover-at 300k")
            .contains("Other workers now hand over at 300k tokens of input.")
    );
    harness.settings.max_workers = 0;
    assert!(
        output(&mut harness, "/handover-at r1 300k").starts_with("This session has no workers")
    );
    assert!(output(&mut harness, "/handover-at lots").contains("isn't a number of tokens"));
}

#[tokio::test]
async fn a_lone_handover_argument_can_suggest_a_model() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let output = |harness: &mut Harness, line: &str| {
        assert!(harness.live_command(line, Source::Terminal));
        texts(&harness.feed, "output").last().unwrap().clone()
    };
    assert!(output(&mut harness, "/handover-at noen 500k").contains("Did you mean neon?"));
    assert_eq!(
        output(&mut harness, "/handover-at noen"),
        "`noen` isn't a number of tokens or a model. Did you mean neon?"
    );
    assert_eq!(
        output(&mut harness, "/handover-at lots"),
        "`lots` isn't a number of tokens, such as 200000, 200k or 1.2M."
    );
    assert!(output(&mut harness, "/handover-at 5k").contains("too small"));
    assert!(!output(&mut harness, "/handover-at main noen").contains("Did you mean"));
}

/// Setting the handover size on the page shows the new size once.
#[tokio::test]
async fn setting_the_handover_size_on_the_page_has_one_reply() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    assert!(harness.live_command("/handover-at main 150k", Source::Web));
    assert_eq!(
        texts(&harness.feed, "output"),
        ["The main agent now hands over at 150k tokens of input."]
    );
    assert!(texts(&harness.feed, "notice").is_empty());
    assert_eq!(harness.handover.at(), 150_000);
}

#[tokio::test]
async fn an_openrouter_workers_handover_size_ignores_slug_case() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    harness.live_command(
        "/handover-at openrouter:Anthropic/Claude-Opus-5.5 80k",
        Source::Terminal,
    );
    harness.live_command(
        "/handover-at openrouter:anthropic/claude-opus-5.5",
        Source::Terminal,
    );
    assert_eq!(
        texts(&harness.feed, "output").last().unwrap(),
        "Workers on openrouter:anthropic/claude-opus-5.5 hand over at 80k tokens of input."
    );
    let model = resolve_model("openrouter:ANTHROPIC/CLAUDE-OPUS-5.5").unwrap();
    assert_eq!(
        harness.handover.new_worker_at(&model, Some(100_000)),
        Some(80_000)
    );
}

#[tokio::test]
async fn setting_scoped_handover_sizes_on_the_page_shows_the_effective_sizes() {
    let temp = tempfile::tempdir().unwrap();
    let server = worker_counting_server(10).await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
    harness.live_command("/handover-at neon 500k", Source::Web);
    assert!(says(
        &harness.feed,
        "output",
        "Workers on neon hand over at 500k tokens of input."
    ));
    let end = harness
        .turn(Prompt::User("How many files?".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    harness.live_command("/handover-at r1 60k", Source::Web);
    let answer = |harness: &Harness| texts(&harness.feed, "output").pop().unwrap();
    assert_eq!(answer(&harness), "r1 hands over at 60k tokens of input.");
    harness.live_command("/handover-at r1 default", Source::Web);
    let inherited = answer(&harness);
    assert!(inherited.starts_with("r1 hands over at "), "{inherited}");
    assert!(inherited.ends_with(", its model's default."), "{inherited}");
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A session on the ChatGPT login hands over by itself at 222,800 on its
/// 272k model, below the 244,800 where Codex would compact. Its
/// configuration says so, and Arko doesn't ask too.
#[cfg(unix)]
#[tokio::test]
async fn a_chatgpt_session_hands_over_below_where_codex_compacts() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            Box::pin(async move {
                handing_over(
                    &body,
                    if body.contains("call_m1") {
                        crate::mock_model::with_input(
                            tool_call("m2", SHELL_TOOL, serde_json::json!({"command": "echo hi"})),
                            223_000,
                        )
                    } else {
                        crate::mock_model::with_input(
                            tool_call("m1", SHELL_TOOL, serde_json::json!({"command": "echo hi"})),
                            215_000,
                        )
                    },
                    complete("m3", "Done."),
                )
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
    let model = resolve_model(&harness.settings.main.model).unwrap();
    harness.settings.main.handover_at = Some(agents::default_handover(
        &model,
        Some(providers::OpenAiAuth::ChatGpt), &arko_ai::ChatGptWindows::default(),
    ));
    assert_eq!(harness.settings.main.handover_at, Some(222_800));
    harness.main_config = agents::main_config(&agent_settings_of(&harness)).unwrap();
    let _managers = equip(&mut harness, false);
    assert_eq!(harness.handover.at(), 222_800);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Work long.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(handovers(&harness), 1);
    // Not at 215k, but at 223k.
    assert!(!body(&bodies, "call_m1", "call_m2").contains("Your conversation is getting long"));
    assert!(body(&bodies, "Your conversation is getting long", "").contains("call_m2"));
    assert!(says(
        &harness.feed,
        "notice",
        "the agent is writing a handover report (at 223k tokens)"
    ));
}

/// A tool that returns `0` bytes of text, meaning a large result.
#[derive(Debug)]
struct Big(usize);

#[async_trait::async_trait]
impl Tool for Big {
    fn definition(&self) -> arko_agents::ToolDefinition {
        arko_agents::ToolDefinition {
            name: "big".into(),
            description: "Returns a large text.".into(),
            output_based_example: None,
            parameters: Vec::new(),
            parallel_safe: true,
            read_only: false,
            tool_type_details: arko_agents::ToolTypeDetails::DeveloperDefined,
            raw_json_schema_override: None,
        }
    }

    async fn execute(
        &self,
        _: &arko_agents::TaskContext<'_>,
        _: std::collections::HashMap<String, serde_json::Value>,
    ) -> Result<String, arko_agents::ToolError> {
        let line = "a line of the large result, as a log or a listing has them\n";
        Ok(line.repeat(self.0 / line.len()))
    }
}

/// How a turn on the ChatGPT login goes when its first call returns
/// `bytes` of text at 240k tokens of input, 10k under the handover size, giving
/// whether it ends answered, how many requests the backend refused for
/// their size, the page's notices, the handovers, the reply, and the
/// requests' bodies. The mock backend counts a request's tokens as 240k
/// for the first one plus 3 bytes a token for what was added since, and
/// refuses one over 272k, as the ChatGPT backend does.
async fn over_the_limit(bytes: usize) -> (bool, usize, Vec<String>, usize, String, Bodies) {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let refused = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let server = ModelServer::start(Arc::new({
        let (bodies, refused) = (bodies.clone(), refused.clone());
        move |_, body: String| {
            let tokens = {
                let mut bodies = bodies.lock().unwrap();
                bodies.push(body.clone());
                240_000 + body.len().saturating_sub(bodies[0].len()) / 3
            };
            let refused = refused.clone();
            Box::pin(async move {
                if tokens > arko_ai::input_limit::CHATGPT_OAUTH_MAX_INPUT_TOKENS {
                    refused.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    return crate::mock_model::overflow();
                }
                let turn = handing_over(
                    &body,
                    if body.contains("call_m1") {
                        complete("m2", "Done without a handover.")
                    } else {
                        tool_call("m1", "big", serde_json::json!({}))
                    },
                    complete("m3", "Done after the handover."),
                );
                crate::mock_model::with_input(turn, tokens)
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.chatgpt_client(), true);
    harness.settings.main.handover_at = Some(250_000);
    harness.main_config = agents::main_config(&agent_settings_of(&harness)).unwrap();
    harness
        .main_config
        .tool_config
        .available_tool_names
        .push("big".into());
    let _managers = equip(&mut harness, false);
    harness.tools.push(Arc::new(Big(bytes)));
    harness.open(false).unwrap();
    assert_eq!(harness.handover.at(), 250_000);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Read the large result.".into()), &mut inputs),
    )
    .await
    .unwrap();
    harness.flush_printer().await;
    let answered = matches!(end, TurnEnd::Answered);
    let (handovers, reply) = if answered {
        (handovers(&harness), summary(&harness))
    } else {
        (0, String::new())
    };
    (
        answered,
        refused.load(std::sync::atomic::Ordering::SeqCst),
        texts(&harness.feed, "notice"),
        handovers,
        reply,
        bodies,
    )
}

/// One tool result (300 KB, about 100k tokens) takes the next request
/// past the ChatGPT login's limit just before the handover size, by less
/// than arko's lower bound (10 bytes a token) sees, so it goes into the
/// conversation whole. arko asks for the handover report in that request,
/// as its estimate is past the size. The backend refuses it, arko
/// shortens the result and sends it again, and the handover goes ahead.
/// The user sees the refusal as an error notice.
#[cfg(unix)]
#[tokio::test]
async fn a_result_past_the_input_limit_is_shortened_after_a_refusal_and_the_handover_goes_ahead() {
    let (answered, refused, notices, handovers, reply, bodies) = over_the_limit(300_000).await;
    assert!(answered, "{notices:#?}");
    assert_eq!(reply, "Done after the handover.");
    assert_eq!(handovers, 1);
    assert_eq!(refused, 1);
    assert!(
        notices.iter().any(|text| text.starts_with(
            "The request was over the model's input limit, so the result of big was shortened and the request is sent again (1/2)"
        )),
        "{notices:#?}"
    );
    // The report was asked for in the request the result first went in.
    let whole = body(&bodies, "call_m1", "Shortened");
    assert!(whole.len() > 300_000 && whole.contains("Your conversation is getting long"));
    assert!(body(&bodies, "Shortened", "REPORT:").contains("Your conversation is getting long"));
}

/// A result so large (1 MB) that even arko's lower bound puts the request
/// past the limit, so arko shortens it as it joins the conversation, before
/// sending, and the backend refuses nothing. What is left is under the
/// handover size, so this turn ends without one.
#[cfg(unix)]
#[tokio::test]
async fn a_result_far_past_the_input_limit_is_shortened_before_sending() {
    let (answered, refused, notices, handovers, reply, bodies) = over_the_limit(1_000_000).await;
    assert!(answered, "{notices:#?}");
    assert_eq!(reply, "Done without a handover.");
    assert_eq!(refused, 0, "{notices:#?}");
    assert_eq!(handovers, 0);
    let shortened = body(&bodies, "call_m1", "");
    assert!(shortened.contains("Shortened") && shortened.len() < 100_000);
}

/// The interface lists a machine may have, by how many links other
/// devices can open.
fn made_up(interfaces: &[(&str, &str)]) -> Vec<remote::Interface> {
    interfaces
        .iter()
        .map(|(name, ip)| remote::Interface {
            name: name.to_string(),
            ip: ip.parse().unwrap(),
            physical: None,
        })
        .collect()
}

/// `/remote qr` picks the first link other devices can open, or the one
/// named. With none, or a name that has none, it says why.
#[test]
fn the_qr_code_shows_the_first_link_or_the_one_named() {
    let any: std::net::SocketAddr = "0.0.0.0:8765".parse().unwrap();
    let ranked =
        |interfaces: &[(&str, &str)]| remote::ranked_links(any, "k", made_up(interfaces), None).0;
    // None, only this machine.
    let local = remote::ranked_links("127.0.0.1:8765".parse().unwrap(), "k", Vec::new(), None).0;
    let error = qr_link(&local, "", "127.0.0.1:8765".parse().unwrap()).unwrap_err();
    assert!(
        error.starts_with("Only this machine can open the page (it listens on 127.0.0.1:8765)"),
        "{error}"
    );
    let lonely = ranked(&[("lo", "127.0.0.1")]);
    assert!(
        qr_link(&lonely, "", any)
            .unwrap_err()
            .starts_with("Only this machine")
    );
    // One.
    let one = ranked(&[("ens33", "192.168.1.12")]);
    assert_eq!(
        qr_link(&one, "", any).unwrap().interface.as_deref(),
        Some("ens33")
    );
    assert_eq!(
        qr_link(&one, "192.168.1.12", any)
            .unwrap()
            .interface
            .as_deref(),
        Some("ens33")
    );
    // Several, with the LAN first and the others by name.
    let several = ranked(&[
        ("wg0-mullvad", "10.64.1.2"),
        ("tailscale0", "100.101.102.103"),
        ("ens33", "192.168.1.12"),
    ]);
    assert_eq!(
        qr_link(&several, "", any).unwrap().interface.as_deref(),
        Some("ens33")
    );
    assert_eq!(
        qr_link(&several, "tailscale0", any).unwrap().kind,
        remote::LinkKind::Tailscale
    );
    assert_eq!(
        qr_link(&several, "wg0-mullvad", any).unwrap().kind,
        remote::LinkKind::Vpn
    );
    // An unknown name, or this machine's.
    for name in ["wlan9", "lo", "127.0.0.1"] {
        assert_eq!(
            qr_link(&several, name, any).unwrap_err(),
            format!(
                "The page has no link on `{name}`. Its links are on ens33, tailscale0, wg0-mullvad."
            )
        );
    }
}

#[tokio::test]
async fn a_line_prompt_shows_the_one_time_link_on_its_own_line() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let lines = recording(&mut harness, false);
    let page = harness.announce_remote("127.0.0.1:8765".parse().unwrap(), "sample");
    assert!(lines.0.lock().unwrap().contains(&page.links[0].url));
    assert!(texts(&harness.feed, "output").is_empty());
}

/// `/remote qr` at the terminal, with the page off, on this machine only,
/// and on every interface, where it draws the code of the first link,
/// and says so for a name that has no link.
#[tokio::test]
async fn remote_qr_draws_the_code_or_says_why_not() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let lines = recording(&mut harness, false);
    let shown = |harness: &mut Harness, interface: &str| {
        let start = lines.0.lock().unwrap().len();
        harness.remote_qr(interface);
        remote::plain(&lines.0.lock().unwrap()[start..].join("\n"))
    };
    assert_eq!(
        shown(&mut harness, ""),
        "The web page isn't on. /remote starts it."
    );
    harness
        .start_remote(remote::Bind {
            ip: std::net::Ipv4Addr::LOCALHOST.into(),
            port: Some(0),
        })
        .await;
    assert!(shown(&mut harness, "").starts_with("Only this machine can open the page"));
    harness
        .start_remote(remote::Bind {
            ip: std::net::Ipv4Addr::UNSPECIFIED.into(),
            port: Some(0),
        })
        .await;
    let addr = harness.remote.as_ref().unwrap().addr();
    let (links, _) = remote::links(addr, &harness.gauges.pairing.code());
    let code = shown(&mut harness, "");
    match links.iter().find(|link| !link.loopback) {
        // This machine has a network, so the code of its best link.
        Some(link) => {
            let mut printed = code.lines();
            let name = link.interface.as_deref().unwrap();
            let label = format!("{name} ({})", link.kind.label());
            assert!(printed.any(|line| line == label));
            assert!(printed.next() == Some(link.url.as_str()));
            assert!(printed.count() > 10);
        }
        None => assert!(code.starts_with("Only this machine"), "{code}"),
    }
    let unknown = shown(&mut harness, "no-such-interface");
    assert!(
        unknown.starts_with("The page has no link on `no-such-interface`"),
        "{unknown}"
    );
    harness.stop_remote().await;
}

/// Without a terminal, the web page is someone to answer approvals while
/// it is served, and no longer once it is turned off.
#[tokio::test]
async fn the_web_page_answers_approvals_while_it_is_served() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), false);
    let approvals = harness.asker.approvals.clone();
    assert!(!approvals.can_answer());
    harness
        .start_remote(remote::Bind {
            ip: std::net::Ipv4Addr::LOCALHOST.into(),
            port: Some(0),
        })
        .await;
    assert!(harness.remote.is_some());
    assert!(approvals.can_answer());
    harness.stop_remote().await;
    assert!(!approvals.can_answer());
}

/// A page moved to another port is someone to answer approvals all the
/// way, with no moment between the old page and the new one when no one
/// is.
#[tokio::test]
async fn the_web_page_answers_approvals_as_it_moves_to_another_port() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), false);
    let approvals = harness.asker.approvals.clone();
    let local = |port| remote::Bind {
        ip: std::net::Ipv4Addr::LOCALHOST.into(),
        port: Some(port),
    };
    harness.start_remote(local(0)).await;
    let old = harness.remote.as_ref().unwrap().addr().port();
    // (A port free now, for the page to move to.)
    let free = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let moving = Arc::new(AtomicBool::new(true));
    let watch = {
        let (approvals, moving) = (approvals.clone(), moving.clone());
        std::thread::spawn(move || {
            let mut unanswerable = false;
            while moving.load(Ordering::SeqCst) {
                unanswerable |= !approvals.can_answer();
            }
            unanswerable
        })
    };
    let page = harness.serve_page(local(free)).await.unwrap();
    moving.store(false, Ordering::SeqCst);
    assert!(
        !watch.join().unwrap(),
        "no one could answer approvals as the page moved"
    );
    assert_eq!(page.addr.port(), free);
    assert_ne!(free, old);
    assert!(approvals.can_answer());
    harness.stop_remote().await;
}

/// The page's sessions outlast the page, so a page started again on
/// another port lets a browser in without a link, and `/remote off` ends
/// them.
#[tokio::test]
async fn the_pages_sessions_outlast_the_page_and_end_when_it_is_turned_off() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let local = remote::Bind {
        ip: std::net::Ipv4Addr::LOCALHOST.into(),
        port: Some(0),
    };
    harness.start_remote(local).await;
    let base = format!("http://{}", harness.remote.as_ref().unwrap().addr());
    let code = harness.gauges.pairing.code();
    let http = arko_ai::http_client();
    let opened = http
        .post(format!("{base}/api/session"))
        .header("content-type", "application/json")
        .body(format!(r#"{{"key": "{code}"}}"#))
        .send()
        .await
        .unwrap();
    assert_eq!(opened.status(), 202);
    let pairing = &harness.gauges.pairing;
    pairing.answer(pairing.requests()[0].id, true).unwrap();
    let cookie = opened.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    // The page starts again, on another port. The cookie for the old port
    // is still good on the new one's name.
    harness.stop_remote().await;
    harness.start_remote(local).await;
    let base = format!("http://{}", harness.remote.as_ref().unwrap().addr());
    let port = harness.remote.as_ref().unwrap().addr().port();
    let token = cookie.split_once('=').unwrap().1;
    let again = format!("arko_remote_{port}={token}");
    let checked = |base: String, again: String| {
        let http = http.clone();
        async move {
            http.get(format!("{base}/api/session"))
                .header("cookie", again)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(checked(base.clone(), again.clone()).await, 204);
    // Turned off and on, the page lets it in no more.
    harness.stop_page().await;
    harness.start_remote(local).await;
    let base = format!("http://{}", harness.remote.as_ref().unwrap().addr());
    let port = harness.remote.as_ref().unwrap().addr().port();
    let again = format!("arko_remote_{port}={token}");
    assert_eq!(checked(base, again).await, 401);
    harness.stop_remote().await;
}

/// A device that opens a link waits until `/remote allow` lets it in or
/// `/remote deny` turns it away. With several waiting, each is answered
/// by its number.
#[tokio::test]
async fn remote_allow_and_deny_answer_the_devices_that_wait() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    harness
        .start_remote(remote::Bind {
            ip: std::net::Ipv4Addr::LOCALHOST.into(),
            port: Some(0),
        })
        .await;
    let base = format!("http://{}", harness.remote.as_ref().unwrap().addr());
    let http = arko_ai::http_client();
    let opens = |harness: &Harness, agent: &str| {
        let request = http
            .post(format!("{base}/api/session"))
            .header("user-agent", agent)
            .body(serde_json::json!({ "key": harness.gauges.pairing.code() }).to_string());
        async move {
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 202);
            let cookie = response.headers()["set-cookie"].to_str().unwrap();
            cookie.split(';').next().unwrap().to_string()
        }
    };
    let standing = |cookie: String| {
        let request = http
            .get(format!("{base}/api/session"))
            .header("cookie", cookie);
        async move { request.send().await.unwrap().status().as_u16() }
    };
    let says = |harness: &mut Harness, command: &str| {
        harness.mirrored(|harness| harness.answer_device(command));
        texts(&harness.feed, "output")
            .last()
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(
        says(&mut harness, "allow"),
        "No device asks to open the web page."
    );
    let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 19_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.1 Mobile/15E148 Safari/604.1";
    let phone = opens(&harness, iphone).await;
    assert_eq!(standing(phone.clone()).await, 202);
    harness.mirrored(|harness| harness.answer_device("allow"));
    assert_eq!(standing(phone).await, 204);
    assert!(
        texts(&harness.feed, "notice")
            .contains(&"Safari on iPhone (this computer) can open the web page.".to_string())
    );

    let laptop = opens(
        &harness,
        "Mozilla/5.0 (X11; Linux x86_64; rv:150.0) Gecko/20100101 Firefox/150.0",
    )
    .await;
    let script = opens(&harness, "curl/8.5.0").await;
    assert_eq!(
        says(&mut harness, "allow"),
        "2 devices ask to open the web page. /remote allow N lets one in, and /remote deny N turns it away.\n  2  Firefox on Linux (this computer)\n  3  curl (this computer)"
    );
    assert_eq!(
        says(&mut harness, "deny 3"),
        "Turned away curl (this computer)."
    );
    assert_eq!(standing(script).await, 401);
    harness.mirrored(|harness| harness.answer_device("allow 2"));
    assert_eq!(standing(laptop).await, 204);
    assert_eq!(
        says(&mut harness, "allow 9"),
        "No device asks as request 9."
    );
    assert_eq!(
        says(&mut harness, "deny x"),
        "`x` isn't a request's number."
    );
    harness.stop_remote().await;
}

/// While the full-screen view shows the transcript, which the page's clients
/// read too, the page's links stay out of it. It says where the page is
/// served, and the view shows the links.
#[tokio::test]
async fn the_full_screen_transcript_keeps_the_links_code_out() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    harness.output.to_feed(harness.feed.clone());
    harness
        .start_remote(remote::Bind {
            ip: std::net::Ipv4Addr::LOCALHOST.into(),
            port: Some(0),
        })
        .await;
    let mut codes = vec![harness.gauges.pairing.code()];
    for command in ["/remote", "/remote qr", "/remote qr lo"] {
        harness.remote_command(command).await;
        codes.push(harness.gauges.pairing.code());
    }
    let said: Vec<String> = harness
        .feed
        .subscribe()
        .0
        .items
        .into_iter()
        .map(|item| item.text)
        .collect();
    for text in &said {
        assert!(!text.contains("#key="), "{text}");
        for code in &codes {
            assert!(!text.contains(code.as_str()), "{text}");
        }
    }
    let addr = harness.remote.as_ref().unwrap().addr();
    assert!(
        said.iter().any(|text| text
            == &format!(
                "The web page is served at these addresses.\n  http://{addr}/\n/remote shows its links."
            )),
        "{said:?}"
    );
    harness.stop_remote().await;
}

/// `/remote off` ends the page's sessions also when the page isn't on.
#[tokio::test]
async fn remote_off_ends_the_sessions_when_the_page_isnt_on() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let local = remote::Bind {
        ip: std::net::Ipv4Addr::LOCALHOST.into(),
        port: Some(0),
    };
    harness.start_remote(local).await;
    let addr = harness.remote.as_ref().unwrap().addr();
    let code = harness.gauges.pairing.code();
    let http = arko_ai::http_client();
    let opened = http
        .post(format!("http://{addr}/api/session"))
        .header("content-type", "application/json")
        .body(format!(r#"{{"key": "{code}"}}"#))
        .send()
        .await
        .unwrap();
    assert_eq!(opened.status(), 202);
    let pairing = &harness.gauges.pairing;
    pairing.answer(pairing.requests()[0].id, true).unwrap();
    let token = opened.headers()["set-cookie"].to_str().unwrap();
    let token = token.split(';').next().unwrap().split_once('=').unwrap().1;
    let token = token.to_string();
    harness.stop_remote().await;
    harness.remote_command("/remote off").await;
    harness.start_remote(local).await;
    let addr = harness.remote.as_ref().unwrap().addr();
    let checked = http
        .get(format!("http://{addr}/api/session"))
        .header("cookie", format!("arko_remote_{}={token}", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(checked.status(), 401);
    harness.stop_remote().await;
}

/// Agents in Claude Code are offered Arko's tools only, so outside access
/// reaches them as it reaches the others. The command guard and the file
/// tools' hook decide their calls, and they read the note.
#[cfg(unix)]
#[tokio::test]
async fn outside_access_reaches_agents_in_claude_code() {
    let temp = tempfile::tempdir().unwrap();
    let fake = temp.path().join("fake");
    std::fs::create_dir_all(&fake).unwrap();
    let outside = OutsideDir::new();
    let allowed = outside.0.join("outside.txt");
    let refused = outside.0.join("outside-2.txt");
    let command = outside_command();
    let turn = |path: &Path, summary: &str| {
        serde_json::json!([
            {"tool": "mcp__arko__shell", "input": {"command": command}},
            {"tool": "mcp__arko__write_file", "input": {"path": path.display().to_string(), "content": "x"}},
            {"tool": "mcp__arko__complete_task", "input": {"summary": summary}},
        ])
    };
    let script = serde_json::json!([turn(&allowed, "On."), turn(&refused, "Off.")]);
    std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let cc = ModelSettings {
        model: "cc:claude-opus-5-5".into(),
        effort: Effort::High,
        fast: false,
        cache_1h: false,
        handover_at: None,
    };
    let managers = on_models(&mut harness, &cc, &cc, &fake_claude_code(&fake));
    for (switch, message, reply) in [
        ("/outside on", "Act outside.", "On."),
        ("/outside off", "Again.", "Off."),
    ] {
        assert!(harness.live_command(switch, Source::Terminal));
        let end = tokio::time::timeout(
            Duration::from_secs(60),
            harness.turn(Prompt::User(message.into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), reply);
    }
    assert_eq!(std::fs::read_to_string(&allowed).unwrap(), "x");
    assert!(!refused.exists());
    let (log, _) = fake_log(&fake);
    let results: Vec<(String, bool, String)> = log
        .iter()
        .filter(|entry| entry["event"] == "post")
        .filter(|entry| {
            entry["tool"] == "mcp__arko__shell" || entry["tool"] == "mcp__arko__write_file"
        })
        .map(|entry| {
            (
                entry["tool"].as_str().unwrap().to_string(),
                entry["is_error"] == true,
                entry["output"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    assert_eq!(results.len(), 4, "{results:#?}");
    assert!(!results[0].1 && !results[1].1, "on: {results:#?}");
    assert!(
        results[2].1 && results[2].2.contains(GUARD_REFUSAL),
        "{results:#?}"
    );
    assert!(
        results[3].1 && results[3].2.contains(HOOK_REFUSAL),
        "{results:#?}"
    );
    let told = log
        .iter()
        .map(|entry| entry.to_string())
        .collect::<String>();
    assert!(told.contains(ON_NOTE) && told.contains(OFF_NOTE), "{told}");
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}

/// The main agent on `cc:opus`, through arko's scripted stand-in for the
/// `claude` CLI with `script`.
fn in_claude_code(
    temp: &Path,
    script: serde_json::Value,
) -> (
    Harness,
    Inputs,
    mpsc::UnboundedSender<Input>,
    Managers,
    PathBuf,
) {
    let fake = temp.join("fake");
    std::fs::create_dir_all(&fake).unwrap();
    std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
    let (mut harness, inputs, sender) = harness(temp, LLMClient::new(), true);
    let cc = ModelSettings {
        model: "cc:claude-opus-5-5".into(),
        effort: Effort::High,
        fast: false,
        cache_1h: false,
        handover_at: None,
    };
    let managers = on_models(&mut harness, &cc, &cc, &fake_claude_code(&fake));
    (harness, inputs, sender, managers, fake)
}

/// The user messages the stand-in CLI received.
fn sent_to_claude_code(fake: &Path) -> Vec<String> {
    let (log, _) = fake_log(fake);
    log.iter()
        .filter(|entry| entry["event"] == "user")
        .map(|entry| entry["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// The feed's calls, with their outcomes.
fn call_outcomes(feed: &remote::Feed) -> Vec<(String, String)> {
    feed.subscribe()
        .0
        .items
        .iter()
        .filter_map(|item| {
            let item = serde_json::to_value(item).unwrap();
            (item["kind"] == "call").then(|| {
                (
                    item["text"].as_str().unwrap_or_default().to_string(),
                    item["outcome"].as_str().unwrap_or_default().to_string(),
                )
            })
        })
        .collect()
}

/// A note the user types while the main agent works in Claude Code goes to
/// the CLI with the next call's hook, as the user's message. Claude Code
/// takes it into the turn at the tool boundary after that call, and the
/// feed shows it as read from then on, while the turn goes on.
#[cfg(unix)]
#[tokio::test]
async fn a_note_typed_during_a_turn_in_claude_code_is_read_once_the_agent_has_it() {
    let temp = tempfile::tempdir().unwrap();
    let gate = |name: &str| temp.path().join(name);
    let wait_for = |name: &str| {
        let gate = gate(name).display().to_string();
        format!("for i in $(seq 400); do [ -e {gate} ] && break; sleep 0.05; done")
    };
    let script = serde_json::json!([[
        {"tool": "mcp__arko__shell", "input": {"command": wait_for("typed")}},
        {"tool": "mcp__arko__shell", "input": {"command": wait_for("read")}},
        {"tool": "mcp__arko__complete_task", "input": {"summary": "Done."}},
    ]]);
    let (mut harness, mut inputs, sender, managers, fake) = in_claude_code(temp.path(), script);
    let feed = harness.feed.clone();
    let note = |feed: &remote::Feed| {
        feed.subscribe()
            .0
            .items
            .into_iter()
            .find(|item| item.text == "Use tabs.")
    };
    let typing = tokio::spawn({
        let (typed, read) = (gate("typed"), gate("read"));
        async move {
            until(|| !call_outcomes(&feed).is_empty()).await;
            sender.send(Input::Line("Use tabs.".into())).unwrap();
            until(|| note(&feed).is_some_and(|item| item.pending)).await;
            std::fs::write(typed, "").unwrap();
            // The second call still runs, so the turn goes on.
            until(|| note(&feed).is_some_and(|item| !item.pending)).await;
            std::fs::write(read, "").unwrap();
            sender
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Work on it.".into()), &mut inputs),
    )
    .await
    .unwrap();
    let _sender = typing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    let (log, _) = fake_log(&fake);
    let typed: Vec<&serde_json::Value> = log
        .iter()
        .filter(|entry| entry["event"] == "midturn")
        .collect();
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert!(
        typed[0]["text"].as_str().unwrap().contains("Use tabs."),
        "{typed:?}"
    );
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}

/// A main agent in Claude Code compacts at the handover size instead of
/// handing over. The call it makes there is held, Claude Code's `/compact`
/// runs in the same conversation, and the agent makes the call again from
/// the summary. The transcript says it in one line.
#[cfg(unix)]
#[tokio::test]
async fn a_main_agent_in_claude_code_compacts_at_the_handover_size() {
    let temp = tempfile::tempdir().unwrap();
    let script = serde_json::json!([
        [
            {"tool": "mcp__arko__shell", "input": {"command": "echo one"}, "input_tokens": 1000},
            {"tool": "mcp__arko__shell", "input": {"command": "echo two"}, "input_tokens": 642_000},
            {"text": "Not reached: the turn was interrupted."},
        ],
        {"compact": {"pre_tokens": 642_000, "post_tokens": 38_000}},
        [
            {"tool": "mcp__arko__shell", "input": {"command": "echo two"}, "input_tokens": 40_000},
            {"tool": "mcp__arko__complete_task", "input": {"summary": "Done after the compaction."}},
        ],
    ]);
    let (mut harness, mut inputs, _sender, managers, fake) = in_claude_code(temp.path(), script);
    assert!(harness.handover.compacts());
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Work on it.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Done after the compaction.");
    assert_eq!(handovers(&harness), 0);
    harness.flush_printer().await;
    assert!(says(
        &harness.feed,
        "notice",
        "Claude Code compacted the conversation from 642k to 38k tokens"
    ));
    assert!(!says(&harness.feed, "notice", "handed over"));
    let calls = call_outcomes(&harness.feed);
    assert!(
        calls.iter().any(
            |(text, outcome)| text.contains("echo two") && outcome == "held for the compaction"
        ),
        "{calls:#?}"
    );
    let sent = sent_to_claude_code(&fake);
    assert_eq!(sent.len(), 3, "{sent:#?}");
    assert_eq!(sent[1], "/compact");
    assert!(sent[2].contains("echo two"), "{}", sent[2]);
    // One Claude Code conversation throughout.
    let (log, _) = fake_log(&fake);
    assert_eq!(
        log.iter().filter(|entry| entry["event"] == "argv").count(),
        1
    );
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}

/// `/handover` on a main agent in Claude Code compacts. While no turn
/// runs, Claude Code compacts the conversation when the next message
/// starts its turn, before the agent reads the message.
#[cfg(unix)]
#[tokio::test]
async fn handover_compacts_a_main_agent_in_claude_code() {
    let temp = tempfile::tempdir().unwrap();
    let script = serde_json::json!([
        [{"tool": "mcp__arko__complete_task", "input": {"summary": "First done."}, "input_tokens": 1500}],
        {"compact": {"pre_tokens": 1500, "post_tokens": 400}},
        [{"tool": "mcp__arko__complete_task", "input": {"summary": "Second done."}}],
    ]);
    let (mut harness, mut inputs, _sender, managers, fake) = in_claude_code(temp.path(), script);
    assert!(harness.live_command("/handover", Source::Terminal));
    assert!(says(
        &harness.feed,
        "output",
        "There is no conversation to compact"
    ));
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("First.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    harness.live_command("/handover-at", Source::Terminal);
    assert!(says(
        &harness.feed,
        "output",
        "Claude Code compacts the main agent's conversation at 200k tokens of input"
    ));
    harness.live_command("/handover", Source::Terminal);
    assert!(says(
        &harness.feed,
        "output",
        "Claude Code compacts the main agent's conversation when your next message starts its turn"
    ));
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Second.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Second done.");
    assert_eq!(handovers(&harness), 0);
    harness.flush_printer().await;
    assert!(says(
        &harness.feed,
        "notice",
        "Claude Code compacted the conversation from 1.5k to 400 tokens"
    ));
    let sent = sent_to_claude_code(&fake);
    assert_eq!(sent.len(), 3, "{sent:#?}");
    assert_eq!(sent[1], "/compact");
    assert!(sent[2].contains("Second."), "{}", sent[2]);
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}

/// A main agent in Claude Code shows what it writes beside its calls, meaning its
/// thinking, folded, then each response's text, an item of its own before
/// the call it goes with, with text replies and with `complete_task`. The
/// page reads the text as such. Restored, the session shows the text and
/// the reply again, in their order (its thinking isn't kept).
#[cfg(unix)]
#[tokio::test]
async fn a_main_agent_in_claude_code_shows_its_thinking_and_text_beside_its_calls() {
    for text_replies in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let list = serde_json::json!({"directory": "."});
        let end = if text_replies {
            serde_json::json!({"text": "Done: the workspace is listed."})
        } else {
            serde_json::json!({
                "tool": "mcp__arko__complete_task",
                "input": {"summary": "Done: the workspace is listed."},
            })
        };
        let script = serde_json::json!([[
            {"thinking": "The user wants the files.\nList them first."},
            {"text": "Listing the files.", "continues": true},
            {"tool": "mcp__arko__list_files", "input": list, "continues": true},
            {"text": "Halfway: the files are listed."},
            {"tool": "mcp__arko__list_files", "input": list, "continues": true},
            end,
        ]]);
        let (mut harness, mut inputs, _sender, managers, _fake) =
            in_claude_code(temp.path(), script);
        if text_replies {
            harness.text_replies_command("on");
            assert!(harness.main_config.tool_config.ends_task_with_text());
        }
        let end = tokio::time::timeout(
            Duration::from_secs(60),
            harness.turn(Prompt::User("What's in the workspace?".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered), "{text_replies}");
        assert_eq!(summary(&harness), "Done: the workspace is listed.");
        let shown: Vec<(String, String)> = shown(&harness.feed)
            .into_iter()
            .filter(|(kind, _, _)| ["thinking", "text", "call", "reply"].contains(&kind.as_str()))
            .map(|(kind, text, _)| (kind, text))
            .collect();
        let kinds: Vec<&str> = shown.iter().map(|(kind, _)| kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["thinking", "text", "call", "text", "call", "reply"],
            "{text_replies}: {shown:#?}"
        );
        assert_eq!(shown[0].1, "The user wants the files.\nList them first.");
        assert_eq!(shown[1].1, "Listing the files.");
        assert_eq!(shown[3].1, "Halfway: the files are listed.");
        assert_eq!(shown[5].1, "Done: the workspace is listed.");
        let (snapshot, _) = harness.feed.subscribe();
        let text = snapshot
            .items
            .iter()
            .find(|item| item.text == "Halfway: the files are listed.")
            .unwrap();
        let read: crate::remote::protocol::ItemData =
            serde_json::from_value(serde_json::to_value(text).unwrap()).unwrap();
        assert_eq!((read.agent.as_str(), read.kind), (MAIN, remote::Kind::Text));

        // Arko closes, and the session is resumed.
        let before = harness.feed.subscribe().0.items.len();
        harness.crew.as_ref().unwrap().shutdown().await;
        harness.open(true).unwrap();
        harness.banner_end(false);
        let restored: Vec<(remote::Kind, String)> = harness.feed.subscribe().0.items[before..]
            .iter()
            .filter(|item| item.is_main())
            .filter(|item| {
                matches!(
                    item.kind,
                    remote::Kind::Thinking | remote::Kind::Text | remote::Kind::Reply
                )
            })
            .map(|item| (item.kind, item.text.clone()))
            .collect();
        assert_eq!(
            restored,
            [
                (remote::Kind::Text, "Listing the files.".to_string()),
                (
                    remote::Kind::Text,
                    "Halfway: the files are listed.".to_string()
                ),
                (
                    remote::Kind::Reply,
                    "Done: the workspace is listed.".to_string()
                ),
            ],
            "{text_replies}"
        );
        harness.crew.as_ref().unwrap().shutdown().await;
        managers.shutdown().await;
    }
}

/// A main agent in Claude Code with text replies answers with `message_user`
/// mid-turn, as it does without them. Arko's tool is served to the CLI (the
/// model sees it as `mcp__arko__message_user`, and the instructions name it
/// `message_user`), the message shows in its order, and the turn ends with
/// the plain reply.
#[cfg(unix)]
#[tokio::test]
async fn a_main_agent_in_claude_code_with_text_replies_answers_with_message_user() {
    let temp = tempfile::tempdir().unwrap();
    let script = serde_json::json!([[
        {"text": "Looking at it.", "continues": true},
        {"tool": "mcp__arko__message_user", "input": {"message": "Halfway: two files to go."}, "continues": true},
        {"text": "Done: nothing left to do."},
    ]]);
    let (mut harness, mut inputs, _sender, managers, fake) = in_claude_code(temp.path(), script);
    harness.text_replies_command("on");
    assert!(harness.main_config.tool_config.ends_task_with_text());
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Check the files.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Done: nothing left to do.");
    let shown: Vec<(String, String)> = shown(&harness.feed)
        .into_iter()
        .filter(|(kind, _, _)| ["text", "message", "call", "reply"].contains(&kind.as_str()))
        .map(|(kind, text, _)| (kind, text))
        .collect();
    let item = |kind: &str, text: &str| (kind.to_string(), text.to_string());
    assert_eq!(
        shown,
        [
            item("text", "Looking at it."),
            item("message", "Halfway: two files to go."),
            item("reply", "Done: nothing left to do."),
        ]
    );
    let (log, argv) = fake_log(&fake);
    let served: Vec<String> = log.iter().find(|entry| entry["event"] == "tools").unwrap()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        served.contains(&message::MESSAGE_USER.to_string()),
        "{served:?}"
    );
    assert!(!served.contains(&"complete_task".to_string()), "{served:?}");
    let prompt = after(&argv, "--system-prompt").unwrap();
    assert!(prompt.contains("answer it with `message_user` and carry on with your work"));
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}

/// A worker in Claude Code that was running when Arko closed goes on when
/// the session resumes. Its Claude Code session resumes, without a message
/// from the lead, and its report reaches the lead.
#[cfg(unix)]
#[tokio::test]
async fn resuming_a_session_restarts_its_workers_in_claude_code() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let kept = bodies.clone();
    let server = ModelServer::start(Arc::new(move |_, body: String| {
        kept.lock().unwrap().push(body.clone());
        Box::pin(async move {
            if body.contains("Recovered the worker.") {
                complete("m3", "Worker recovery finished.")
            } else if body.contains("call_m1") {
                complete("m2", "Worker is running.")
            } else {
                tool_call(
                    "m1",
                    crew::START_AGENT,
                    serde_json::json!({"agent": WORKER, "task": "Resume this work."}),
                )
            }
        })
    }))
    .await;
    let fake = temp.path().join("fake");
    std::fs::create_dir_all(&fake).unwrap();
    // The worker's first turn runs a long command, until Arko closes. Its
    // second, as it resumes, reports.
    let script = serde_json::json!([
        [{"tool": "mcp__arko__shell", "input": {"command": "sleep 30"}}],
        [{"tool": "mcp__arko__complete_task", "input": {"summary": "Recovered the worker."}}],
    ]);
    std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let main = harness.settings.main.clone();
    let cc = ModelSettings {
        model: "cc:claude-opus-5-5".into(),
        effort: Effort::High,
        fast: false,
        cache_1h: false,
        handover_at: None,
    };
    let managers = on_models(&mut harness, &main, &cc, &fake_claude_code(&fake));
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Start it.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Worker is running.");
    // Its command runs.
    until(|| {
        std::fs::read_to_string(fake.join("log.jsonl"))
            .unwrap_or_default()
            .lines()
            .any(|line| line.contains(r#""event": "pre", "tool": "mcp__arko__shell""#))
    })
    .await;
    harness.crew.as_ref().unwrap().shutdown().await;
    harness.open(true).unwrap();
    let end = tokio::time::timeout(Duration::from_secs(30), harness.finish_workers(&mut inputs))
        .await
        .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Worker recovery finished.");
    let (log, _) = fake_log(&fake);
    let argvs: Vec<Vec<String>> = log
        .iter()
        .filter(|entry| entry["event"] == "argv")
        .map(|entry| serde_json::from_value(entry["argv"].clone()).unwrap())
        .collect();
    assert_eq!(argvs.len(), 2, "{argvs:?}");
    assert!(
        argvs[1].iter().any(|arg| arg.starts_with("--resume=")),
        "its Claude Code session resumes: {:?}",
        argvs[1]
    );
    // The lead isn't told that it stopped as Arko closed, and it goes on.
    let told = bodies.lock().unwrap().clone();
    assert!(
        told.iter()
            .all(|body| !body.contains("stopped before it finished")),
        "{told:#?}"
    );
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}

/// A chat in Claude Code becomes an agent's session working in a folder.
/// Its conversation goes on in the same Claude Code session, which resumes
/// in the folder it started in with the new one added, and Arko's tools work
/// in the new folder.
#[cfg(unix)]
#[tokio::test]
async fn a_claude_code_chat_moves_to_a_folder_as_it_becomes_an_agent() {
    let temp = tempfile::tempdir().unwrap();
    let fake = temp.path().join("fake");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&fake).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let script = serde_json::json!([
        [{"text": "Hello."}],
        [
            {"tool": "mcp__arko__shell", "input": {"command": "touch made-here.txt && pwd"}},
            {"text": "Made it."},
        ],
    ]);
    std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
    let (mut harness, mut inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let cc = ModelSettings {
        model: "cc:claude-opus-5-5".into(),
        effort: Effort::High,
        fast: false,
        cache_1h: false,
        handover_at: None,
    };
    let setup = fake_claude_code(&fake);
    // A new chat, in its session's folder, without tools or workers.
    harness.crew = None;
    harness.providers = setup.clone();
    harness.settings.mode = Mode::Chat;
    harness.settings.workspace = harness.session.dir.clone();
    harness.settings.max_workers = 0;
    harness.settings.text_replies = true;
    harness.settings.main = cc.clone();
    harness.settings.worker = cc.clone();
    let configs = |harness: &Harness| {
        harness
            .agent_configs(&harness.settings.clone(), &setup)
            .unwrap()
    };
    (harness.main_config, harness.worker_config) = configs(&harness);
    harness.open(false).unwrap();
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Hi.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Hello.");

    // To Agent, in the project, so the session opens again, equipped.
    harness
        .switch_mode(Mode::Agent, Some(project.clone()))
        .unwrap();
    assert_eq!(harness.settings.workspace, project);
    harness.reopen = false;
    harness.settings.max_workers = 0;
    let shell = Shell::detect(WindowsShell::Cmd);
    let managers = Managers::open(&harness.session, &shell).unwrap();
    harness.tools = managers.tools(&shell, harness.handover.runs());
    harness.background = managers.background.clone();
    harness.outside = Arc::new(outside::Outside::new(
        false,
        managers.list(),
        project.clone(),
    ));
    (harness.main_config, harness.worker_config) = configs(&harness);
    harness.open(true).unwrap();
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Make a file.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "Made it.");
    assert!(
        project.join("made-here.txt").is_file(),
        "Arko's shell works there"
    );

    // Claude Code resumed its session where it started, with the folder.
    let (log, _) = fake_log(&fake);
    let launches: Vec<(Vec<String>, String)> = log
        .iter()
        .filter(|entry| entry["event"] == "argv")
        .map(|entry| {
            (
                serde_json::from_value(entry["argv"].clone()).unwrap(),
                entry["cwd"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    assert_eq!(launches.len(), 2, "{launches:?}");
    let (argv, cwd) = &launches[1];
    let started = std::fs::canonicalize(&harness.session.dir).unwrap();
    assert_eq!(std::fs::canonicalize(cwd).unwrap(), started);
    assert!(
        argv.iter().any(|arg| arg.starts_with("--resume")),
        "{argv:?}"
    );
    let added = argv
        .iter()
        .position(|arg| arg == "--add-dir")
        .map(|at| argv[at + 1].clone())
        .or_else(|| {
            argv.iter()
                .find_map(|arg| arg.strip_prefix("--add-dir=").map(str::to_string))
        })
        .expect("--add-dir");
    assert_eq!(
        std::fs::canonicalize(added).unwrap(),
        std::fs::canonicalize(&project).unwrap()
    );
    managers.shutdown().await;
}

/// What the user sent worker r1 directly, as the feed has it, meaning its items
/// for r1 that are the user's.
fn to_r1(feed: &remote::Feed) -> Vec<(String, Option<remote::Source>)> {
    feed.subscribe()
        .0
        .items
        .into_iter()
        .filter(|item| item.agent == "r1" && item.kind == remote::Kind::User)
        .map(|item| (item.text, item.source))
        .collect()
}

/// `/message r1 …` typed at the line prompt while the main agent waits for
/// its worker. The running worker reads it at its next step, marked as from
/// the user, and the lead's wait returns a copy with the report. The feed
/// has it as the user's message to r1. The worker answers with
/// `message_user`, which the feed has as r1's message to the user, and the
/// page reads it as such. The line prompt, which has no worker's view,
/// prints the answer under r1's name, and the text beside its calls stays
/// in its own view.
#[tokio::test]
async fn a_message_to_a_running_worker_reaches_it_at_its_next_step() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(Notify::new());
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let hold = hold.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    if body.contains("call_w2") {
                        complete("w3", "Used tabs.")
                    } else if body.contains("call_w1") {
                        crate::mock_model::say_and_call(
                            "w2",
                            "Changing the indents.",
                            crate::message::MESSAGE_USER,
                            serde_json::json!({"message": "Tabs it is."}),
                        )
                    } else {
                        hold.notified().await;
                        tool_call("w1", SHELL_TOOL, serde_json::json!({"command": "echo hi"}))
                    }
                } else if body.contains("Used tabs.") {
                    complete("m3", "All done.")
                } else if body.contains("call_m1") {
                    let n = body.matches("call_m2").count();
                    tool_call(
                        &format!("m2_{n}"),
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 20}),
                    )
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "Indent it."}),
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let lines = recording(&mut harness, false);
    let feed = harness.feed.clone();
    let typing = tokio::spawn({
        let bodies = bodies.clone();
        async move {
            until(|| {
                bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains("You are agent run r1"))
            })
            .await;
            sender
                .send(Input::Line("/message r1 Use tabs.".into()))
                .unwrap();
            until(|| !to_r1(&feed).is_empty()).await;
            hold.notify_one();
            sender
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(40),
        harness.turn(Prompt::User("Indent the code.".into()), &mut inputs),
    )
    .await
    .unwrap();
    let _sender = typing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "All done.");
    let worker = body(&bodies, "call_w1", "");
    assert!(
        worker.contains("The user sent you a message directly. Answer them with `message_user`, or tell your lead if you don't have that tool. Never answer only in your thinking, which may never reach them:\\n  Use tabs."),
        "{worker}"
    );
    // The worker's `message_user` is for replying to the user and the
    // lead's shows a message, each as offered to its model.
    let lead_asks = body(&bodies, "", "You are agent run r1");
    let worker_asks = body(&bodies, "You are agent run r1", "");
    assert_eq!(
        description_of(&lead_asks, crate::message::MESSAGE_USER),
        "Shows the user a message now, without stopping your work."
    );
    let described = description_of(&worker_asks, crate::message::MESSAGE_USER);
    assert!(
        described.contains("who wrote to you directly"),
        "{described}"
    );
    assert!(described.contains("your lead never sees it"), "{described}");
    // Its answer went through.
    let answered = body(&bodies, "call_w2", "");
    assert!(
        answered.contains("The user has your message. Carry on with your work."),
        "{answered}"
    );
    let lead = body(&bodies, "Used tabs.", "You are agent run r1");
    assert!(
        lead.contains("The user sent r1 a message directly (a copy for you):"),
        "{lead}"
    );
    assert!(!lead.contains("Tabs it is."), "{lead}");
    assert_eq!(
        to_r1(&harness.feed),
        [("Use tabs.".to_string(), Some(remote::Source::Terminal))]
    );
    // The command itself isn't in the transcript.
    assert!(!says(&harness.feed, "user", "/message"));
    // The answer is r1's message to the user, as the page reads it too.
    let answers: Vec<remote::Item> = harness
        .feed
        .subscribe()
        .0
        .items
        .into_iter()
        .filter(|item| item.text == "Tabs it is.")
        .collect();
    assert_eq!(answers.len(), 1, "{answers:?}");
    let answer = &answers[0];
    assert_eq!(
        (answer.agent.as_str(), answer.kind, answer.from.as_deref()),
        ("r1", remote::Kind::Message, None)
    );
    assert!(answer.is_to_user());
    let read: crate::remote::protocol::ItemData =
        serde_json::from_value(serde_json::to_value(answer).unwrap()).unwrap();
    assert_eq!(
        (
            read.agent.as_str(),
            read.kind,
            read.from,
            read.text.as_str()
        ),
        ("r1", remote::Kind::Message, None, "Tabs it is.")
    );
    // The line prompt prints the answer under r1's name, and not the text.
    harness.flush_printer().await;
    assert_eq!(lines.count("✉ r1 to you"), 1);
    assert_eq!(lines.count("Tabs it is."), 1);
    assert_eq!(lines.count("Changing the indents."), 0);
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// `/message r1 …` from the web page while the main agent is idle and r1
/// finished. r1 continues with it and reports again. The lead hears of it
/// with its next news, once, before the new report. A worker that isn't
/// there, or no message, gets a warning that keeps the text.
#[tokio::test]
async fn a_message_to_a_finished_worker_continues_it_and_its_lead_hears_of_it() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    if body.contains("Also the docs.") {
                        complete("w2", "Docs done.")
                    } else {
                        complete("w1", "Code done.")
                    }
                } else if body.contains("Docs done.") {
                    complete("m3", "Noted.")
                } else if body.contains("call_m1") {
                    complete("m2", "Started r1.")
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "Write the code."}),
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Start a worker.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    let crew = harness.crew.clone().unwrap();
    let workflow = harness.workflow().clone();
    let report = |text: &str| {
        workflow
            .subagents()
            .first()
            .is_some_and(|run| run.report.as_deref() == Some(text))
    };
    until(|| report("Code done.")).await;
    harness.live_command("/message r9 Hello?", Source::Terminal);
    assert!(says(
        &harness.feed,
        "notice",
        "The message didn't reach r9 (there is no worker r9). It said “Hello?”."
    ));
    harness.live_command("/message r1", Source::Terminal);
    assert!(says(&harness.feed, "notice", "/message takes a worker"));
    harness.live_command("/message R1 Also the docs.", Source::Web);
    until(|| report("Docs done.")).await;
    assert_eq!(
        to_r1(&harness.feed),
        [("Also the docs.".to_string(), Some(remote::Source::Web))]
    );
    let news = tokio::time::timeout(Duration::from_secs(30), harness.deliver_news(&mut inputs))
        .await
        .unwrap();
    assert!(matches!(news, News::Done));
    assert_eq!(summary(&harness), "Noted.");
    let lead = body(&bodies, "Docs done.", "You are agent run r1");
    let copy = "The user sent r1 a message directly (a copy for you):";
    assert_eq!(lead.matches(copy).count(), 1, "{lead}");
    assert!(lead.find(copy) < lead.find("Docs done."), "{lead}");
    crew.shutdown().await;
}

/// The user's message to r1, while r1 and r2 both run, sent each way a
/// front end sends it, as the terminal's view of r1 does (a line), such as an
/// app does (a message) and as the web page does. Only r1's conversation
/// gets it, as the user's, and the feed has it as r1's item alone. r2 never
/// sees it. The lead gets a copy marked as one, with its next news.
#[tokio::test]
async fn the_users_message_to_a_worker_reaches_that_worker_only() {
    const SENT: [&str; 3] = [
        "Tabs, from the terminal.",
        "Tabs, from an app.",
        "Tabs, from the web page.",
    ];
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let (go, gone) = tokio::sync::watch::channel(false);
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let mut gone = gone.clone();
            Box::pin(async move {
                // Each worker waits for the messages, then takes a step,
                // then reports.
                for (run, step, report) in [("r1", "w", "Indented."), ("r2", "v", "Tested.")] {
                    if body.contains(&format!("You are agent run {run}")) {
                        if body.contains(&format!("call_{step}1")) {
                            return complete(&format!("{step}2"), report);
                        }
                        gone.wait_for(|go| *go).await.unwrap();
                        return tool_call(
                            &format!("{step}1"),
                            SHELL_TOOL,
                            serde_json::json!({"command": "echo hi"}),
                        );
                    }
                }
                if body.contains("Indented.") && body.contains("Tested.") {
                    complete("m9", "All done.")
                } else if body.contains("call_m2") {
                    let n = body.matches("call_m3").count();
                    tool_call(
                        &format!("m3_{n}"),
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 20}),
                    )
                } else if body.contains("call_m1") {
                    tool_call(
                        "m2",
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "Test it."}),
                    )
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "Indent it."}),
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let feed = harness.feed.clone();
    let actions = harness.remote_actions.clone();
    let typing = tokio::spawn({
        let bodies = bodies.clone();
        async move {
            let started = |run: &str| {
                let head = format!("You are agent run {run}");
                bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains(&head))
            };
            until(|| started("r1") && started("r2")).await;
            let line = |text: &str| format!("/message r1 {text}");
            sender.send(Input::Line(line(SENT[0]))).unwrap();
            sender
                .send(Input::Message(crate::ui::Message {
                    text: line(SENT[1]),
                    images: Vec::new(),
                    answers: Vec::new(),
                    continue_uncached: false,
                }))
                .unwrap();
            actions.send(Action::message(line(SENT[2]))).unwrap();
            until(|| to_r1(&feed).len() == SENT.len()).await;
            go.send(true).unwrap();
            sender
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(40),
        harness.turn(Prompt::User("Indent and test.".into()), &mut inputs),
    )
    .await
    .unwrap();
    let _sender = typing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "All done.");

    let bodies = bodies.lock().unwrap().clone();
    let of = |run: &str| -> Vec<&String> {
        let head = format!("You are agent run {run}");
        bodies.iter().filter(|body| body.contains(&head)).collect()
    };
    let r1 = of("r1");
    let read = r1.last().unwrap();
    for text in SENT {
        assert!(
            read.contains(&format!("{}\\n  {text}", crew::USER_MESSAGE_HEADING)),
            "{read}"
        );
    }
    for body in of("r2") {
        assert!(!body.contains("Tabs, from"), "{body}");
        assert!(!body.contains("The user sent"), "{body}");
    }
    // The main agent's conversation has each message once, in the copy of
    // it that its news brings.
    let lead = bodies
        .iter()
        .rfind(|body| !body.contains("You are agent run"))
        .unwrap();
    let copy = "The user sent r1 a message directly (a copy for you):";
    for text in SENT {
        assert_eq!(lead.matches(text).count(), 1, "{lead}");
        let at = lead.find(text).unwrap();
        let heading = lead[..at].rfind(copy).expect(lead);
        assert!(at - heading - copy.len() <= "\\n\\n".len(), "{lead}");
    }
    // The feed has them as r1's, and the user's (in the order the
    // session took them from its inputs), besides the mail the main agent's
    // wait got.
    let mut items: Vec<(String, remote::Kind, String)> = harness
        .feed
        .subscribe()
        .0
        .items
        .into_iter()
        .filter(|item| item.text.contains("Tabs, from") && item.kind != remote::Kind::Result)
        .map(|item| (item.agent, item.kind, item.text))
        .collect();
    items.sort_by(|a, b| a.2.cmp(&b.2));
    let mut expected = SENT.map(|text| ("r1".to_string(), remote::Kind::User, text.to_string()));
    expected.sort_by(|a, b| a.2.cmp(&b.2));
    assert_eq!(items, expected);
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// `/handover-at workers` reaches a worker that is already running. It
/// hands over at the new size from its next check, under its configured
/// one. `/handover-at main` leaves the workers' size alone, and in a
/// session without workers `/handover-at workers` says there are none.
#[cfg(unix)]
#[tokio::test]
async fn the_workers_size_reaches_a_running_worker() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(Notify::new());
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let hold = hold.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    let first = !body.contains("call_w1") && !body.contains("REPORT:");
                    if first {
                        hold.notified().await;
                    }
                    // A first request well under the size, then one over it.
                    let (id, input) = if first {
                        ("w1", 10_000)
                    } else {
                        ("w2", 150_000)
                    };
                    let before = crate::mock_model::with_input(
                        tool_call(id, SHELL_TOOL, serde_json::json!({"command": "echo hi"})),
                        input,
                    );
                    handing_over(&body, before, complete("w3", "Read it."))
                } else if body.contains("call_m1") {
                    complete("m2", "Started r1.")
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "Read it."}),
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    // The workers' own size, by default, which is 200k on luna by API key.
    let configured = harness
        .worker_config
        .handover
        .as_ref()
        .and_then(|handover| handover.at_input_tokens);
    assert_eq!(configured, Some(200_000));
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Start a worker.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    let output = |harness: &mut Harness, command: &str| {
        assert!(harness.live_command(command, Source::Terminal));
        texts(&harness.feed, "output").last().unwrap().clone()
    };
    assert_eq!(
        output(&mut harness, "/handover-at main 300k"),
        "The main agent now hands over at 300k tokens of input."
    );
    assert_eq!(harness.handover.workers_at(), None);
    assert!(
        output(&mut harness, "/handover-at workers").starts_with(
            "Workers hand over at 200k tokens of input, their model's default. /handover-at [main|workers|MODEL|WORKER] 200k sets another size"
        )
    );
    // While r1 waits for its first answer.
    until(|| !harness.crew.as_ref().unwrap().running().is_empty()).await;
    assert_eq!(
        output(&mut harness, "/handover-at workers 100k"),
        "Workers now hand over at 100k tokens of input, those running from their next step."
    );
    assert_eq!(harness.handover.at(), 300_000, "the main agent's stays");
    assert_eq!(
        harness.session.load_settings().unwrap().workers_handover_at,
        Some(100_000)
    );
    hold.notify_one();
    let workflow = harness.workflow().clone();
    until(|| {
        workflow
            .subagents()
            .first()
            .is_some_and(|run| run.report.as_deref() == Some("Read it."))
    })
    .await;
    let asked = body(&bodies, "Your conversation is getting long", "REPORT:");
    assert!(asked.contains("You are agent run r1"), "{asked}");
    harness.crew.as_ref().unwrap().shutdown().await;

    // A session without workers.
    let temp = tempfile::tempdir().unwrap();
    let (mut alone, _inputs, _sender) = super::harness(temp.path(), LLMClient::new(), true);
    alone.settings.max_workers = 0;
    alone.crew = None;
    assert!(alone.live_command("/handover-at workers 100k", Source::Terminal));
    assert!(says(&alone.feed, "output", "This session has no workers"));
    assert_eq!(
        output(&mut alone, "/handover-at 250k"),
        "The main agent now hands over at 250k tokens of input."
    );
    assert_eq!(alone.handover.workers_at(), None);
}

/// A response whose stream Claude Code abandons, then the same response
/// again without streaming, with its call. The feed keeps the replacement's
/// text beside the call.
#[cfg(unix)]
#[tokio::test]
async fn text_of_a_response_asked_again_without_streaming_stays_in_the_feed() {
    let temp = tempfile::tempdir().unwrap();
    let script = serde_json::json!([[
        {"stream_abandoned": "Let me che"},
        {"text": "Let me check the notes.", "unstreamed": true},
        {"tool": "mcp__arko__shell", "input": {"command": "echo hi"}, "continues": true, "unstreamed": true},
        {"text": "It printed hi.", "stream": true},
        {"tool": "mcp__arko__complete_task", "input": {"summary": "Done."}, "continues": true},
    ]]);
    let (mut harness, mut inputs, _sender, managers, _fake) = in_claude_code(temp.path(), script);
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Check the notes.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    harness.flush_printer().await;
    assert_eq!(
        texts(&harness.feed, "text"),
        ["Let me check the notes.", "It printed hi."]
    );
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}

/// The note kept in these tests.
const STAGING_SERVER: &str = "Tear the staging server down when the last build is done.";

/// A note the main agent keeps comes back, listed as current, in the fresh
/// conversation after a handover. The turns before don't carry it, and a
/// new conversation's first message starts with it.
#[cfg(unix)]
#[tokio::test]
async fn kept_notes_come_back_after_a_handover_and_start_a_new_conversation() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            Box::pin(async move {
                if !body.contains("Second.") {
                    if body.contains("call_k1") {
                        complete("a1", "First done.")
                    } else {
                        tool_call(
                            "k1",
                            kept_notes::KEEP_NOTE,
                            serde_json::json!({"text": STAGING_SERVER}),
                        )
                    }
                } else {
                    // The fresh conversation goes on until it has the notes.
                    let steps = body.matches("call_s").count();
                    let after = if body.contains("# Your kept notes") || steps > 100 {
                        complete("a2", "Second done.")
                    } else {
                        tool_call(
                            &format!("s{steps}"),
                            SHELL_TOOL,
                            serde_json::json!({"command": "echo hi"}),
                        )
                    };
                    handing_over(
                        &body,
                        tool_call("m1", SHELL_TOOL, serde_json::json!({"command": "echo hi"})),
                        after,
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let end = harness
        .turn(Prompt::User("First.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(harness.kept.list().unwrap()[0].text, STAGING_SERVER);
    harness.live_command("/handover", Source::Terminal);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Second.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(handovers(&harness), 1);
    let heading = "# Your kept notes";
    // Only the fresh conversation has them, not each turn before.
    for body in bodies.lock().unwrap().iter() {
        assert!(!body.contains(heading) || body.contains("REPORT:"));
    }
    assert!(body(&bodies, heading, "").contains(STAGING_SERVER));
    // A new conversation starts with them.
    harness.new_conversation();
    let (message, _) = harness.compose(Prompt::User("Third.".into()));
    assert!(message.starts_with(heading) && message.contains(STAGING_SERVER));
}

/// Claude Code's compaction leaves the main agent a summary, and its kept
/// notes come back right after it.
#[cfg(unix)]
#[tokio::test]
async fn kept_notes_come_back_after_claude_code_compacts_the_conversation() {
    let temp = tempfile::tempdir().unwrap();
    let script = serde_json::json!([
        [
            {"tool": "mcp__arko__keep_note", "input": {"text": STAGING_SERVER}, "input_tokens": 1000},
            {"tool": "mcp__arko__shell", "input": {"command": "echo two"}, "input_tokens": 642_000},
            {"text": "Not reached: the turn was interrupted."},
        ],
        {"compact": {"pre_tokens": 642_000, "post_tokens": 38_000}},
        [
            // (The note is posted as the event arrives, a moment after.)
            {"sleep": 0.5},
            {"tool": "mcp__arko__shell", "input": {"command": "echo two"}, "input_tokens": 40_000},
            {"tool": "mcp__arko__shell", "input": {"command": "echo three"}, "input_tokens": 40_000},
            {"tool": "mcp__arko__complete_task", "input": {"summary": "Done after the compaction."}},
        ],
    ]);
    let (mut harness, mut inputs, _sender, managers, fake) = in_claude_code(temp.path(), script);
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Work on it.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    // The note reaches the agent once after the compaction, in a message
    // Arko sends it or with a tool result, and not before.
    let (log, _) = fake_log(&fake);
    let compacted = log
        .iter()
        .position(|entry| entry["text"] == "/compact")
        .unwrap();
    let given = |entries: &[serde_json::Value]| -> Vec<String> {
        entries
            .iter()
            .flat_map(|entry| {
                [
                    entry["text"].as_str(),
                    entry["answer"]["hookSpecificOutput"]["additionalContext"].as_str(),
                ]
            })
            .flatten()
            .filter(|text| text.contains("# Your kept notes"))
            .map(str::to_string)
            .collect()
    };
    assert!(given(&log[..compacted]).is_empty());
    let after = given(&log[compacted..]);
    assert!(
        after.len() == 1 && after[0].contains(STAGING_SERVER),
        "{after:?}"
    );
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}

/// A worker gets the notes for it in its first message, and a note kept
/// while it runs in its next step, with its own heading. Another worker
/// doesn't get a note for the first.
#[cfg(unix)]
#[tokio::test]
async fn workers_get_the_kept_notes_for_them() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(Notify::new());
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let hold = hold.clone();
            Box::pin(async move {
                let keep = |id: &str, text: &str, audience: &str| {
                    tool_call(
                        id,
                        kept_notes::KEEP_NOTE,
                        serde_json::json!({"text": text, "audience": audience}),
                    )
                };
                let start = |id: &str, task: &str| {
                    tool_call(
                        id,
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": task}),
                    )
                };
                if body.contains("You are agent run r1") {
                    if body.contains("call_w1") {
                        complete("w2", "First done.")
                    } else {
                        hold.notified().await;
                        tool_call("w1", SHELL_TOOL, serde_json::json!({"command": "echo hi"}))
                    }
                } else if body.contains("You are agent run r2") {
                    complete("v1", "Second done.")
                } else if body.contains("First done.") && body.contains("Second done.") {
                    complete("m6", "All done.")
                } else if body.contains("call_m4") {
                    let n = body.matches("call_m5").count();
                    tool_call(
                        &format!("m5_{n}"),
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 20}),
                    )
                } else if body.contains("call_m3") {
                    start("m4", "Second worker.")
                } else if body.contains("call_m2") {
                    keep("m3", "Skip the slow tests.", "lead, r1")
                } else if body.contains("call_m1") {
                    start("m2", "First worker.")
                } else {
                    keep("m1", "Use tabs.", "workers")
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let typing = tokio::spawn({
        let bodies = bodies.clone();
        async move {
            until(|| {
                bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains("call_m3"))
            })
            .await;
            hold.notify_one();
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(40),
        harness.turn(Prompt::User("Start the workers.".into()), &mut inputs),
    )
    .await
    .unwrap();
    typing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "All done.");
    // The main agent has its own call and the result, and no copy of the
    // message to r1.
    for main in bodies
        .lock()
        .unwrap()
        .iter()
        .filter(|body| !body.contains("You are agent run"))
    {
        assert!(main.matches("Skip the slow tests.").count() <= 1);
    }
    assert!(body(&bodies, "call_m3", "You are agent run").contains("Kept note 2. r1 has it now."));
    let heading = "# Notes from the main agent";
    let first = body(&bodies, "You are agent run r1", "call_w1");
    assert!(first.contains(heading) && first.contains("Use tabs."));
    assert!(!first.contains("Skip the slow tests."));
    let later = body(&bodies, "call_w1", "");
    assert!(later.contains("The main agent's notes for you."));
    assert!(later.contains("Use tabs.") && later.contains("Skip the slow tests."));
    let second = body(&bodies, "You are agent run r2", "");
    assert!(second.contains(heading) && second.contains("Use tabs."));
    assert!(!second.contains("Skip the slow tests."));
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A note forgotten before a handover is replaced by a list that says none
/// are kept, since the restated first message still has it.
#[cfg(unix)]
#[tokio::test]
async fn a_forgotten_note_is_not_current_after_a_handover() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            Box::pin(async move {
                if !body.contains("Second.") {
                    complete("a1", "First done.")
                } else {
                    // The fresh conversation goes on until it has the list.
                    let steps = body.matches("call_s").count();
                    let after = if body.contains("No notes are kept now.") || steps > 100 {
                        complete("a2", "Second done.")
                    } else {
                        tool_call(
                            &format!("s{steps}"),
                            SHELL_TOOL,
                            serde_json::json!({"command": "echo hi"}),
                        )
                    };
                    handing_over(
                        &body,
                        tool_call("m1", SHELL_TOOL, serde_json::json!({"command": "echo hi"})),
                        after,
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    harness
        .kept
        .add(STAGING_SERVER, kept_notes::Audience::Lead)
        .unwrap();
    let end = harness
        .turn(Prompt::User("First.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    // The staging server is down, and the agent forgets the note.
    harness.live_command("/notes remove 1", Source::Terminal);
    harness.live_command("/handover", Source::Terminal);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Second.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(handovers(&harness), 1);
    // The restated first message has the note, and what follows replaces it.
    let fresh = body(&bodies, "No notes are kept now.", "");
    assert!(fresh.contains("REPORT:"));
    assert!(fresh.find(STAGING_SERVER).unwrap() < fresh.find("No notes are kept now.").unwrap());
}

/// A branch of a session has its kept notes, which its conversation holds
/// the calls for.
#[tokio::test]
async fn a_branch_has_the_kept_notes() {
    let temp = tempfile::tempdir().unwrap();
    let server =
        ModelServer::start(Arc::new(|_, _| Box::pin(async { complete("m1", "Hi.") }))).await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let end = harness
        .turn(Prompt::User("First.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    harness
        .kept
        .add(STAGING_SERVER, kept_notes::Audience::Lead)
        .unwrap();
    let branch = harness.branch(None).unwrap();
    let branch = Session::open(&harness.root, &branch).unwrap();
    let notes = kept_notes::KeptNotes::new(&branch.dir).list().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].text, STAGING_SERVER);
}

/// `/notes` lists the session's notes, removes one by its number, and says
/// what it can't do.
#[tokio::test]
async fn notes_lists_and_removes_the_kept_notes() {
    let temp = tempfile::tempdir().unwrap();
    let server =
        ModelServer::start(Arc::new(|_, _| Box::pin(async { complete("m1", "Hi.") }))).await;
    let (mut harness, _inputs, _sender) = harness(temp.path(), server.client(), true);
    assert!(harness.live_command("/notes", Source::Terminal));
    assert!(says(&harness.feed, "output", "No notes are kept."));
    harness
        .kept
        .add(STAGING_SERVER, kept_notes::Audience::Lead)
        .unwrap();
    harness
        .kept
        .add("Use tabs.", kept_notes::Audience::AllWorkers)
        .unwrap();
    harness.live_command("/notes", Source::Terminal);
    assert!(says(
        &harness.feed,
        "output",
        &format!("1  for the main agent\n   {STAGING_SERVER}\n2  for every worker\n   Use tabs.")
    ));
    harness.live_command("/notes remove 1", Source::Terminal);
    assert!(says(&harness.feed, "output", "Removed note 1."));
    assert_eq!(harness.kept.list().unwrap().len(), 1);
    harness.live_command("/notes remove 1", Source::Terminal);
    assert!(says(
        &harness.feed,
        "output",
        "There is no kept note 1. /notes lists them."
    ));
    harness.live_command("/notes remove soon", Source::Terminal);
    assert!(says(&harness.feed, "output", "/notes lists the kept notes"));
}

/// A worker that hands over gets its notes again in the fresh conversation,
/// including one kept after it started, which its restated first message
/// can't have.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_gets_its_kept_notes_again_after_its_own_handover() {
    a_worker_hands_over(false).await;
}

/// A note forgotten after the worker started is replaced by a list that says
/// none are kept, since the restated first message still has the note.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_is_told_a_forgotten_note_is_gone_after_its_own_handover() {
    a_worker_hands_over(true).await;
}

/// The worker r1 has a note for it, and hands over. With `forget` the note
/// is in its first message and is forgotten while it runs, else it is kept
/// while it runs.
#[cfg(unix)]
async fn a_worker_hands_over(forget: bool) {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(Notify::new());
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let hold = hold.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    let steps = body.matches("call_s").count();
                    let told = body.contains("The main agent's notes for you.");
                    let after = if (body.contains("REPORT:") && told) || steps > 100 {
                        complete("w9", "First done.")
                    } else {
                        tool_call(
                            &format!("s{steps}"),
                            SHELL_TOOL,
                            serde_json::json!({"command": "echo hi"}),
                        )
                    };
                    if !body.contains("call_w1") && !body.contains("REPORT:") {
                        hold.notified().await;
                    }
                    // A first request under the size, then one over it.
                    let (id, input) = if body.contains("call_w1") {
                        ("w2", 100_000)
                    } else {
                        ("w1", 10_000)
                    };
                    handing_over(
                        &body,
                        crate::mock_model::with_input(
                            tool_call(id, SHELL_TOOL, serde_json::json!({"command": "echo hi"})),
                            input,
                        ),
                        after,
                    )
                } else if body.contains("First done.") {
                    complete("m4", "All done.")
                } else if body.contains("call_m2") || (forget && body.contains("call_m1")) {
                    let n = body.matches("call_m3").count();
                    tool_call(
                        &format!("m3_{n}"),
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 20}),
                    )
                } else if body.contains("call_m1") {
                    tool_call(
                        "m2",
                        kept_notes::KEEP_NOTE,
                        serde_json::json!({"text": "Skip the slow tests.", "audience": "r1"}),
                    )
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "First worker."}),
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    harness.live_command("/handover-at workers 20k", Source::Terminal);
    let r1 = kept_notes::Audience::Workers(vec!["r1".into()]);
    if forget {
        harness.kept.add("Skip the slow tests.", r1).unwrap();
    }
    let typing = tokio::spawn({
        let (bodies, kept) = (bodies.clone(), harness.kept.clone());
        // Once r1 has started, and with it the note in its first message.
        let started = if forget { "call_m1" } else { "call_m2" };
        async move {
            until(|| {
                bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains(started))
            })
            .await;
            if forget {
                kept.remove(1).unwrap();
            }
            hold.notify_one();
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(40),
        harness.turn(Prompt::User("Start the worker.".into()), &mut inputs),
    )
    .await
    .unwrap();
    typing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "All done.");
    let fresh = |text: &str| {
        bodies
            .lock()
            .unwrap()
            .iter()
            .find(|body| body.contains("REPORT:") && body.contains(text))
            .cloned()
    };
    if forget {
        // The restated first message has the note, and the list after it
        // says none are kept.
        let body = fresh("No notes are kept now.").unwrap();
        assert!(
            body.find("Skip the slow tests.").unwrap()
                < body.find("No notes are kept now.").unwrap()
        );
    } else {
        // The note was kept after the worker started, so its restated first
        // message doesn't have it.
        let body = fresh("Skip the slow tests.").unwrap();
        assert!(body.contains("The main agent's notes for you."));
    }
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A note the user removes with `/notes remove` is announced to the main
/// agent in its next request, once, with the start of its first line.
#[tokio::test]
async fn a_removed_note_is_announced_to_the_main_agent_once() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            let mut bodies = bodies.lock().unwrap();
            bodies.push(body);
            let id = format!("m{}", bodies.len());
            Box::pin(async move { complete(&id, "Hi.") })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let note = "Tear the staging server down when the last build is done, and tell the user what it cost.\nThe server is named staging-1.";
    harness.kept.add(note, kept_notes::Audience::Lead).unwrap();
    for message in ["First.", "Second.", "Third."] {
        if message == "Second." {
            harness.live_command("/notes remove 1", Source::Terminal);
        }
        let end = harness
            .turn(Prompt::User(message.into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
    }
    // The request after the removal has the line, and the one after that
    // has the same single line in the conversation. (The bodies are JSON.)
    let line = r#"The user removed kept note 1 (\"Tear the staging server down when the last build is done, an…\")."#;
    let held: Vec<usize> = bodies
        .lock()
        .unwrap()
        .iter()
        .map(|body| body.matches(line).count())
        .collect();
    assert_eq!(held, [0, 1, 1]);
}

/// The user removes a note for the worker r1 while r1 and r2 work, and r1
/// hears of it under its notes heading. The worker r2 doesn't.
#[cfg(unix)]
#[tokio::test]
async fn a_removed_note_reaches_the_workers_that_had_it() {
    workers_hear_of_a_removed_note(false).await;
}

/// The main agent removes the note with `forget_note`. r1 hears of it as
/// the main agent's doing, and the main agent isn't told what it did.
#[cfg(unix)]
#[tokio::test]
async fn a_note_the_main_agent_forgets_reaches_the_workers_that_had_it() {
    workers_hear_of_a_removed_note(true).await;
}

/// The note for r1 is removed (by the main agent with `by_agent`, else by
/// the user) once r1 and r2 both wait for their first answer.
#[cfg(unix)]
async fn workers_hear_of_a_removed_note(by_agent: bool) {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    // Both workers have asked for their first answer.
    fn both_wait(bodies: &Bodies) -> bool {
        let bodies = bodies.lock().unwrap();
        ["You are agent run r1", "You are agent run r2"]
            .iter()
            .all(|worker| bodies.iter().any(|body| body.contains(worker)))
    }
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let (bodies, hold) = (bodies.clone(), hold.clone());
            Box::pin(async move {
                let start = |id: &str, task: &str| {
                    tool_call(
                        id,
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": task}),
                    )
                };
                let shell =
                    |id: &str| tool_call(id, SHELL_TOOL, serde_json::json!({"command": "echo hi"}));
                if body.contains("You are agent run r1") {
                    if body.contains("call_w1") {
                        complete("w2", "First done.")
                    } else {
                        hold.acquire().await.unwrap().forget();
                        shell("w1")
                    }
                } else if body.contains("You are agent run r2") {
                    if body.contains("call_v1") {
                        complete("v2", "Second done.")
                    } else {
                        hold.acquire().await.unwrap().forget();
                        shell("v1")
                    }
                } else if body.contains("First done.") && body.contains("Second done.") {
                    complete("m6", "All done.")
                } else if body.contains("call_m3") || (!by_agent && body.contains("call_m2")) {
                    let n = body.matches("call_m4").count();
                    tool_call(
                        &format!("m4_{n}"),
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 20}),
                    )
                } else if body.contains("call_m2") {
                    until(|| both_wait(&bodies)).await;
                    tool_call("m3", kept_notes::FORGET_NOTE, serde_json::json!({"id": 1}))
                } else if body.contains("call_m1") {
                    start("m2", "Second worker.")
                } else {
                    start("m1", "First worker.")
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let note = "Skip the slow tests.";
    harness
        .kept
        .add(note, kept_notes::Audience::Workers(vec!["r1".into()]))
        .unwrap();
    let typing = tokio::spawn({
        let (kept, workflow) = (harness.kept.clone(), harness.workflow().clone());
        let (bodies, hold) = (bodies.clone(), hold.clone());
        async move {
            if by_agent {
                // The main agent has the result of forgetting the note.
                until(|| {
                    bodies
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|body| body.contains("call_m3"))
                })
                .await;
            } else {
                until(|| both_wait(&bodies)).await;
                kept.remove_and_tell(1, Some(&workflow), true).unwrap();
            }
            hold.add_permits(2);
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(40),
        harness.turn(Prompt::User("Start the workers.".into()), &mut inputs),
    )
    .await
    .unwrap();
    typing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "All done.");
    let by = if by_agent {
        "The main agent"
    } else {
        "The user"
    };
    let line = format!(r#"{by} removed kept note 1 (\"Skip the slow tests.\")."#);
    let count = |bodies: &[String], line: &str| -> Vec<usize> {
        bodies
            .iter()
            .map(|body| body.matches(line).count())
            .collect()
    };
    let bodies = bodies.lock().unwrap().clone();
    let (workers, mains): (Vec<String>, Vec<String>) = bodies
        .into_iter()
        .partition(|body| body.contains("You are agent run"));
    let (r1, r2): (Vec<String>, Vec<String>) = workers
        .into_iter()
        .partition(|body| body.contains("You are agent run r1"));
    // r1 has the line once, under its notes heading, and r2 never does.
    assert_eq!(count(&r1, &line), [0, 1]);
    assert!(r1[1].contains("The main agent's notes for you."));
    assert!(!r1[1].contains("This list replaces any earlier one."));
    assert!(count(&r2, "removed kept note").iter().all(|n| *n == 0));
    // The main agent hears of the user's doing once, and not of its own.
    let mains = count(&mains, "removed kept note");
    assert!(mains.iter().all(|n| *n <= usize::from(!by_agent)));
    assert_eq!(mains.contains(&1), !by_agent);
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// `keep_note` with `replaces` updates note 1 in place while r1, which read
/// it, and r2 work. r1, which it was for, gets its list without it, and r2,
/// which it is for now, gets the new text. A new conversation starts with
/// the note as it is now.
#[cfg(unix)]
#[tokio::test]
async fn keep_note_replaces_a_note_for_the_workers_it_was_and_is_for() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    fn both_wait(bodies: &Bodies) -> bool {
        let bodies = bodies.lock().unwrap();
        ["You are agent run r1", "You are agent run r2"]
            .iter()
            .all(|worker| bodies.iter().any(|body| body.contains(worker)))
    }
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let (bodies, hold) = (bodies.clone(), hold.clone());
            Box::pin(async move {
                let start = |id: &str, task: &str| {
                    tool_call(
                        id,
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": task}),
                    )
                };
                let shell =
                    |id: &str| tool_call(id, SHELL_TOOL, serde_json::json!({"command": "echo hi"}));
                if body.contains("You are agent run r1") {
                    if body.contains("call_w1") {
                        complete("w2", "First done.")
                    } else {
                        hold.acquire().await.unwrap().forget();
                        shell("w1")
                    }
                } else if body.contains("You are agent run r2") {
                    if body.contains("call_v1") {
                        complete("v2", "Second done.")
                    } else {
                        hold.acquire().await.unwrap().forget();
                        shell("v1")
                    }
                } else if body.contains("First done.") && body.contains("Second done.") {
                    complete("m5", "All done.")
                } else if body.contains("call_m3") {
                    let n = body.matches("call_m4").count();
                    tool_call(
                        &format!("m4_{n}"),
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 20}),
                    )
                } else if body.contains("call_m2") {
                    until(|| both_wait(&bodies)).await;
                    tool_call(
                        "m3",
                        kept_notes::KEEP_NOTE,
                        serde_json::json!({"text": "Use spaces.", "replaces": 1, "audience": "r2"}),
                    )
                } else if body.contains("call_m1") {
                    start("m2", "Second worker.")
                } else {
                    start("m1", "First worker.")
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    harness
        .kept
        .add(
            "Use tabs.",
            kept_notes::Audience::Workers(vec!["r1".into()]),
        )
        .unwrap();
    let releasing = tokio::spawn({
        let bodies = bodies.clone();
        async move {
            // The main agent has the result of the replacement.
            until(|| {
                bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains("call_m3"))
            })
            .await;
            hold.add_permits(2);
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(40),
        harness.turn(Prompt::User("Start the workers.".into()), &mut inputs),
    )
    .await
    .unwrap();
    releasing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "All done.");
    assert!(
        body(&bodies, "call_m3", "You are agent run").contains("Replaced note 1. r2 has it now.")
    );
    // r1 read the note in its first message, and its next step has its list
    // without it.
    let first = body(&bodies, "You are agent run r1", "call_w1");
    assert!(first.contains("# Notes from the main agent") && first.contains("Use tabs."));
    let later = body(&bodies, "call_w1", "");
    assert!(later.contains("The main agent's notes for you. This list replaces any earlier one."));
    assert!(later.contains("No notes are kept now.") && !later.contains("Use spaces."));
    // r2 had no notes, and its next step has the new text.
    assert!(
        !body(&bodies, "You are agent run r2", "call_v1").contains("# Notes from the main agent")
    );
    let later = body(&bodies, "call_v1", "");
    assert!(later.contains("This list replaces any earlier one.") && later.contains("Use spaces."));
    assert!(!later.contains("Use tabs."));
    // The note keeps its number, and a new conversation (as after a resume)
    // starts with it as it is now.
    let kept = kept_notes::KeptNotes::new(&harness.session.dir)
        .list()
        .unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!((kept[0].id, kept[0].text.as_str()), (1, "Use spaces."));
    harness.new_conversation();
    let (message, _) = harness.compose(Prompt::User("Next.".into()));
    assert!(message.starts_with("# Your kept notes"), "{message}");
    assert!(message.contains("- Kept note 1, for r2,") && message.contains("Use spaces."));
    assert!(!message.contains("Use tabs."));
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A change to the notes reaches a worker after the change before it. The
/// user removes note 2 while the lists that replace note 1 are on their way
/// to r1, and r1 gets those lists first and the removal after them, so the
/// removal stands.
#[cfg(unix)]
#[tokio::test]
async fn changes_to_the_notes_reach_a_worker_in_the_order_they_were_made() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Bodies = Arc::default();
    let hold = Arc::new(Notify::new());
    let server = ModelServer::start(Arc::new({
        let (bodies, hold) = (bodies.clone(), hold.clone());
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            let hold = hold.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    if body.contains("call_w1") {
                        complete("w2", "First done.")
                    } else {
                        hold.notified().await;
                        tool_call("w1", SHELL_TOOL, serde_json::json!({"command": "echo hi"}))
                    }
                } else if body.contains("First done.") {
                    complete("m3", "All done.")
                } else if body.contains("call_m1") {
                    let n = body.matches("call_m2").count();
                    tool_call(
                        &format!("m2_{n}"),
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 20}),
                    )
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "First worker."}),
                    )
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let _managers = equip(&mut harness, false);
    let r1 = || kept_notes::Audience::Workers(vec!["r1".into()]);
    harness.kept.add("Use tabs.", r1()).unwrap();
    harness.kept.add("Skip the slow tests.", r1()).unwrap();
    let changing = tokio::spawn({
        let (kept, workflow) = (harness.kept.clone(), harness.workflow().clone());
        let bodies = bodies.clone();
        async move {
            until(|| {
                bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains("You are agent run r1"))
            })
            .await;
            // The removal starts between the replacement's list being read
            // and sent, on another thread, and the list goes once the removal
            // waits for it (or, were the changes not one step each, once the
            // removal is done).
            let removing = Arc::new(Mutex::new(None));
            *crate::lock(&kept.before_sending) = Some(Box::new({
                let (kept, workflow, removing) = (kept.clone(), workflow.clone(), removing.clone());
                let runtime = tokio::runtime::Handle::current();
                move || {
                    let removal = {
                        let kept = kept.clone();
                        std::thread::spawn(move || {
                            let _runtime = runtime.enter();
                            kept.remove_and_tell(2, Some(&workflow), true).unwrap();
                        })
                    };
                    let start = std::time::Instant::now();
                    while kept.waited.load(std::sync::atomic::Ordering::SeqCst) == 0
                        && !removal.is_finished()
                    {
                        assert!(start.elapsed() < Duration::from_secs(10), "no removal");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    *removing.lock().unwrap() = Some(removal);
                }
            }));
            kept.replace_and_tell(1, "Use tabs, 4 wide.", None, Some(&workflow))
                .unwrap();
            until(|| {
                removing
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(std::thread::JoinHandle::is_finished)
            })
            .await;
            hold.notify_one();
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(40),
        harness.turn(Prompt::User("Start the worker.".into()), &mut inputs),
    )
    .await
    .unwrap();
    changing.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    assert_eq!(summary(&harness), "All done.");
    let later = body(&bodies, "call_w1", "");
    let list = later.find("Use tabs, 4 wide.").expect("the new list");
    let removed = later
        .find("The user removed kept note 2")
        .expect("the removal");
    assert!(list < removed, "{later}");
    assert_eq!(
        harness
            .kept
            .list()
            .unwrap()
            .iter()
            .map(|note| note.id)
            .collect::<Vec<_>>(),
        [1]
    );
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A list of kept notes longer than one of Claude Code's hooks holds comes
/// back after a compaction as one note, which the framework gives over as
/// many hooks as it takes, every hook within the limit past which Claude
/// Code cuts it. Posted again while a terminal update waits, it comes after
/// the update, and every note arrives whole in both lists.
#[cfg(unix)]
#[tokio::test]
async fn a_long_list_of_kept_notes_comes_back_whole_after_a_compaction() {
    let temp = tempfile::tempdir().unwrap();
    let shell = |command: &str, tokens: u64| serde_json::json!({"tool": "mcp__arko__shell", "input": {"command": command}, "input_tokens": tokens});
    // A job whose update, about 4,000 characters with its output's quotes
    // escaped, comes while the call after it sleeps.
    let job = "sleep 1; python3 -c 'print(chr(34) * 1800)'";
    let script = serde_json::json!([
        [
            shell("echo one", 1000),
            shell("echo two", 642_000),
            {"text": "Not reached: the turn was interrupted."},
        ],
        {"compact": {"pre_tokens": 642_000, "post_tokens": 38_000}},
        [
            // (The notes are posted as the event arrives, a moment after.)
            {"sleep": 0.5},
            {"tool": "mcp__arko__terminal_start", "input": {"command": job, "terminal": false}, "input_tokens": 40_000},
            shell("sleep 3", 40_000),
            shell("echo four", 40_000),
            shell("echo five", 40_000),
            shell("echo six", 40_000),
            shell("echo seven", 40_000),
            shell("echo eight", 40_000),
            {"tool": "mcp__arko__complete_task", "input": {"summary": "Done after the compaction."}},
        ],
    ]);
    let (mut harness, mut inputs, _sender, managers, fake) = in_claude_code(temp.path(), script);
    // Each note nearly fills a part.
    let texts: Vec<String> = (1..=4)
        .map(|n| {
            format!("Note {n}: {}", "keep this whole ".repeat(218))
                .trim()
                .to_string()
        })
        .collect();
    for text in &texts {
        harness.kept.add(text, kept_notes::Audience::Lead).unwrap();
    }
    // Once the call that sleeps has started after the compaction, the list
    // goes again. It waits with the job's update for the call's end.
    let posting = tokio::spawn({
        let (kept, workflow, fake) = (
            harness.kept.clone(),
            harness.workflow().clone(),
            fake.clone(),
        );
        async move {
            let sleeping = || {
                let log = std::fs::read_to_string(fake.join("log.jsonl")).unwrap_or_default();
                let entries: Vec<serde_json::Value> = log
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect();
                entries
                    .iter()
                    .skip_while(|entry| entry["text"] != "/compact")
                    .any(|entry| entry["event"] == "pre" && entry["tool"] == "mcp__arko__shell")
            };
            until(sleeping).await;
            kept.tell_lead(&workflow);
        }
    });
    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Work on it.".into()), &mut inputs),
    )
    .await
    .unwrap();
    posting.await.unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    let (log, _) = fake_log(&fake);
    let compacted = log
        .iter()
        .position(|entry| entry["text"] == "/compact")
        .unwrap();
    let hooks: Vec<&str> = log[compacted..]
        .iter()
        .filter_map(|entry| entry["answer"]["hookSpecificOutput"]["additionalContext"].as_str())
        .collect();
    // Claude Code cuts a hook's context past 10,000 characters.
    for hook in &hooks {
        assert!(hook.len() <= 9_500, "{}", hook.len());
    }
    assert!(
        hooks
            .iter()
            .any(|hook| hook.ends_with("(This update goes on in the next one.)")),
        "the list went in parts"
    );
    // The hooks' parts joined again, after the inputs sent.
    let joined = hooks
        .iter()
        .map(|hook| {
            hook.strip_prefix("# Workflow context update\n\n")
                .unwrap_or(hook)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
        .replace(
            "\n(This update goes on in the next one.)\n\n(Continued from the previous update.)\n",
            "",
        );
    let hooked = [joined];
    let given: Vec<String> = log[compacted..]
        .iter()
        .filter_map(|entry| entry["text"].as_str())
        .map(str::to_string)
        .chain(hooked.iter().cloned())
        .collect();
    let given = given.join("\n");
    // Both lists arrive whole.
    let about = "You kept these with keep_note, and forget_note removes one. This list replaces any earlier one.";
    assert_eq!(given.matches(about).count(), 2);
    for text in &texts {
        assert_eq!(given.matches(text.as_str()).count(), 2, "{}", &text[..8]);
    }
    // The list posted again comes after the terminal update.
    let hooked = hooked.join("\n");
    let update = hooked
        .find("Terminal update:")
        .expect("the terminal update");
    assert!(
        hooked[update..].contains(about),
        "the list after the update"
    );
    harness.crew.as_ref().unwrap().shutdown().await;
    managers.shutdown().await;
}
