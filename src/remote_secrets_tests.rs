// The web page's link codes and cookies reach nothing an agent can read: no
// file in Arko's folder (the session's transcripts, its events, its jobs'
// output, its history) or the workspace, and not the agents' environment.

use crate::mock_model::{ModelServer, complete, tool_call};

/// Every file under `dir`, with its bytes.
fn files_in(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() => {
                    if let Ok(bytes) = std::fs::read(&path) {
                        files.push((path, bytes));
                    }
                }
                _ => {}
            }
        }
    }
    files
}

/// A session whose page is served and shown at the line prompt and in the
/// full-screen view, with a browser let in, runs a turn whose agent saves its
/// environment, in a command and in a background job. Then no file under the
/// session's folders, and nothing in the agent's environment, holds a code the
/// links had, a link, or the browser's cookie.
#[cfg(unix)]
#[tokio::test]
async fn the_pages_codes_and_cookies_reach_nothing_an_agent_reads() {
    let temp = tempfile::tempdir().unwrap();
    let server = ModelServer::start(Arc::new(|_, body: String| {
        Box::pin(async move {
            match body.matches("\"function_call_output\"").count() {
                0 => tool_call(
                    "x0",
                    crate::shell::SHELL_TOOL_NAME,
                    serde_json::json!({"command": "env > env.txt && echo saved"}),
                ),
                1 => tool_call(
                    "x1",
                    "terminal_start",
                    serde_json::json!({"command": "env > job-env.txt; env", "terminal": false}),
                ),
                2 => tool_call(
                    "x2",
                    crate::shell::SHELL_TOOL_NAME,
                    serde_json::json!({"command": "sleep 1"}),
                ),
                _ => complete("x3", "Done."),
            }
        })
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    let shell = Shell::detect(WindowsShell::Cmd);
    let managers = Managers::open(&harness.session, &shell).unwrap();
    harness.tools = managers.tools(&shell, harness.handover.runs());
    harness.open(false).unwrap();
    harness.start_new_workers();

    harness
        .start_remote(remote::Bind {
            ip: std::net::Ipv4Addr::LOCALHOST.into(),
            port: Some(0),
        })
        .await;
    let pairing = harness.gauges.pairing.clone();
    let mut secrets = vec![pairing.code()];
    // The links shown at the line prompt, then in the full-screen view.
    harness.remote_command("/remote").await;
    secrets.push(pairing.code());
    harness.remote_command("/remote qr").await;
    harness.output.to_feed(harness.feed.clone());
    harness.remote_command("/remote").await;
    secrets.push(pairing.code());
    // A browser trades the code, and the user lets it in.
    let addr = harness.remote.as_ref().unwrap().addr();
    let response = arko_ai::http_client()
        .post(format!("http://{addr}/api/session"))
        .body(serde_json::json!({ "key": pairing.code() }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().split_once('=').unwrap().1;
    secrets.push(cookie.to_string());
    harness.answer_device("allow");
    secrets.push(pairing.code());

    let end = tokio::time::timeout(
        Duration::from_secs(60),
        harness.turn(Prompt::User("Look around.".into()), &mut inputs),
    )
    .await
    .expect("the turn ends in time");
    assert!(matches!(end, TurnEnd::Answered));
    secrets.push(pairing.code());
    let workspace = harness.settings.workspace.clone();
    let job_env = workspace.join("job-env.txt");
    tokio::time::timeout(Duration::from_secs(20), async {
        while !std::fs::read_to_string(&job_env).is_ok_and(|text| text.contains("PATH=")) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the job saves its environment");

    // The agent's environment, as its command and its job saw it.
    for saved in ["env.txt", "job-env.txt"] {
        let env = std::fs::read_to_string(workspace.join(saved)).unwrap();
        assert!(env.contains("PATH="), "{saved}: {env}");
        for secret in &secrets {
            assert!(!env.contains(secret.as_str()), "{saved} holds a secret");
        }
        assert!(!env.contains("#key="), "{saved}");
    }
    // Every file in Arko's folder and the workspace.
    let files = files_in(temp.path());
    assert!(
        files
            .iter()
            .any(|(path, _)| path.ends_with("output.log")),
        "the job's output is among them"
    );
    for (path, bytes) in &files {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("#key="), "{} holds a link", path.display());
        for secret in &secrets {
            assert!(
                !text.contains(secret.as_str()),
                "{} holds a code or a cookie",
                path.display()
            );
        }
    }
    harness.stop_remote().await;
    managers.shutdown().await;
    harness.crew.as_ref().unwrap().shutdown().await;
}
