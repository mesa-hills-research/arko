#![cfg(all(unix, feature = "tui"))]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::process::Command;

const ARKO: &str = env!("CARGO_BIN_EXE_arko");

async fn run(command: &mut Command) -> Output {
    tokio::time::timeout(Duration::from_secs(45), command.kill_on_drop(true).output())
        .await
        .expect("Arko exited")
        .unwrap()
}

#[tokio::test]
async fn antigravity_reads_through_arko_in_a_saved_session() {
    let temp = tempfile::tempdir().unwrap();
    let temp_path = temp.path().canonicalize().unwrap();
    let home = temp_path.join("home");
    let bin = temp_path.join("bin");
    let data = temp_path.join("arko");
    let work = temp_path.join("proj");
    for dir in [&home, &work, &bin] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(work.join("note.txt"), "The relay read this line.\n").unwrap();
    let agy = bin.join("agy");
    let python = std::env::var("ARKO_TEST_PYTHON").unwrap_or_else(|_| "python3".to_string());
    std::fs::write(
        &agy,
        "#!/bin/sh\nexec \"$TEST_PYTHON\" \"$TEST_FIXTURE\" \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let log = temp_path.join("fake.jsonl");
    let script = temp_path.join("turns.json");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_agy_agent.py");
    std::fs::write(
        &script,
        json!({
            "models": [
                {"value": "gemini-4-neon", "name": "Gemini 4 Neon", "levels": ["low", "high"]},
                {"value": "gemini-3.8-flash", "name": "Gemini 3.8 Flash", "levels": ["low", "medium"]}
            ],
            "turns": [
                {"match": "Read the note.", "steps": [
                    {"tool": "read_file", "input": {"path": "note.txt"}},
                    {"tool": "start_agent", "input": {"agent": "worker", "task": "Check the note as well."}},
                    {"tool": "complete_task", "input": {"summary": "I read the note."}}
                ]},
                {"match": "Check the note as well.", "steps": [
                    {"tool": "read_file", "input": {"path": "note.txt"}},
                    {"tool": "complete_task", "input": {"summary": "The worker read the note."}}
                ]},
                {"match": "The worker read the note.", "steps": [
                    {"tool": "complete_task", "input": {"summary": "I read the note."}}
                ]},
                {"match": "Carry on.", "steps": [
                    {"tool": "complete_task", "input": {"summary": "I can still read the note."}}
                ]}
            ]
        }).to_string(),
    ).unwrap();
    let command = || {
        let mut command = Command::new(ARKO);
        command
            .env_clear()
            .env("HOME", &home)
            .env("ARKO_HOME", &data)
            .env(
                "PATH",
                std::env::join_paths([&bin, Path::new("/usr/bin"), Path::new("/bin")]).unwrap(),
            )
            .env("TEST_PYTHON", &python)
            .env("TEST_FIXTURE", &fixture)
            .env("FAKE_AGY_SCRIPT", &script)
            .env("FAKE_AGY_LOG", &log)
            .current_dir(&work);
        command
    };
    let first = run(command().args([
        "--tools",
        "classic",
        "-m",
        "AGY:Neon",
        "--worker-model",
        "agy:flash",
        "--worker-billing",
        "plans",
        "-p",
        "Read the note.",
    ]))
    .await;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(String::from_utf8_lossy(&first.stdout).contains("I read the note."));

    let events: Vec<Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let event = |name: &'static str| events.iter().filter(move |event| event["event"] == name);
    let profile = event("profile")
        .find(|entry| entry["agent"] == "arko")
        .unwrap();
    assert_eq!(profile["default_agent"], false);
    assert_eq!(profile["problems"], json!([]));
    assert!(
        profile["system_prompt"]
            .as_str()
            .unwrap()
            .contains("You are Arko")
    );
    let pid = &profile["pid"];
    let launch = event("argv").find(|entry| &entry["pid"] == pid).unwrap();
    assert_eq!(launch["env"]["AGY_CLI_DISABLE_AUTO_UPDATE"], "true");
    let args = launch["argv"].as_array().unwrap();
    let at = args.iter().position(|arg| arg == "--gemini-dir").unwrap();
    let directory = Path::new(args[at + 1].as_str().unwrap());
    assert!(directory.starts_with(data.join("sessions")));
    let level = event("config")
        .find(|entry| &entry["pid"] == pid && entry["params"]["configId"] == "thought_level")
        .unwrap();
    assert_eq!(level["params"]["value"], "high");
    let relay = event("mcp_started")
        .find(|entry| &entry["pid"] == pid)
        .unwrap();
    assert_eq!(relay["command"][1], "agy-helper");
    assert_eq!(relay["command"][2], "relay");
    let worker = event("config")
        .find(|entry| {
            &entry["pid"] != pid
                && entry["params"]["value"] == "gemini-3.8-flash"
                && event("profile")
                    .any(|profile| profile["pid"] == entry["pid"] && profile["agent"] == "arko")
        })
        .expect("worker ran Flash in a private profile");
    let worker_pid = &worker["pid"];
    let worker_launch = event("argv")
        .find(|entry| &entry["pid"] == worker_pid)
        .unwrap();
    let worker_args = worker_launch["argv"].as_array().unwrap();
    let at = worker_args
        .iter()
        .position(|arg| arg == "--gemini-dir")
        .unwrap();
    let worker_directory = Path::new(worker_args[at + 1].as_str().unwrap());
    assert!(worker_directory.starts_with(data.join("sessions")));
    assert_ne!(directory, worker_directory);
    for pid in [pid, worker_pid] {
        let read = event("tool_result")
            .find(|entry| &entry["pid"] == pid && entry["tool"] == "read_file")
            .unwrap();
        assert_eq!(read["isError"], false);
        assert!(
            read["text"]
                .as_str()
                .unwrap()
                .contains("The relay read this line.")
        );
    }
    for launch in event("argv")
        .chain(event("version"))
        .chain(event("usage_command"))
    {
        assert_eq!(launch["env"]["AGY_CLI_DISABLE_AUTO_UPDATE"], "true");
    }
    assert!(event("permission").all(|entry| entry["allowed"] == true));
    assert_eq!(
        event("version").count(),
        1,
        "the main and worker share the sign-in check"
    );

    let second = if cfg!(feature = "code-mode") {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let mut child = command()
            .args(["-c", "--repl"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        tokio::time::timeout(Duration::from_secs(45), async move {
            let mut transcript = Vec::new();
            for (line, expected) in [
                ("/tools code\n", "Tools are set to code. This conversation keeps classic. Use /new to take the session's tools."),
                ("/tools\n", "Session tools are code. This conversation uses classic. Use /new to take the session's tools."),
                ("Carry on.\n", "I can still read the note."),
            ] {
                stdin.write_all(line.as_bytes()).await.unwrap();
                loop {
                    let heard = stdout.next_line().await.unwrap().unwrap_or_else(|| panic!("Missing {expected:?} in {transcript:?}"));
                    let found = heard.contains(expected);
                    transcript.push(heard);
                    if found {
                        break;
                    }
                }
            }
            drop(stdin);
            let mut output = child.wait_with_output().await.unwrap();
            output.stdout = transcript.join("\n").into_bytes();
            output
        }).await.expect("Arko exited")
    } else {
        run(command().args(["-c", "-p", "Carry on."])).await
    };
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(String::from_utf8_lossy(&second.stdout).contains("I can still read the note."));
    let after: Vec<Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .skip(events.len())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let resume = after
        .iter()
        .find(|entry| entry["event"] == "session_resume")
        .expect("Arko resumed the saved conversation after a process restart");
    let session_id = &resume["params"]["sessionId"];
    let original = event("prompt").find(|entry| &entry["pid"] == pid).unwrap();
    assert_eq!(session_id, &original["sessionId"]);
    let launch = after
        .iter()
        .find(|entry| entry["pid"] == resume["pid"] && entry["event"] == "argv")
        .unwrap();
    let args = launch["argv"].as_array().unwrap();
    let at = args.iter().position(|arg| arg == "--gemini-dir").unwrap();
    assert_eq!(args[at + 1], directory.to_str().unwrap());
    let served = after
        .iter()
        .find(|entry| entry["pid"] == resume["pid"] && entry["event"] == "tools")
        .unwrap();
    let has_tool = |name: &str| {
        served["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == name)
    };
    assert!(has_tool("read_file") && !has_tool("run_code"), "{served}");
    let prompt = after
        .iter()
        .find(|entry| entry["pid"] == resume["pid"] && entry["event"] == "prompt")
        .unwrap();
    assert_eq!(&prompt["sessionId"], session_id);
    let blocks = prompt["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "text");
    let text = blocks[0]["text"].as_str().unwrap();
    assert!(
        text == "Carry on."
            || (text.starts_with("# Session capabilities\n")
                && text.ends_with("# My message\n\nCarry on.")),
        "{text}"
    );

    let outdated = run(command().env("FAKE_AGY_VERSION", "1.5.13").args([
        "-m",
        "agy:neon",
        "-p",
        "Read the note.",
    ]))
    .await;
    assert!(!outdated.status.success());
    assert!(String::from_utf8_lossy(&outdated.stderr).contains("Antigravity CLI 1.5.13 is too old for Arko, which needs 1.5.14. Update it with `agy update`."));
    std::fs::write(&script, json!({"signed_out": true}).to_string()).unwrap();
    let signed_out = run(command().args(["-m", "agy:neon", "-p", "Read the note."])).await;
    assert!(!signed_out.status.success());
    assert!(String::from_utf8_lossy(&signed_out.stderr).contains("Run `agy` to sign in."));
}

#[tokio::test]
async fn a_reconfigured_antigravity_session_gets_a_shortened_record() {
    use arko_agents::{AgentConfig, AgentLLMConfig, AgentToolConfig, AntigravitySettings};
    use arko_ai::{LLMClient, Model, antigravity::HelperCommand};
    use arko_workflows::prelude::{ContinueOptions, Workflow};
    use std::sync::Arc;

    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("proj");
    std::fs::create_dir(&work).unwrap();
    let file = format!(
        "{}\nThe middle marker.\n{}\n",
        "a short line\n".repeat(150),
        "another line\n".repeat(150)
    );
    std::fs::write(work.join("note.txt"), &file).unwrap();
    let log = temp.path().join("fake.jsonl");
    let script = temp.path().join("turns.json");
    std::fs::write(
        &script,
        json!({"turns": [
            {"match": "Read the note.", "steps": [
                {"tool": "read_file", "input": {"path": "note.txt"}},
                {"tool": "complete_task", "input": {"summary": "Read it."}}
            ]},
            {"match": "Continue the task.", "steps": [
                {"tool": "complete_task", "input": {"summary": "Carried on."}}
            ]}
        ]})
        .to_string(),
    )
    .unwrap();
    let config = AgentConfig::builder(
        "main".into(),
        "Example".into(),
        AgentLLMConfig {
            model: Model::antigravity(Model::google_gemini_4_neon()),
            generation_config: Default::default(),
        },
    )
    .role_description("Read the example project.".into())
    .instructions("Read files directly.".into())
    .tool_config(AgentToolConfig {
        available_tool_names: vec!["read_file".into()],
        default_auto_approve_tool_use: true,
        ..Default::default()
    })
    .antigravity(AntigravitySettings {
        cli_path: Some(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_agy_agent.py"),
        ),
        profile_root: Some(temp.path().join("profiles")),
        helper_command: Some(HelperCommand {
            program: ARKO.into(),
            args: vec!["agy-helper".into()],
        }),
        env: [
            ("FAKE_AGY_SCRIPT".into(), script.display().to_string()),
            ("FAKE_AGY_LOG".into(), log.display().to_string()),
        ]
        .into(),
        ..Default::default()
    })
    .build()
    .unwrap();
    let workflow = Workflow::builder()
        .name("Example workflow")
        .workspace(&work)
        .llm_client(Arc::new(LLMClient::new()))
        .agent("main", config.clone())
        .build()
        .unwrap();
    let first = workflow.run_agent("main", "Read the note.").await.unwrap();
    let mut next = config;
    next.instructions = "Read files from code.".into();
    next.tool_config.available_tool_names.clear();
    let rest = workflow
        .continue_agent_with(
            &first,
            "Continue the task.",
            ContinueOptions::new().reconfigure(next),
        )
        .await
        .unwrap();
    assert_eq!(first.agent_run_id, rest.agent_run_id);
    let entries: Vec<Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let read = entries
        .iter()
        .find(|entry| entry["event"] == "tool_result" && entry["tool"] == "read_file")
        .unwrap();
    assert!(
        read["text"]
            .as_str()
            .unwrap()
            .contains("The middle marker.")
    );
    let prompts: Vec<_> = entries
        .iter()
        .filter(|entry| entry["event"] == "prompt")
        .collect();
    assert_eq!(prompts.len(), 2);
    assert_ne!(prompts[0]["sessionId"], prompts[1]["sessionId"]);
    let record = prompts[1]["text"].as_str().unwrap();
    assert!(
        record.contains("Called `read_file`") && record.contains("characters left out"),
        "{record}"
    );
    assert!(!record.contains("The middle marker."), "{record}");
    assert!(record.ends_with("Continue the task."), "{record}");
}

/// agy's message for a reached plan quota.
const QUOTA: &str =
    "Individual quota reached. Please upgrade your subscription to increase your limits.";

/// Arko on agy:neon in a folder of its own, against the fake agy playing
/// `turns`.
struct QuotaSession {
    _temp: tempfile::TempDir,
    root: std::path::PathBuf,
}

impl QuotaSession {
    fn new(turns: Value) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for dir in ["home", "bin", "proj"] {
            std::fs::create_dir(root.join(dir)).unwrap();
        }
        let agy = root.join("bin/agy");
        std::fs::write(
            &agy,
            "#!/bin/sh\nexec \"$TEST_PYTHON\" \"$TEST_FIXTURE\" \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            root.join("turns.json"),
            json!({ "turns": turns }).to_string(),
        )
        .unwrap();
        Self { _temp: temp, root }
    }

    /// Runs Arko with `args`, and returns its output and how long it took.
    async fn run(&self, args: &[&str]) -> (Output, Duration) {
        let started = std::time::Instant::now();
        let output = run(Command::new(ARKO)
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("ARKO_HOME", self.root.join("arko"))
            .env(
                "PATH",
                std::env::join_paths([
                    &self.root.join("bin"),
                    Path::new("/usr/bin"),
                    Path::new("/bin"),
                ])
                .unwrap(),
            )
            .env(
                "TEST_PYTHON",
                std::env::var("ARKO_TEST_PYTHON").unwrap_or_else(|_| "python3".to_string()),
            )
            .env(
                "TEST_FIXTURE",
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_agy_agent.py"),
            )
            .env("FAKE_AGY_SCRIPT", self.root.join("turns.json"))
            .env("FAKE_AGY_LOG", self.root.join("fake.jsonl"))
            .current_dir(self.root.join("proj"))
            .args(["--tools", "classic", "-m", "agy:neon"])
            .args(args))
        .await;
        (output, started.elapsed())
    }

    /// The text of each prompt agy got.
    fn prompts(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("fake.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["event"] == "prompt")
            .map(|entry| entry["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }
}

/// At a reached quota the turn waits for the reset agy gives, without a
/// new session or a retry before it, and then goes on.
#[tokio::test]
async fn antigravity_waits_for_a_reached_quota_to_reset() {
    let session = QuotaSession::new(json!([
        [{"fail": format!("{QUOTA} Resets in 1s.")}],
        [{"tool": "complete_task", "input": {"summary": "Done after the reset."}}]
    ]));
    let (output, took) = session.run(&["-p", "Do it."]).await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Done after the reset."));
    assert_eq!(session.prompts().len(), 2, "{stderr}");
    // The reset, and the margin a workflow waits past it.
    assert!(took >= Duration::from_secs(6), "{took:?}");
    assert!(stderr.contains("Resets in 1s."), "{stderr}");
    assert!(!stderr.contains("new session"), "{stderr}");
}

/// When neither agy nor the plan's usage says when the quota resets, the
/// turn stops at the error rather than sending the request again. The next
/// message goes on in the same conversation.
#[tokio::test]
async fn antigravity_stops_at_a_quota_with_no_reset_and_the_next_message_goes_on() {
    let session = QuotaSession::new(json!([
        {"match": "Remember the word marble.", "steps": [{"fail": QUOTA}]},
        {"match": "What was the word?", "steps": [
            {"tool": "complete_task", "input": {"summary": "The word was marble."}}
        ]}
    ]));
    let (output, _) = session.run(&["-p", "Remember the word marble."]).await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains(QUOTA), "{stderr}");
    assert!(!stderr.contains("starts it over"), "{stderr}");
    assert_eq!(session.prompts().len(), 1, "{stderr}");

    let (output, _) = session.run(&["-c", "-p", "What was the word?"]).await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("The word was marble."));
    let prompts = session.prompts();
    assert_eq!(prompts.len(), 2, "{stderr}");
    assert!(
        prompts[1].contains("Remember the word marble.")
            && prompts[1].contains("What was the word?"),
        "{}",
        prompts[1]
    );
}

#[tokio::test]
async fn antigravity_helper_is_not_in_public_help() {
    let help = run(Command::new(ARKO).arg("--help")).await;
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("agy:neon"));
    assert!(!help.contains("agy-helper"));
}
