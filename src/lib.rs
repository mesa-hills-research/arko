//! Arko is a general-purpose terminal agent. Apps can use this library to
//! run Arko sessions.
//!
//! The main agent works in the session's working directory with a shell,
//! background terminal jobs, and file tools. It can start workers in the
//! same directory or give each one a Git worktree of its own. Workers run
//! alongside the main agent.
//!
//! When the agent is idle, a message starts a turn. Messages sent during a
//! turn reach the agent as notes. Worker reports also arrive as notes and
//! start a turn if the agent is idle. Ctrl-C stops only the main agent. The
//! next message reopens its conversation. Arko saves every session so you
//! can resume it later.
//!
//! Agents can use tools from configured MCP servers, load skills from disk,
//! and search code and docs by meaning. Arko keeps the search indexes up to
//! date. You can also search them from the command line with `arko index`.
//!
//! Use [`Engine::open`] and [`Engine::run`] to run one session, or
//! [`spawn`] to run several in one process. Each session has a [`Seam`]
//! with a feed of items to display and channels for sending user [`Input`]
//! and app [`Request`]s.
//!
//! Use [`accounts`] to add or remove API keys and logins without opening a
//! session. The [`sessions`] module lists, renames, branches, and deletes
//! saved sessions. Use [`session_names`] to configure automatic naming.
//!
//! The `tui` feature builds the CLI and terminal interfaces. The `remote`
//! feature builds the web server. Both are on by default. Apps can set
//! `default-features = false` and add `remote` if they need the web page.

// What clippy.toml disallows is denied only in the full screen (src/tui).
#![allow(clippy::disallowed_methods, clippy::disallowed_macros)]

pub mod agent_added;
mod agents;
pub mod approvals;
pub mod arko_dir;
mod asking;
// (Only the web page's server sends files, and names and reads them.)
mod antigravity;
#[cfg_attr(not(feature = "remote"), allow(dead_code))]
pub mod attachments;
mod billing;
pub mod build_info;
pub mod builtin_skills;
mod cache_memory;
pub mod cache_timer;
mod chat;
mod chooser;
mod claude_code;
#[cfg(feature = "tui")]
mod cli;
pub mod code_mode;
mod command_memory;
pub mod commands;
mod context;
mod context_window;
mod conversations;
mod credentials;
mod crew;
mod daybreak;
pub mod details;
pub mod dictation;
mod earlier;
mod engine;
pub mod extension_prefs;
pub mod extensions;
mod general_writes;
mod glyphs;
mod handover;
mod harness;
pub mod history;
pub mod images;
mod index;
mod inputs;
mod jobs;
pub mod keep_warm;
pub mod kept_notes;
mod keyring;
mod keys;
pub mod logging;
mod logins;
mod mcp;
mod mcp_command;
mod message;
#[cfg(any(test, feature = "testing"))]
mod mock_model;
mod model_command;
pub mod models;
pub mod monitors;
mod openings;
pub mod openrouter;
mod options;
mod outside;
mod peers;
pub mod profiles;
mod project;
mod prompter;
mod providers;
pub mod questions;
pub mod remote;
#[cfg(test)]
mod remote_demo;
#[cfg(all(test, feature = "remote"))]
mod remote_load;
#[cfg(all(test, feature = "remote"))]
mod remote_shift;
mod sending;
mod session;
pub mod session_names;
pub mod sessions;
mod shell;
mod skill_install;
mod skill_load;
mod skills;
mod skills_command;
mod start;
mod status;
mod switch;
#[cfg(feature = "tui")]
mod term;
#[cfg(feature = "tui")]
mod terminal;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod tool_modes;
mod tools_command;
#[cfg(feature = "tui")]
mod tui;
mod ui;
mod unread;
#[cfg(feature = "tui")]
mod watchdog;
pub mod worker_cache;
mod worker_commands;
mod worker_tools;
pub mod workers;

use std::sync::Mutex;

pub use crate::agents::{Effort, ModelChoice};
pub use crate::billing::WorkerBilling;
#[cfg(feature = "tui")]
pub use crate::cli::cli_main;
pub use crate::credentials::{Env, Need};
pub use crate::keys::Keys;
pub use crate::project::Files as ProjectFiles;
pub use crate::providers::OpenAiAuth;
pub use crate::shell::WindowsShell;
pub use crate::ui::{Attachment, Banner, Input, Message, QuitAsk};

/// API keys and logins, for an app's accounts page (no session needed).
pub mod accounts {
    pub use crate::claude_code::{
        ClaudeCodeStatus, Problem, Ready, add_to_path, find_installed, install_dirs, outdated_text,
        status as claude_code,
    };
    pub use crate::credentials::{
        ChatGptLogin, KEYS, Key, KeySource, KeyState, KeyringNote, KeysRead, LoginSource,
        LoginState, add_chatgpt_login, chatgpt_login, chatgpt_login_in, chatgpt_logins_in,
        clear_chatgpt_login, first_chatgpt_login, key_states, key_states_in, keyring_note_in,
        keys_in, login_changes, remove_chatgpt_login, set_chatgpt_login, use_env,
    };
    pub use crate::keyring::NAME as KEYRING;
    pub use crate::keys::{Outcome, Secret, add, remove};
}
pub use crate::engine::{
    Engine, FrontEnd, OpenError, Refreshed, Reply, Request, RunEnd, Running, Seam, SessionInfo,
    spawn,
};
pub(crate) use crate::harness::{Conversation, Harness, conversation_of};
#[cfg(test)]
pub(crate) use crate::harness::{Managers, tests};
pub use crate::options::{Options, SessionChoice};
pub use crate::prompter::{McpApproval, NoPrompter, Prompter};
pub use crate::remote::{Confirm, Level, Partial, Refusal, RefusalKind, Verdict};
pub use crate::session::{Holder, Mode};
#[cfg(test)]
pub(crate) use crate::status::Gauges;

/// `a`, `a and b`, `a, b, and c`.
fn and_list<T: AsRef<str>>(items: &[T]) -> String {
    let items: Vec<&str> = items.iter().map(AsRef::as_ref).collect();
    match items.as_slice() {
        [] => String::new(),
        [one] => one.to_string(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Runs `work`, which may wait (for a lock, a file, a command), so that it
/// holds up no other task. On a thread of a multi-threaded runtime, the
/// thread's other tasks, and the runtime's timers and I/O, move to another
/// thread meanwhile.
fn blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) if runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}
