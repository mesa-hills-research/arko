//! Code mode. The agent writes a short JavaScript program that calls its
//! tools (`run_code`), so loops, filtering and chaining happen in the
//! program and only its result goes back to the model.
//!
//! The program runs in a child process of its own, the code runner (this
//! same program, started with [`RUNNER_ARGUMENT`]), which holds no key or
//! tool. Its calls come to Arko as messages ([`protocol`]), and Arko runs
//! each through the gate that judges a call of the model's
//! ([`arko_agents::NestedCalls`]). The runner sets its limits with the
//! operating system before any code runs ([`os_limits`]), so a runaway or
//! crashing program, or a fault in the engine, ends the child and never
//! Arko.

#[cfg(feature = "code-mode")]
mod child;
#[cfg(feature = "code-mode")]
mod engine;
#[cfg(feature = "code-mode")]
mod host;
#[cfg(feature = "code-mode")]
mod os_limits;
#[cfg(feature = "code-mode")]
mod protocol;
#[cfg(feature = "code-mode")]
mod runner;
#[cfg(feature = "code-mode")]
mod sandbolt;
mod tool;

#[cfg(all(test, feature = "code-mode"))]
mod engine_tests;

use std::borrow::Cow;
use std::ops::Range;

use serde::{Deserialize, Serialize};

#[cfg(feature = "code-mode")]
pub use runner::run_if_asked;
pub use tool::RunCodeTool;

/// The tool's name.
pub const RUN_CODE: &str = "run_code";

/// The argument that starts this program as the code runner.
pub const RUNNER_ARGUMENT: &str = "code-runner";

/// The tools an agent under [`Tools::Code`] reaches only from code, those
/// that read, search, write files or run commands. The first four only
/// read. Code calls these and every other tool its agent has, but for
/// `complete_task` and `handover_report`, which end the agent's turn or
/// task. (Sessions saved while the agents edited with `apply_diff` have
/// that, and new ones `edit_file`.)
pub const CODE_ONLY: [&str; 8] = [
    arko_agents::builtins::READ_FILE_TOOL_NAME,
    arko_agents::builtins::LIST_FILES_TOOL_NAME,
    crate::index::SEARCH_TOOL_NAME,
    crate::index::STATUS_TOOL_NAME,
    crate::shell::SHELL_TOOL_NAME,
    arko_agents::builtins::WRITE_FILE_TOOL_NAME,
    arko_agents::builtins::EDIT_FILE_TOOL_NAME,
    arko_agents::builtins::APPLY_DIFF_TOOL_NAME,
];

/// The definitions of arko_agents' file tools of [`CODE_ONLY`], which the
/// runtime registers itself, for [`RunCodeTool::new`] beside the session's
/// own tools.
pub fn file_tool_definitions() -> Vec<arko_agents::ToolDefinition> {
    use arko_agents::Tool;
    use arko_agents::builtins::{
        ApplyDiffTool, EditFileTool, ListFilesTool, ReadFileTool, WriteFileTool,
    };
    vec![
        ReadFileTool.definition(),
        ListFilesTool.definition(),
        WriteFileTool.definition(),
        EditFileTool.definition(),
        ApplyDiffTool.definition(),
    ]
}

/// The definitions of the tools Arko gives `run_code` to call, for tests,
/// with a bash shell whose commands move to the background after 10
/// minutes, as in a session the user takes part in.
#[cfg(test)]
pub(crate) fn arko_definitions() -> Vec<arko_agents::ToolDefinition> {
    use crate::shell::{Background, DEFAULT_BACKGROUND_AFTER, Shell, ShellKind, ShellTool};
    use arko_agents::Tool;
    let jobs_dir = tempfile::tempdir().unwrap();
    let jobs = arko_agents::terminal::TerminalManager::new(
        arko_agents::terminal::TerminalConfig::new(jobs_dir.path().to_path_buf()),
    )
    .unwrap();
    let bash = Shell {
        program: "bash".into(),
        args: Vec::new(),
        job_args: Vec::new(),
        name: "bash",
        kind: ShellKind::Posix,
    };
    let shell = ShellTool::new(
        jobs.clone(),
        bash,
        Background::new(DEFAULT_BACKGROUND_AFTER, &jobs),
    );
    let mut definitions = file_tool_definitions();
    definitions.push(shell.definition());
    definitions.extend(crate::index::tool_definitions());
    definitions
}

// The limits of a run, set before any code runs.

/// Computing time, waits for tools not counted.
pub const COMPUTE_SECONDS: u64 = 30;
/// The engine's heap.
pub const HEAP_BYTES: u64 = 64 * 1024 * 1024;
/// The engine's stack, on a thread of [`THREAD_STACK_BYTES`].
pub const STACK_BYTES: u64 = 512 * 1024;
/// The stack of the runner's interpreter thread.
pub const THREAD_STACK_BYTES: usize = 2 * 1024 * 1024;
/// The memory the operating system lets the runner have, the heap and room
/// for the runner itself and the results coming in.
pub const OS_MEMORY_BYTES: u64 = 512 * 1024 * 1024;
/// The address space the runner may add to what it has as it starts: the
/// memory above, and the reservations of its threads' allocators.
pub const OS_ADDRESS_SPACE_BYTES: u64 = 1024 * 1024 * 1024;
/// Processor time the operating system lets the runner have, above the
/// computing time, for reading results and writing frames.
pub const CPU_SECONDS: u64 = COMPUTE_SECONDS + 30;
/// Tool calls in a run.
pub const MAX_CALLS: u32 = 500;
/// Refused calls in a run, after which it ends.
pub const MAX_REFUSALS: u32 = 3;
/// The code's size.
pub const MAX_CODE_BYTES: usize = 100 * 1024;
/// What the model gets of a run's result, in characters.
pub const MAX_RESULT_CHARS: usize = 30_000;
/// One call's result as the code gets it.
pub const MAX_ANSWER_BYTES: usize = 8 * 1024 * 1024;
/// One call's arguments as the code sends them.
pub const MAX_CALL_BYTES: usize = 8 * 1024 * 1024;
/// A message the runner keeps, such as a thrown error's, in characters.
pub const MAX_MESSAGE_CHARS: usize = 4_000;
/// The failed calls the code never read that a result lists.
pub const MAX_UNREAD: usize = 20;
/// What the runner keeps of the code's `console` lines.
pub const MAX_LOG_BYTES: usize = 64 * 1024;

/// A run's code as its block shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown<'a> {
    /// The code without the blank lines it starts with and the white space
    /// it ends with, each `\r\n` and `\r` a `\n`. (The line separators
    /// U+2028 and U+2029 stay, since a string holds them as they are, so a
    /// copy of the block runs as the code did.)
    pub text: Cow<'a, str>,
    /// The code as it was written, and the bytes of it the block shows.
    code: &'a str,
    range: Range<usize>,
}

/// Where in a run's block a line of its code is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The block's line that holds the line's start, from 1.
    Line(u32),
    /// After the block's last line.
    End,
}

impl Shown<'_> {
    /// Where the block shows the code's line `line`, as the engine counts
    /// them from 1. The engine's lines end at every line break JavaScript
    /// has and the block's only where its text has a `\n`, so the line
    /// after a line separator is on the block's line that holds it.
    pub fn place(&self, line: u32) -> Place {
        let mut seen = 1;
        let mut start = Some(0);
        let mut chars = self.code.char_indices().peekable();
        while seen < line {
            let Some((at, c)) = chars.next() else {
                start = None;
                break;
            };
            if line_break(c) && !(c == '\r' && chars.peek().is_some_and(|(_, c)| *c == '\n')) {
                seen += 1;
                start = Some(at + c.len_utf8());
            }
        }
        match start {
            Some(at) if at < self.range.end => {
                let before = &self.code[self.range.start..at.max(self.range.start)];
                // (`\r\n` is one line break.)
                let breaks = before.matches('\n').count() + before.matches('\r').count()
                    - before.matches("\r\n").count();
                Place::Line(u32::try_from(breaks).unwrap_or(u32::MAX).saturating_add(1))
            }
            _ => Place::End,
        }
    }
}

/// `code` as its block shows it, with white space and line breaks as
/// JavaScript has them. Its first line keeps its indent. The code runs as
/// it was written, and an error says where it is as the block shows it
/// ([`Shown::place`]).
pub fn shown(code: &str) -> Shown<'_> {
    let end = code.trim_end_matches(js_space).len();
    let first = end - code[..end].trim_start_matches(js_space).len();
    // (From the start of the line its first character is on.)
    let start = code[..first]
        .char_indices()
        .rev()
        .find(|(_, c)| line_break(*c))
        .map_or(0, |(at, c)| at + c.len_utf8());
    let kept = &code[start..end];
    let text = if kept.contains('\r') {
        Cow::Owned(kept.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(kept)
    };
    Shown {
        text,
        code,
        range: start..end,
    }
}

/// Whether `c` is white space or a line break to JavaScript.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// Whether `c` ends a line to JavaScript.
fn line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Which tools a session's agents are offered (`--tools`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "tui", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum Tools {
    /// Their tools, called one at a time. Sessions saved before code mode
    /// have these.
    #[default]
    Classic,
    /// Their tools and `run_code`, which calls them from JavaScript.
    Both,
    /// `run_code`, and their tools less those of [`CODE_ONLY`], which they
    /// reach only from code.
    Code,
}

impl Tools {
    pub const ALL: [Tools; 3] = [Tools::Classic, Tools::Both, Tools::Code];

    /// What a new session has unless it's told otherwise.
    pub const NEW_SESSION: Tools = Tools::Classic;

    /// The name the flag and `ARKO_TOOLS` take.
    pub fn name(self) -> &'static str {
        match self {
            Tools::Classic => "classic",
            Tools::Both => "both",
            Tools::Code => "code",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|tools| tools.name().eq_ignore_ascii_case(text.trim()))
    }

    pub fn is_classic(&self) -> bool {
        *self == Tools::Classic
    }

    /// The agents are offered `run_code`.
    pub fn offers_code(self) -> bool {
        matches!(self, Tools::Both | Tools::Code)
    }

    /// The agents reach the tools of [`CODE_ONLY`] only from code.
    pub fn calls_only_from_code(self) -> bool {
        self == Tools::Code
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under `--tools code` only the tools that read, search, write files
    /// or run commands move into code.
    #[test]
    fn under_code_only_eight_tools_move_into_code() {
        assert_eq!(
            CODE_ONLY,
            [
                "read_file",
                "list_files",
                "index_search",
                "index_status",
                "shell",
                "write_file",
                "edit_file",
                "apply_diff"
            ]
        );
    }

    /// Code shows without the blank lines it starts and ends with, as
    /// JavaScript's white space and line breaks make them, each `\r\n` and
    /// `\r` a `\n`, its line separators as they are, and its first line
    /// keeps its indent. An engine's line is on the block's line that holds
    /// its start, and after the block's last line at its end.
    #[test]
    fn code_shows_without_the_blank_lines_at_its_ends() {
        use Place::{End, Line};
        // (The code, its block's text, and where its lines are there.)
        type Case = (&'static str, &'static str, &'static [(u32, Place)]);
        let cases: [Case; 8] = [
            (
                "\n  \n\t\n  const a = 1;\n\n  return a;\n \n\n",
                "  const a = 1;\n\n  return a;",
                &[(4, Line(1)), (6, Line(3)), (7, End), (9, End)],
            ),
            (
                "\r\n \t\r\n  return `a\r\nb`;\r\n\r\n",
                "  return `a\nb`;",
                &[(3, Line(1)), (4, Line(2)), (5, End)],
            ),
            (
                "\r\r\u{2028}\u{a0}\u{3000}\u{2029}x\ry",
                "x\ny",
                &[(5, Line(1)), (6, Line(2)), (7, End)],
            ),
            (
                "return `a\u{2028}b\u{2029}`;\nthrow 1;",
                "return `a\u{2028}b\u{2029}`;\nthrow 1;",
                &[(1, Line(1)), (3, Line(1)), (4, Line(2))],
            ),
            (
                "\u{a0}\nreturn 42;\n\u{a0}\n",
                "return 42;",
                &[(2, Line(1)), (3, End)],
            ),
            (
                "\n\nconst a =\n  \n\n\n\n",
                "const a =",
                &[(3, Line(1)), (4, End), (8, End)],
            ),
            (
                "\u{feff}  return 1;",
                "\u{feff}  return 1;",
                &[(1, Line(1))],
            ),
            ("\n \n", "", &[(1, End)]),
        ];
        for (code, text, places) in cases {
            let shown = shown(code);
            assert_eq!(shown.text, text, "{code:?}");
            for &(line, place) in places {
                assert_eq!(shown.place(line), place, "{code:?} line {line}");
            }
        }
    }

    #[test]
    fn the_setting_reads_its_names_in_any_case() {
        assert_eq!(Tools::parse(" Both "), Some(Tools::Both));
        assert_eq!(Tools::parse("classic"), Some(Tools::Classic));
        assert_eq!(Tools::parse("CODE"), Some(Tools::Code));
        assert_eq!(Tools::parse("direct"), None);
        assert_eq!(Tools::default(), Tools::Classic);
        assert!(Tools::Code.offers_code() && Tools::Code.calls_only_from_code());
        assert!(Tools::Both.offers_code() && !Tools::Both.calls_only_from_code());
        assert!(!Tools::Classic.offers_code());
    }
}
