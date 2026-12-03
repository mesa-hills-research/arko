//! The file tools' writes into a general folder's `.arko` folder wait for
//! the user's approval. A general folder, such as the home folder, isn't a
//! project ([`arko_dir::general`](crate::arko_dir::general)), and what its
//! `.arko` holds (skills, worker profiles, MCP servers) reaches every
//! session started there, so an agent's `write_file`, `edit_file` or
//! `apply_diff` there asks first, as Arko's own saves there do.
//!
//! [`guard`] wraps each of the three tools in a [`Guarded`] tool of the same
//! name and definition, which the session registers over the built-in one
//! for the main agent and the workers. A call reached from `run_code` goes
//! through the same tool. A call whose path, as written or by its real
//! path, is in such a folder's `.arko` puts a card in the approval tray and
//! waits. An approved call writes the file the card showed, by its real
//! path, and one whose path leads elsewhere by then is refused. Every other
//! call goes straight to the tool. Commands the shell runs aren't covered.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arko_agents::ToolOutput;
use arko_agents::builtins::{
    APPLY_DIFF_TOOL_NAME, ApplyDiffTool, EDIT_FILE_TOOL_NAME, EditFileTool, WriteFileTool,
};
use arko_agents::{TaskContext, Tool, ToolDefinition, ToolError};
use async_trait::async_trait;
use serde_json::Value;

use crate::approvals::{Answer, Approval, Approvals, FileApproval};
use crate::arko_dir::general;

/// The most of a write's text or an edit's lines a card shows, in bytes.
const MAX_SHOWN: usize = 32 * 1024;

/// `write_file`, `edit_file` and `apply_diff`, each asking `approvals`
/// before it writes into a general folder's `.arko`.
pub(crate) fn guard(approvals: &Approvals) -> Vec<Arc<dyn Tool>> {
    let tools: [Arc<dyn Tool>; 3] = [
        Arc::new(WriteFileTool),
        Arc::new(EditFileTool::new()),
        Arc::new(ApplyDiffTool::new()),
    ];
    tools
        .into_iter()
        .map(|inner| {
            Arc::new(Guarded {
                inner,
                approvals: approvals.clone(),
            }) as Arc<dyn Tool>
        })
        .collect()
}

/// A file tool that asks before it writes into a general folder's `.arko`.
/// Everything else is the tool's own.
pub(crate) struct Guarded {
    inner: Arc<dyn Tool>,
    approvals: Approvals,
}

impl std::fmt::Debug for Guarded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guarded")
            .field("tool", &self.inner.name())
            .finish_non_exhaustive()
    }
}

/// The general folder whose `.arko` holds `path`, if one does.
fn general_arko(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .filter(|dir| dir.file_name().is_some_and(is_arko))
        .filter_map(Path::parent)
        .find(|parent| general::is_general(parent))
        .map(Path::to_path_buf)
}

/// `path` as the file system resolves it, every link followed. For a path
/// that doesn't exist yet, its deepest existing folder is resolved and the
/// missing names are added. A missing name that exists only as a link, whose
/// target is missing, is refused, since a write would create its target.
fn real_file(path: &Path) -> std::io::Result<PathBuf> {
    use std::io::ErrorKind;
    let mut prefix = path;
    let mut missing = Vec::new();
    loop {
        match std::fs::canonicalize(prefix) {
            Ok(mut real) => {
                real.extend(missing.into_iter().rev());
                return Ok(real);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if std::fs::symlink_metadata(prefix).is_ok() {
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidInput,
                        "it goes through a link whose target doesn't exist",
                    ));
                }
                missing.push(prefix.file_name().ok_or(error)?.to_os_string());
                prefix = prefix
                    .parent()
                    .ok_or_else(|| std::io::Error::from(ErrorKind::NotFound))?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Whether `name` is `.arko`, in any case where the system ignores case.
fn is_arko(name: &std::ffi::OsStr) -> bool {
    match general::Style::NATIVE {
        general::Style::Unix => name == crate::arko_dir::DIR,
        _ => name.eq_ignore_ascii_case(crate::arko_dir::DIR),
    }
}

/// Where a call writes in a general folder's `.arko`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    /// The parameter that names the file.
    parameter: String,
    /// The general folder.
    folder: PathBuf,
    /// The file's real path, which the card shows and an approved call
    /// writes.
    real: PathBuf,
}

impl Guarded {
    /// Where the call writes, when it writes into a general folder's `.arko`,
    /// by the path as written or by the real file it leads to. A path into
    /// one that leads through a link whose target is missing is refused.
    fn target(
        &self,
        context: &TaskContext<'_>,
        params: &HashMap<String, Value>,
    ) -> Result<Option<Target>, ToolError> {
        for parameter in self
            .inner
            .definition()
            .parameters
            .iter()
            .filter(|p| p.is_path)
        {
            let Some(written) = params.get(&parameter.name).and_then(Value::as_str) else {
                continue;
            };
            let Ok(path) =
                arko_agents::utils::resolve_path(written, context.current_working_directory)
            else {
                continue;
            };
            let real = real_file(&path);
            let Some(folder) = real
                .as_deref()
                .ok()
                .and_then(general_arko)
                .or_else(|| general_arko(&path))
            else {
                // (Where a link with no target leads can't be told, and a
                // write would make its target, so it is refused anywhere.)
                if real
                    .as_ref()
                    .is_err_and(|why| why.kind() == std::io::ErrorKind::InvalidInput)
                {
                    return Err(ToolError::Refused(format!(
                        "{} goes through a link whose target doesn't exist, so nothing was written.",
                        general::shown(&path)
                    )));
                }
                continue;
            };
            let real = real.map_err(|why| {
                ToolError::Refused(format!(
                    "{} is in the .arko folder of {}, a general folder, and {why}, so nothing was written.",
                    general::shown(&path),
                    general::shown(&folder)
                ))
            })?;
            return Ok(Some(Target {
                parameter: parameter.name.clone(),
                folder,
                real,
            }));
        }
        Ok(None)
    }

    /// The card for the call that writes `file` in the general folder `folder`.
    fn card(&self, params: &HashMap<String, Value>, file: &Path, folder: &Path) -> FileApproval {
        let name = file
            .strip_prefix(folder)
            .map(|rest| rest.display().to_string())
            .unwrap_or_else(|_| general::shown(file));
        let edit = self.inner.name() != arko_agents::builtins::WRITE_FILE_TOOL_NAME;
        let change = if edit {
            changed_lines(&self.inner.name(), params)
        } else {
            text_of(params, "content").to_string()
        };
        FileApproval {
            path: general::shown(file),
            name,
            general: general::shown(folder),
            edit,
            lines: if edit {
                0
            } else {
                change.lines().count() as u64
            },
            change: shown(&change),
        }
    }

    /// Asks the user about the call when it writes into a general folder's
    /// `.arko`. `Ok` holds what the user wrote with their approval, and `Err`
    /// why nothing is written. The card shows the real file the call writes,
    /// and an approved call names it by that path, so it writes that file or
    /// nothing. One whose path leads elsewhere by the time the user answers,
    /// or whose file has become a link, is refused.
    async fn ask(
        &self,
        context: &TaskContext<'_>,
        params: &mut HashMap<String, Value>,
    ) -> Result<Option<String>, ToolError> {
        let Some(target) = self.target(context, params)? else {
            return Ok(None);
        };
        let words = self.answer(context, params, &target).await?;
        let same = self.target(context, params).ok().flatten().as_ref() == Some(&target)
            && real_file(&target.real).ok().as_ref() == Some(&target.real);
        if !same {
            return Err(ToolError::Refused(format!(
                "{} led elsewhere by the time the user approved, so nothing was written. Call {} again, which asks about it as it is now.",
                general::shown(&target.real),
                self.inner.name()
            )));
        }
        if let Some(real) = target.real.to_str() {
            params.insert(target.parameter, Value::String(real.to_string()));
        }
        Ok(words)
    }

    /// Puts the card for the call that writes `target` in the tray, and waits
    /// for the user's answer.
    async fn answer(
        &self,
        context: &TaskContext<'_>,
        params: &HashMap<String, Value>,
        target: &Target,
    ) -> Result<Option<String>, ToolError> {
        let card = self.card(params, &target.real, &target.folder);
        let (path, general) = (card.path.clone(), card.general.clone());
        let failed = |text: String| Err(ToolError::Refused(text));
        if !self.approvals.can_answer() {
            return failed(format!(
                "{path} is in the .arko folder of {general}, a general folder whose every session reads it, and no one can approve a write there in this session. Tell the user what you would write."
            ));
        }
        match self.approvals.request(context, Approval::File(card)).await {
            Answer::Approved { words, .. } => Ok(words),
            Answer::Rejected { words: None } => failed(format!(
                "The user chose not to let you write {path}, so don't ask again unless they want it."
            )),
            Answer::Rejected { words: Some(said) } => failed(format!(
                "The user didn't let you write {path} and wrote “{}”. If those words ask for changes, make them and call {} again. If they don't, they are a message to you. Respond to it.",
                said.trim(),
                self.inner.name()
            )),
            Answer::Woken { note } => failed(Answer::woken_message(
                note,
                &format!("write {path}"),
                "it wasn't written",
                &format!("call {} again", self.inner.name()),
            )),
            Answer::Unanswered => {
                failed(format!("The user didn't answer, so {path} wasn't written."))
            }
        }
    }
}

/// What the user wrote with their approval, for the agent, after a call's
/// result.
fn approved_with(words: Option<String>) -> String {
    match words {
        Some(words) => format!(
            "\nThe user approved it and wrote “{}”. Act on what they wrote.",
            words.trim()
        ),
        None => String::new(),
    }
}

/// The text parameter `name`, or nothing.
fn text_of<'a>(params: &'a HashMap<String, Value>, name: &str) -> &'a str {
    params.get(name).and_then(Value::as_str).unwrap_or_default()
}

/// The lines an edit changes, `old_string`'s marked `-` and `new_string`'s
/// `+`, each edit apart from the next by a line `…`. An `apply_diff` call's
/// diff is shown as written.
fn changed_lines(tool: &str, params: &HashMap<String, Value>) -> String {
    if tool == APPLY_DIFF_TOOL_NAME {
        return text_of(params, "diff").to_string();
    }
    debug_assert_eq!(tool, EDIT_FILE_TOOL_NAME);
    let mut edits: Vec<(String, String)> = Vec::new();
    let listed = match params.get("edits") {
        Some(Value::Array(list)) => list.clone(),
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or_default(),
        _ => Vec::new(),
    };
    for edit in &listed {
        let field = |name: &str| edit.get(name).and_then(Value::as_str).unwrap_or_default();
        edits.push((field("old_string").into(), field("new_string").into()));
    }
    if edits.is_empty() {
        edits.push((
            text_of(params, "old_string").into(),
            text_of(params, "new_string").into(),
        ));
    }
    edits
        .iter()
        .map(|(old, new)| {
            old.lines()
                .map(|line| format!("-{line}"))
                .chain(new.lines().map(|line| format!("+{line}")))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n…\n")
}

/// `text`, cut to [`MAX_SHOWN`] at a character's boundary with a line that
/// says how much more there is.
fn shown(text: &str) -> String {
    if text.len() <= MAX_SHOWN {
        return text.to_string();
    }
    let mut end = MAX_SHOWN;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let more = text[end..].chars().count() as u64;
    format!(
        "{}\n… {} more {}",
        &text[..end],
        crate::remote::protocol::thousands(more),
        crate::remote::noun(more, "character", "characters")
    )
}

#[async_trait]
impl Tool for Guarded {
    fn definition(&self) -> ToolDefinition {
        self.inner.definition()
    }

    fn offered_definition(
        &self,
        tool_config: &arko_agents::agent_config::AgentToolConfig,
    ) -> ToolDefinition {
        self.inner.offered_definition(tool_config)
    }

    fn allow_result_interception(&self) -> bool {
        self.inner.allow_result_interception()
    }

    /// A call may wait for the user's answer, which no time limit cuts
    /// short.
    fn uses_host_timeout(&self) -> bool {
        false
    }

    fn interruptible(&self) -> bool {
        self.inner.interruptible()
    }

    fn recovery_mode(&self) -> arko_agents::ToolRecovery {
        self.inner.recovery_mode()
    }

    fn recovery_mode_for(&self, params: &HashMap<String, Value>) -> arko_agents::ToolRecovery {
        self.inner.recovery_mode_for(params)
    }

    fn parallel_safe_for(&self, params: &HashMap<String, Value>) -> Option<bool> {
        self.inner.parallel_safe_for(params)
    }

    fn background_mode(&self) -> arko_agents::ToolBackground {
        self.inner.background_mode()
    }

    fn reset_context(&self, task_id: uuid::Uuid) {
        self.inner.reset_context(task_id);
    }

    fn observe_context(&self, task_id: uuid::Uuid, message: &arko_ai::Message) {
        self.inner.observe_context(task_id, message);
    }

    fn bind_runtime(
        &self,
        task_id: uuid::Uuid,
        sender: tokio::sync::mpsc::WeakSender<arko_agents::runtime::command::UserCommand>,
    ) {
        self.inner.bind_runtime(task_id, sender);
    }

    async fn execute(
        &self,
        context: &TaskContext<'_>,
        mut params: HashMap<String, Value>,
    ) -> Result<String, ToolError> {
        let words = self.ask(context, &mut params).await?;
        let result = self.inner.execute(context, params).await?;
        Ok(result + &approved_with(words))
    }

    async fn execute_with_output(
        &self,
        context: &TaskContext<'_>,
        mut params: HashMap<String, Value>,
    ) -> Result<ToolOutput, ToolError> {
        let words = self.ask(context, &mut params).await?;
        let mut output = self.inner.execute_with_output(context, params).await?;
        output.text.push_str(&approved_with(words));
        Ok(output)
    }

    fn name(&self) -> String {
        self.inner.name()
    }
}

#[cfg(test)]
mod tests;
