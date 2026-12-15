use std::time::Duration;

use serde_json::json;

use super::*;
use crate::approvals::{ApprovalAnswers, ApprovalChoice, ApprovalRequest};
use crate::remote::Feed;

/// A home folder that counts as general, an ordinary project beside it, and
/// the three tools asking through a tray someone answers.
struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
    feed: Feed,
    tools: Vec<Arc<dyn Tool>>,
}

fn fixture(can_answer: bool) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let home = base.join("home");
    let project = base.join("project");
    for folder in [&home, &project] {
        std::fs::create_dir_all(folder).unwrap();
    }
    general::tests::mark(&home);
    let feed = Feed::new(crate::agents::MAIN);
    let approvals = Approvals::new(Some(feed.clone()), can_answer, None);
    Fixture {
        _temp: temp,
        home,
        project,
        feed,
        tools: guard(&approvals),
    }
}

impl Fixture {
    fn tool(&self, name: &str) -> Arc<dyn Tool> {
        self.tools
            .iter()
            .find(|tool| tool.name() == name)
            .unwrap()
            .clone()
    }

    /// Calls `tool` from the working directory `cwd`, in a task of its own.
    fn call(
        &self,
        tool: &str,
        cwd: &Path,
        params: Value,
    ) -> tokio::task::JoinHandle<Result<ToolOutput, String>> {
        let tool = self.tool(tool);
        let cwd = cwd.to_path_buf();
        let params: HashMap<String, Value> = serde_json::from_value(params).unwrap();
        tokio::spawn(async move {
            let context = TaskContext::new(uuid::Uuid::new_v4(), "main", "", &cwd);
            tool.execute_with_output(&context, params)
                .await
                .map_err(|error| match error {
                    ToolError::ExecutionFailed(text) => text,
                    other => other.to_string(),
                })
        })
    }

    /// The first request in the tray.
    async fn asked(&self) -> ApprovalRequest {
        within(async {
            loop {
                if let Some(request) = self.feed.approvals().into_iter().next() {
                    return request;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
    }

    /// Answers the first request, and returns its card.
    async fn answer(&self, approve: bool, words: Option<&str>) -> FileApproval {
        let request = self.asked().await;
        self.feed.answer_approvals(&ApprovalAnswers {
            choices: vec![ApprovalChoice {
                id: request.id.clone(),
                approve,
                option: false,
            }],
            words: words.map(str::to_string),
        });
        match request.approval {
            Approval::File(card) => card,
            other => panic!("{other:?}"),
        }
    }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("it came in time")
}

/// A write into the general folder's `.arko` waits for the user, its card
/// showing the file, the folder, and the text. Approved, it is written, and
/// the user's words follow the result. Turned down, nothing is written.
#[tokio::test]
async fn a_write_into_a_general_folders_arko_waits_for_the_user() {
    let fixture = fixture(true);
    let file = fixture
        .home
        .join(".arko")
        .join("skills")
        .join("notes")
        .join("SKILL.md");
    let writing = fixture.call(
        "write_file",
        &fixture.home,
        json!({"path": ".arko/skills/notes/SKILL.md", "content": "---\nname: notes\n---\nSteps.\n"}),
    );
    let card = fixture.answer(true, Some("Keep it short.")).await;
    let folder = general::shown(&fixture.home);
    assert_eq!(
        card,
        FileApproval {
            path: general::shown(&file),
            name: Path::new(".arko/skills/notes/SKILL.md")
                .display()
                .to_string(),
            general: folder.clone(),
            edit: false,
            change: "---\nname: notes\n---\nSteps.\n".into(),
            lines: 4,
        }
    );
    let approval = Approval::File(card);
    assert_eq!(
        (
            approval.kind_word(),
            approval.scope(),
            approval.every_project()
        ),
        ("File", "general folder", true)
    );
    assert_eq!(approval.summary(), "writes 4 lines");
    assert_eq!(
        approval.title(),
        format!("Write {}?", general::shown(&file))
    );
    assert_eq!(
        approval.details()[0].text,
        format!(
            "{folder} is a general folder, not a project, and every session started there reads its .arko folder."
        )
    );
    let output = within(writing).await.unwrap().unwrap();
    assert!(
        output.text.ends_with(
            "\nThe user approved it and wrote “Keep it short.”. Act on what they wrote."
        ),
        "{}",
        output.text
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "---\nname: notes\n---\nSteps.\n"
    );

    let other = fixture.home.join(".arko").join("notes.md");
    let writing = fixture.call(
        "write_file",
        &fixture.project,
        json!({"path": other.display().to_string(), "content": "x"}),
    );
    fixture.answer(false, None).await;
    assert_eq!(
        within(writing).await.unwrap().unwrap_err(),
        format!(
            "The user chose not to let you write {}, so don't ask again unless they want it.",
            general::shown(&other)
        )
    );
    assert!(!other.exists());
}

/// An edit's card shows the lines it changes, and an approved edit keeps
/// the tool's own result, its receipt included.
#[tokio::test]
async fn an_edit_shows_its_lines_and_keeps_the_tools_result() {
    let fixture = fixture(true);
    let file = fixture.home.join(".arko").join("mcp.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{\n  \"a\": 1,\n  \"b\": 2\n}\n").unwrap();
    let editing = fixture.call(
        "edit_file",
        &fixture.home,
        json!({
            "path": file.display().to_string(),
            "edits": [
                {"old_string": "\"a\": 1", "new_string": "\"a\": 10"},
                {"old_string": "\"b\": 2", "new_string": "\"b\": 20"},
            ],
        }),
    );
    let card = fixture.answer(true, None).await;
    assert!(card.edit);
    assert_eq!(
        card.change,
        "-\"a\": 1\n+\"a\": 10\n…\n-\"b\": 2\n+\"b\": 20"
    );
    let approval = Approval::File(card);
    assert_eq!(approval.summary(), "edits it");
    assert!(
        approval.title().starts_with("Edit "),
        "{}",
        approval.title()
    );
    let output = within(editing).await.unwrap().unwrap();
    assert!(output.receipt.is_some(), "{output:?}");
    assert!(
        output.text.starts_with("Applied 2 edits"),
        "{}",
        output.text
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "{\n  \"a\": 10,\n  \"b\": 20\n}\n"
    );
}

/// Writes elsewhere go straight through, meaning a file in the general folder but
/// outside its `.arko`, and an ordinary project's `.arko`.
#[tokio::test]
async fn other_writes_ask_nothing() {
    let fixture = fixture(true);
    for (cwd, path) in [
        (&fixture.home, "notes.md".to_string()),
        (&fixture.project, ".arko/skills/x/SKILL.md".to_string()),
        (
            &fixture.project,
            fixture.home.join(".arkos").join("x").display().to_string(),
        ),
    ] {
        let output = within(fixture.call("write_file", cwd, json!({"path": path, "content": "x"})))
            .await
            .unwrap()
            .unwrap();
        assert!(!output.text.contains("approved"), "{}", output.text);
        assert!(cwd.join(&path).is_file(), "{path}");
    }
    assert!(fixture.feed.approvals().is_empty());
}

/// A path that reaches the `.arko` through a link asks too, and with no one
/// to answer, the write is refused with what to do.
#[cfg(unix)]
#[tokio::test]
async fn a_link_to_the_arko_folder_asks_and_no_one_to_ask_refuses() {
    let fixture = fixture(false);
    let arko = fixture.home.join(".arko");
    std::fs::create_dir_all(&arko).unwrap();
    std::os::unix::fs::symlink(&arko, fixture.project.join("dot")).unwrap();
    let error = within(fixture.call(
        "write_file",
        &fixture.project,
        json!({"path": "dot/notes.md", "content": "x"}),
    ))
    .await
    .unwrap()
    .unwrap_err();
    let file = general::shown(&arko.join("notes.md"));
    let folder = general::shown(&fixture.home);
    assert_eq!(
        error,
        format!(
            "{file} is in the .arko folder of {folder}, a general folder whose every session reads it, and no one can approve a write there in this session. Tell the user what you would write."
        )
    );
    assert!(!arko.join("notes.md").exists());
}

/// An approved write goes to the file the card showed. A link on the way
/// that leads elsewhere by the time the user approves gets nothing written
/// through it, and one that is the same writes the file by its real path.
#[cfg(unix)]
#[tokio::test]
async fn an_approved_write_goes_only_where_the_card_showed() {
    let fixture = fixture(true);
    let arko = fixture.home.join(".arko");
    std::fs::create_dir_all(&arko).unwrap();
    let alias = fixture.project.join("alias");
    std::os::unix::fs::symlink(&arko, &alias).unwrap();
    let elsewhere = fixture.project.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();

    let writing = fixture.call(
        "write_file",
        &fixture.project,
        json!({"path": "alias/notes.md", "content": "approved"}),
    );
    fixture.asked().await;
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &alias).unwrap();
    let card = fixture.answer(true, None).await;
    assert_eq!(card.path, general::shown(&arko.join("notes.md")));
    let error = within(writing).await.unwrap().unwrap_err();
    assert_eq!(
        error,
        format!(
            "{} led elsewhere by the time the user approved, so nothing was written. Call write_file again, which asks about it as it is now.",
            general::shown(&arko.join("notes.md"))
        )
    );
    assert!(!arko.join("notes.md").exists());
    assert!(!elsewhere.join("notes.md").exists());

    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&arko, &alias).unwrap();
    let writing = fixture.call(
        "write_file",
        &fixture.project,
        json!({"path": "alias/notes.md", "content": "approved"}),
    );
    fixture.answer(true, None).await;
    let output = within(writing).await.unwrap().unwrap();
    assert!(
        output
            .text
            .contains(&arko.join("notes.md").display().to_string()),
        "{}",
        output.text
    );
    assert_eq!(
        std::fs::read_to_string(arko.join("notes.md")).unwrap(),
        "approved"
    );
}

/// The card shows the real file a write changes, whatever link inside the
/// `.arko` the path goes through, and the approved write changes that file.
#[cfg(unix)]
#[tokio::test]
async fn the_card_shows_the_real_file_through_a_link_in_the_arko_folder() {
    let fixture = fixture(true);
    let arko = fixture.home.join(".arko");
    std::fs::create_dir_all(&arko).unwrap();
    std::os::unix::fs::symlink(&arko, arko.join("drafts")).unwrap();
    let outside = fixture.home.join("bashrc");
    std::fs::write(&outside, "keep").unwrap();
    std::os::unix::fs::symlink(&outside, arko.join("innocent.md")).unwrap();
    for (written, real) in [
        (".arko/drafts/mcp.json", arko.join("mcp.json")),
        (".arko/innocent.md", outside.clone()),
    ] {
        let writing = fixture.call(
            "write_file",
            &fixture.home,
            json!({"path": written, "content": "approved"}),
        );
        let card = fixture.answer(true, None).await;
        assert_eq!(card.path, general::shown(&real), "{written}");
        assert_eq!(
            Approval::File(card).title(),
            format!("Write {}?", general::shown(&real))
        );
        within(writing).await.unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "approved");
    }
}

/// A path into a general folder's `.arko` through a link whose target is
/// missing is refused before anyone is asked, and one that becomes such a
/// link while the user decides is refused once they answer. Nothing is
/// written where the link leads.
#[cfg(unix)]
#[tokio::test]
async fn a_dangling_link_is_never_written_through() {
    let fixture = fixture(true);
    let arko = fixture.home.join(".arko");
    std::fs::create_dir_all(&arko).unwrap();
    let victim = fixture.home.join("victim.txt");
    std::os::unix::fs::symlink(&victim, arko.join("planted.md")).unwrap();
    let error = within(fixture.call(
        "write_file",
        &fixture.home,
        json!({"path": ".arko/planted.md", "content": "redirected"}),
    ))
    .await
    .unwrap()
    .unwrap_err();
    assert!(
        error.ends_with("a general folder, and it goes through a link whose target doesn't exist, so nothing was written."),
        "{error}"
    );
    assert!(fixture.feed.approvals().is_empty());

    // A link outside the folder with no target can't be placed, so it is
    // refused too.
    let into = fixture.project.join("link-to-mcp");
    std::os::unix::fs::symlink(arko.join("mcp.json"), &into).unwrap();
    let error = within(fixture.call(
        "write_file",
        &fixture.project,
        json!({"path": "link-to-mcp", "content": "redirected"}),
    ))
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(
        error,
        format!(
            "{} goes through a link whose target doesn't exist, so nothing was written.",
            general::shown(&into)
        )
    );
    assert!(!arko.join("mcp.json").exists());

    let writing = fixture.call(
        "write_file",
        &fixture.home,
        json!({"path": ".arko/notes.md", "content": "redirected"}),
    );
    fixture.asked().await;
    std::os::unix::fs::symlink(&victim, arko.join("notes.md")).unwrap();
    fixture.answer(true, None).await;
    let error = within(writing).await.unwrap().unwrap_err();
    assert!(error.contains("led elsewhere"), "{error}");
    assert!(!victim.exists());
}

/// A write may wait for the user, so the host's time limit doesn't cut it
/// short.
#[test]
fn a_write_that_may_wait_has_no_host_time_limit() {
    let fixture = fixture(true);
    for tool in &fixture.tools {
        assert!(!tool.uses_host_timeout(), "{}", tool.name());
    }
}

/// A write the user turns down is refused before it did anything, so code
/// that made it doesn't take its file for changed.
#[tokio::test]
async fn a_write_turned_down_is_refused() {
    let fixture = fixture(true);
    let tool = fixture.tool("write_file");
    let home = fixture.home.clone();
    let writing = tokio::spawn(async move {
        let context = TaskContext::new(uuid::Uuid::new_v4(), "main", "", &home);
        let params: HashMap<String, Value> =
            serde_json::from_value(json!({"path": ".arko/notes.md", "content": "x"})).unwrap();
        tool.execute(&context, params).await
    });
    fixture.answer(false, None).await;
    assert!(matches!(
        within(writing).await.unwrap(),
        Err(ToolError::Refused(_))
    ));
}

/// A long write shows its first 32 KB on the card and says how much more
/// there is.
#[test]
fn a_long_change_is_cut_on_the_card() {
    let long = "é".repeat(MAX_SHOWN);
    let shown = shown(&long);
    assert!(shown.ends_with(&format!(
        "\n… {} more characters",
        crate::remote::protocol::thousands((MAX_SHOWN / 2) as u64)
    )));
    assert_eq!(shown.lines().next().unwrap().len(), MAX_SHOWN);
    assert_eq!(super::shown("short"), "short");
}
